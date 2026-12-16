//! プラットフォーム非依存の Background モードの executor。別の [`CommandSink`] を
//! ラップするデコレータである。accessibility でできること(press、focus、テキスト
//! 挿入、確定またはキャンセル)はそれで実行するので、ユーザーの実際のポインタは
//! 動かない。それ以外はすべて、内側の `fallback` の sink に変更せずに渡す。
//! CLI は `PostTarget::Process(pid)` に post するイベント executor を渡す。そのため、
//! イベント post のループ(sleep、停止チェック、押下中の入力、release)は、ここではなく
//! そちらの executor に1つだけある。

use std::sync::Arc;
use std::time::{Duration, Instant};

use vsa_types::{
    AppOpener, Command, CommandSink, ExecError, ExecOutcome, Frame, GlobalPoint, HeldState,
    Mapping, MouseButton, OsEvent, ParsedCommand, Point, SessionClock, StopFlag, Via,
};

use crate::node::{AxNode, attr, is_text_role};
use crate::plan::{
    AxAttempt, ClickKind, ElementOp, Insert, Route, ax_insert, click_target, deepest_at, focus,
    route, typing_target,
};
use crate::table::{SourceCore, Staleness, check_stale, snapshot_of};

/// [`ExecError`] に専用の variant がない失敗の理由。
pub(crate) mod reason {
    pub const INSERT_UNCONFIRMED: &str = "ax_insert_unconfirmed";
    pub const AX_FAILED: &str = "ax_failed";
    pub const OPEN_FAILED: &str = "open_failed";
}

/// 現在最前面にあるアプリのプロセス ID(`None` は判別できない)。
pub(crate) type FrontPid = Arc<dyn Fn() -> Option<i32> + Send + Sync>;

/// 対象アプリが最前面にない(またはどのアプリか誰にも分からない)ときの、ピクセルの
/// ポインタ press の失敗内容。
pub(crate) const NOT_IN_FRONT: &str = "the target app is not in front: use #N";

/// スクリーンショット上の点でのポインタ press。`click`、`double`、`drag`、
/// `hold mouse` が該当する。ポインタの移動とスクロールは何も押さない。要素コマンドは、
/// アプリ自身のツリーから対象を指名する。
fn presses_at_a_point(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Click { .. }
            | Command::Double { .. }
            | Command::Drag { .. }
            | Command::Hold(vsa_types::HoldTarget::Mouse(_))
    )
}

/// 調整可能な値。既定値はリファレンスクライアントに合わせている。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExecConfig {
    /// AX のテキスト挿入が、フィールドの値に現れるまでにかけてよい時間。
    pub insert_settle: Duration,
    /// ヒットテストの絞り込みが訪れてよいノード数。
    pub hit_nodes: usize,
    /// ヒットテストの絞り込みにかけてよい時間。過ぎたら、それまでに見つけた最良の
    /// ノードを返す。
    pub hit_time: Duration,
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            insert_settle: Duration::from_millis(200),
            hit_nodes: 3000,
            hit_time: Duration::from_millis(300),
        }
    }
}

/// ブロッキングの AX ステップが動作してよいか。AX のアクション(press、focus、書き込み)
/// の直前に毎回尋ねる。そのため、ステップが読み取り中に届いた停止でもアクションは
/// 防がれ、live でない実行は一切動作しない。
#[derive(Clone, Debug)]
pub(crate) struct Acting {
    /// `false`: 読み取りだけで判断し、アクションは成功したものとみなす。
    pub live: bool,
    pub stop: StopFlag,
}

impl Acting {
    /// キルスイッチが立っていれば `Err(Stopped)`。そうでなければ、次のアクションを
    /// 実際に行うか(live でないときは `false`)。
    fn next(&self) -> Result<bool, ExecError> {
        if self.stop.is_stopped() {
            Err(ExecError::Stopped)
        } else {
            Ok(self.live)
        }
    }
}

/// 非同期ランタイムがあれば、その外でブロッキングの accessibility 処理を実行する。
/// ワーカーが失敗したときは `None`。
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => h.spawn_blocking(f).await.ok(),
        Err(_) => Some(f()),
    }
}

/// 要素コマンドがフォールバックするコマンド。`at`(フレームのピクセル)での左
/// シングルクリック。`index` は要素コマンド自身のもので、ログの対応が取れる。
pub(crate) fn click_command(at: Point, index: usize) -> ParsedCommand {
    ParsedCommand::canonical(
        Command::Click {
            at,
            button: MouseButton::Left,
            count: 1,
        },
        index,
    )
}

/// `type #N "..."` が、要素にフォーカスまたはクリックした後でフォールバックする
/// コマンド。`type "..."`。
pub(crate) fn type_command(text: &str, index: usize) -> ParsedCommand {
    ParsedCommand::canonical(
        Command::Type {
            text: text.to_owned(),
        },
        index,
    )
}

/// 古くなった要素について、モデルに見せる詳細。
fn stale(why: Staleness) -> ExecError {
    let detail = match why {
        Staleness::Gone => "the element is gone",
        Staleness::RoleChanged => "the element's role changed",
        Staleness::NameChanged => "the element's name changed",
        Staleness::FrameChanged => "the element moved",
    };
    ExecError::StaleTarget(detail.to_owned())
}

/// ブロッキングの AX ステップが決めたこと。
enum AxStep<N> {
    /// accessibility で実行した。`focused` は、今フォーカスを持つフィールド。
    Done {
        via: Via,
        focused: Option<N>,
    },
    Failed(ExecError),
    /// AX の経路がない。コマンドを fallback に渡す。
    Fallback,
    /// AX のアクションがない要素コマンド。要素の中心をクリックする。
    ClickCenter,
    /// AX の挿入がない `type #N`。必要なら先に要素をクリックし、その後 fallback で
    /// 入力する。
    TypeKeys {
        click_first: bool,
    },
}

/// 成功した結果。`t` は AX の呼び出し(live でないときは判断)が戻った後に取る。
pub(crate) fn ok(via: Via, t: f64, injected: bool) -> ExecOutcome {
    ExecOutcome {
        via,
        injected,
        ..ExecOutcome::noop(Some(t))
    }
}

/// ブロッキング。ピクセルコマンドの AX の経路を試す。live でないときは、経路を
/// 読み取りだけ(ヒットテスト、role、使えるアクション)で判断し、アクション自体は
/// 成功したものとみなす。
fn try_pixel_ax<N: AxNode>(
    app: &N,
    attempt: AxAttempt,
    mapping: Option<Mapping>,
    last_focused: Option<N>,
    cfg: ExecConfig,
    acting: &Acting,
) -> AxStep<N> {
    match attempt {
        AxAttempt::Click(p) => {
            let Some(m) = mapping else {
                return AxStep::Fallback;
            };
            let g = m.to_global(p);
            let deadline = Instant::now() + cfg.hit_time;
            let Some(hit) = deepest_at(app, g.x, g.y, cfg.hit_nodes, deadline) else {
                return AxStep::Fallback;
            };
            let Some((n, kind)) = click_target(&hit) else {
                return AxStep::Fallback;
            };
            let perform = match acting.next() {
                Ok(p) => p,
                Err(e) => return AxStep::Failed(e),
            };
            match kind {
                ClickKind::Focus if !perform || focus(&n) => AxStep::Done {
                    via: Via::AxFocus,
                    focused: Some(n),
                },
                ClickKind::Press if !perform || n.perform(attr::PRESS) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                _ => AxStep::Fallback,
            }
        }
        AxAttempt::Insert(text) => {
            let Some(field) = typing_target(app, last_focused.as_ref()) else {
                return AxStep::Fallback;
            };
            insert_step(&field, &text, cfg, acting, AxStep::Fallback)
        }
        AxAttempt::KeyAction(action) => {
            let Some(f) = app.node_attr(attr::FOCUSED_ELEMENT) else {
                return AxStep::Fallback;
            };
            if !f.actions().iter().any(|a| a == action) {
                return AxStep::Fallback;
            }
            match acting.next() {
                Err(e) => AxStep::Failed(e),
                Ok(perform) if !perform || f.perform(action) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                Ok(_) => AxStep::Fallback,
            }
        }
    }
}

/// (live の場合は)AX で `field` に `text` を挿入し、結果をステップに対応づける。
/// `not_possible` は、AX の書き込みが1つも受け付けられなかったときのステップ。
fn insert_step<N: AxNode>(
    field: &N,
    text: &str,
    cfg: ExecConfig,
    acting: &Acting,
    not_possible: AxStep<N>,
) -> AxStep<N> {
    match acting.next() {
        Err(e) => return AxStep::Failed(e),
        Ok(false) => {
            return AxStep::Done {
                via: Via::AxInsert,
                focused: Some(field.clone()),
            };
        }
        Ok(true) => {}
    }
    match ax_insert(field, text, cfg.insert_settle, &acting.stop) {
        Insert::Verified => AxStep::Done {
            via: Via::AxInsert,
            focused: Some(field.clone()),
        },
        Insert::Unconfirmed => AxStep::Failed(unconfirmed()),
        Insert::Stopped => AxStep::Failed(ExecError::Stopped),
        Insert::NotPossible => not_possible,
    }
}

fn unconfirmed() -> ExecError {
    ExecError::Failed(reason::INSERT_UNCONFIRMED.to_owned())
}

/// ブロッキング。列挙済みの要素を再確認し、AX で操作する。live でないときは
/// チェック(古い、無効、使えるアクション)は行い、アクション自体は成功したものと
/// みなす。
fn try_element_ax<N: AxNode>(
    app: Option<&N>,
    node: &N,
    then: &crate::table::Snapshot,
    op: &ElementOp,
    cfg: ExecConfig,
    acting: &Acting,
) -> AxStep<N> {
    let now = snapshot_of(node);
    if let Err(why) = check_stale(then, now.as_ref()) {
        return AxStep::Failed(stale(why));
    }
    let Some(now) = now else {
        return AxStep::Failed(stale(Staleness::Gone));
    };
    let is_focus = matches!(op, ElementOp::Focus(_));
    if !is_focus && !now.enabled {
        return AxStep::Failed(ExecError::ElementDisabled);
    }
    // (live の場合は)`n` にフォーカスする。フォーカスした、またはしたとみなした場合は Ok(true)。
    let try_focus = |n: &N| acting.next().map(|perform| !perform || focus(n));
    let focused = |n: &N| AxStep::Done {
        via: Via::AxFocus,
        focused: Some(n.clone()),
    };
    let text_field = is_text_role(&now.role);
    match op {
        ElementOp::Press(_) | ElementOp::Focus(_)
            if text_field || matches!(op, ElementOp::Focus(_)) =>
        {
            match try_focus(node) {
                Err(e) => AxStep::Failed(e),
                Ok(true) => focused(node),
                Ok(false) => AxStep::ClickCenter,
            }
        }
        ElementOp::Press(_) | ElementOp::Focus(_) => {
            if !node.actions().iter().any(|a| a == attr::PRESS) {
                return AxStep::ClickCenter;
            }
            match acting.next() {
                Err(e) => AxStep::Failed(e),
                Ok(perform) if !perform || node.perform(attr::PRESS) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                Ok(_) => AxStep::ClickCenter,
            }
        }
        ElementOp::Type(_, text) => {
            match try_focus(node) {
                Err(e) => return AxStep::Failed(e),
                Ok(false) => return AxStep::TypeKeys { click_first: true },
                Ok(true) => {}
            }
            let field = if text_field {
                Some(node.clone())
            } else {
                app.and_then(|a| typing_target(a, None))
            };
            let Some(field) = field else {
                return AxStep::TypeKeys { click_first: false };
            };
            if vsa_types::text_presses_keys(text) {
                // 改行とタブはキーとして送る。フォーカスしたフィールドにキーで入力する。
                return AxStep::TypeKeys { click_first: false };
            }
            insert_step(
                &field,
                text,
                cfg,
                acting,
                AxStep::TypeKeys { click_first: false },
            )
        }
    }
}

fn ax_failed() -> ExecError {
    ExecError::Failed(reason::AX_FAILED.to_owned())
}

/// executor の状態。accessibility のノード型についてジェネリック。
pub(crate) struct ExecCore<N: AxNode> {
    source: Arc<SourceCore<N>>,
    fallback: Box<dyn CommandSink>,
    opener: Arc<dyn AppOpener>,
    clock: SessionClock,
    stop: StopFlag,
    /// false のときは何もアプリに届かない。AX の経路は読み取りから判断して
    /// `Via::DryRun` として報告し、`open` は名前を解決するだけで、残りは
    /// (自身も live でない)fallback が計画する。
    live: bool,
    last_focused: Option<N>,
    cfg: ExecConfig,
    /// 対象アプリの pid と、最前面のアプリを読む方法。ピクセルのポインタ press には、
    /// 対象アプリが最前面にあることが必要([`ExecCore::set_front_check`] を参照)。
    /// `None` はチェックなし。
    front: Option<(i32, FrontPid)>,
}

impl<N: AxNode> ExecCore<N> {
    pub fn new(
        source: Arc<SourceCore<N>>,
        fallback: Box<dyn CommandSink>,
        opener: Arc<dyn AppOpener>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        Self {
            source,
            fallback,
            opener,
            clock,
            stop,
            live,
            last_focused: None,
            cfg: ExecConfig::default(),
            front: None,
        }
    }

    /// すべてのピクセルのポインタ press(スクリーンショット座標での `click`、`double`、
    /// `drag`、`hold mouse`)で、アプリ `pid` が最前面にあることを要求する。
    /// スクリーンショットに写るのは最前面のアプリである。対象アプリが覆われているとき、
    /// プランナーと安全チェックが X Y に見たのは別のアプリであり、press は隠れている
    /// 対象アプリのその位置にあるものに届いてしまう。
    pub fn set_front_check(&mut self, pid: i32, front: FrontPid) {
        self.front = Some((pid, front));
    }

    /// `cmd` がスクリーンショット上の点を press し、対象アプリが最前面にあると
    /// 分かっていない場合は `Err`。
    fn check_front(&self, cmd: &Command) -> Result<(), ExecError> {
        let Some((pid, front)) = &self.front else {
            return Ok(());
        };
        if !presses_at_a_point(cmd) || front() == Some(*pid) {
            return Ok(());
        }
        Err(ExecError::Failed(NOT_IN_FRONT.to_owned()))
    }

    fn acting(&self) -> Acting {
        Acting {
            live: self.live,
            stop: self.stop.clone(),
        }
    }

    #[cfg(test)]
    pub fn set_config(&mut self, cfg: ExecConfig) {
        self.cfg = cfg;
    }

    /// fallback が保持しているもの。この executor 自身は入力を保持しない。
    pub fn held(&self) -> HeldState {
        self.fallback.held()
    }

    pub fn release_all(&mut self) -> Vec<OsEvent> {
        self.fallback.release_all()
    }

    pub async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        if let Err(e) = self.check_front(&cmd.command) {
            return ExecOutcome::failed(e);
        }
        match route(&cmd.command, &self.fallback.held()) {
            Route::Delegate => self.fallback.execute(cmd, frame).await,
            Route::Guide => ExecOutcome::failed(ExecError::WrongSink("guide")),
            Route::Open(name) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(ExecError::Stopped);
                }
                self.open(name).await
            }
            Route::Element(op) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(ExecError::Stopped);
                }
                self.element(cmd.index, op, frame).await
            }
            Route::Pixel(attempt) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(ExecError::Stopped);
                }
                self.pixel(cmd, attempt, frame).await
            }
        }
    }

    async fn open(&mut self, name: String) -> ExecOutcome {
        let opener = Arc::clone(&self.opener);
        let check_only = !self.live;
        let result = blocking(move || opener.open(&name, false, check_only)).await;
        let t = self.clock.now();
        match result {
            Some(Ok(())) if check_only => ok(Via::DryRun, t, false),
            Some(Ok(())) => ok(Via::Subprocess, t, true),
            Some(Err(e)) => ExecOutcome::failed(ExecError::Failed(e)),
            None => ExecOutcome::failed(ExecError::Failed(reason::OPEN_FAILED.to_owned())),
        }
    }

    /// 成功した AX ステップを記録する(live でないときは、取るはずだったもの)。
    /// AX の呼び出しが戻った後の、今の時刻を付ける。
    fn ax_done(&mut self, via: Via, focused: Option<N>) -> ExecOutcome {
        let t = self.clock.now();
        if !self.live {
            return ok(Via::DryRun, t, false);
        }
        if focused.is_some() {
            self.last_focused = focused;
        }
        ok(via, t, true)
    }

    /// AX のショートカットがあるピクセルコマンド。まず試し、だめならコマンドを
    /// そのまま fallback に渡す。
    async fn pixel(
        &mut self,
        cmd: &ParsedCommand,
        attempt: AxAttempt,
        frame: Option<&Frame>,
    ) -> ExecOutcome {
        if let Some(app) = self.source.app().cloned() {
            let mapping = frame.map(Mapping::for_frame);
            let last = self.last_focused.clone();
            let cfg = self.cfg;
            let acting = self.acting();
            let step =
                blocking(move || try_pixel_ax(&app, attempt, mapping, last, cfg, &acting)).await;
            match step {
                Some(AxStep::Done { via, focused }) => return self.ax_done(via, focused),
                Some(AxStep::Failed(why)) => return ExecOutcome::failed(why),
                None => return ExecOutcome::failed(ax_failed()),
                Some(_) => {}
            }
        }
        self.fallback.execute(cmd, frame).await
    }

    async fn element(&mut self, index: usize, op: ElementOp, frame: Option<&Frame>) -> ExecOutcome {
        let id = match &op {
            ElementOp::Press(id) | ElementOp::Focus(id) | ElementOp::Type(id, _) => *id,
        };
        let Some(stored) = self.source.latest() else {
            return ExecOutcome::failed(ExecError::NoElementTable);
        };
        let Some((node, then)) = stored.lookup(id) else {
            return ExecOutcome::failed(ExecError::UnknownElement(id));
        };
        let app = self.source.app().cloned();
        let cfg = self.cfg;
        let op_for_ax = op.clone();
        let then_for_ax = then.clone();
        let acting = self.acting();
        let step = blocking(move || {
            try_element_ax(app.as_ref(), &node, &then_for_ax, &op_for_ax, cfg, &acting)
        })
        .await;
        // fallback が受け取るフレームのピクセルでの要素の中心(フレームがなければ
        // テーブル自身の mapping)。
        let center = {
            let (cx, cy) = then.frame.center();
            let mapping = frame.map(Mapping::for_frame).unwrap_or(stored.mapping);
            mapping.to_shot(GlobalPoint::new(cx, cy))
        };
        match step {
            None => ExecOutcome::failed(ax_failed()),
            Some(AxStep::Done { via, focused }) => self.ax_done(via, focused),
            Some(AxStep::Failed(why)) => ExecOutcome::failed(why),
            Some(AxStep::Fallback) | Some(AxStep::ClickCenter) => match center {
                Some(at) => {
                    self.fallback
                        .execute(&click_command(at, index), frame)
                        .await
                }
                None => ExecOutcome::failed(ExecError::NoMapping),
            },
            Some(AxStep::TypeKeys { click_first }) => {
                let ElementOp::Type(_, text) = op else {
                    return ExecOutcome::failed(ax_failed());
                };
                let mut events = Vec::new();
                let mut injected = false;
                if click_first {
                    let Some(at) = center else {
                        return ExecOutcome::failed(ExecError::NoMapping);
                    };
                    let out = self
                        .fallback
                        .execute(&click_command(at, index), frame)
                        .await;
                    if !out.ok() {
                        return out;
                    }
                    injected = out.injected;
                    events = out.events;
                }
                let mut out = self
                    .fallback
                    .execute(&type_command(&text, index), frame)
                    .await;
                events.append(&mut out.events);
                out.events = events;
                out.injected |= injected;
                out
            }
        }
    }
}

#[cfg(test)]
mod tests;
