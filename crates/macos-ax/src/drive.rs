//! プラットフォーム非依存の Drive モード。最前面にあるアプリの要素テーブルを毎ターン
//! 読み直し、`#N` コマンドを実際のポインタとキーボードで実行する。
//!
//! [`DriveSourceCore`] は読み取りのたびに、最前面のアプリの pid をクロージャに尋ねる
//! (エージェントをホストするアプリやターミナルについては、クロージャが `None` を返す。
//! そのコントロールは決して列挙しない)。現在のアプリ用に [`SourceCore`] を1つ保持し、
//! アプリが変わったら置き換える。
//!
//! [`DriveExecCore`] は drive 用イベント executor のデコレータである。ピクセル
//! コマンドは変更せずそこに渡す。`press #N` と `click #N` は、何も押下されていなければ
//! 普通のコントロール(ボタン、チェックボックス、ラジオボタン、タブ、メニュー項目、
//! ポップアップ)を `AXPress` で押し、そうでなければイベント executor を通じて
//! 実際のポインタで要素の中心をクリックする。`type #N` はフィールドをクリックして
//! から入力する。`focus #N` は accessibility のフォーカスを設定し、それを受け付けない
//! テキストフィールドはクリックする。どの要素も、操作の前に再確認する(消えた、
//! 動いた、名前が変わった、無効になった)。

use std::sync::{Arc, Mutex};

use vsa_types::{
    Command, CommandSink, ElementTable, ExecError, ExecOutcome, Frame, GlobalPoint, HeldState,
    Mapping, OsEvent, ParsedCommand, SessionClock, StopFlag, Via,
};

use crate::exec::{FrontPid, blocking, click_command, ok, type_command};
use crate::node::{AxNode, attr, is_text_role};
use crate::plan::focus;
use crate::table::{
    FullTree, Snapshot, SourceCore, Staleness, StoredTable, WalkLimits, check_stale, snapshot_of,
};

/// Drive モードで `press #N` が `AXPress` で押す role。リンクはポインタでクリックする
/// (本物のクリックなら、ページ自身のハンドラと修飾キーの挙動が保たれる)。
/// テキストフィールドは、フォーカスするためにクリックする。
pub(crate) const DRIVE_PRESS_ROLES: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXMenuBarItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXDisclosureTriangle",
    "AXTab",
];

/// pid からアプリケーション要素を作る。
pub(crate) type MakeApp<N> = Arc<dyn Fn(i32) -> Option<N> + Send + Sync>;

/// 1つのアプリの source と、そのアプリにフルツリーを要求したガード。
struct Current<N: AxNode> {
    pid: i32,
    app: N,
    core: Arc<SourceCore<N>>,
    _full_tree: Option<FullTree<N>>,
}

/// 最前面のアプリのテーブルを読む(モジュールのドキュメントを参照)。
pub(crate) struct DriveSourceCore<N: AxNode> {
    front: FrontPid,
    make: MakeApp<N>,
    limits: WalkLimits,
    current: Mutex<Option<Current<N>>>,
}

impl<N: AxNode> DriveSourceCore<N> {
    pub fn new(front: FrontPid, make: MakeApp<N>, limits: WalkLimits) -> Self {
        Self {
            front,
            make,
            limits,
            current: Mutex::new(None),
        }
    }

    /// 最前面のアプリの source。アプリが変わったときに作る。
    fn core_for_front(&self) -> Option<Arc<SourceCore<N>>> {
        self.current_for_front().map(|(_, core)| core)
    }

    fn current_for_front(&self) -> Option<(N, Arc<SourceCore<N>>)> {
        let pid = (self.front)()?;
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = slot.as_ref()
            && c.pid == pid
        {
            return Some((c.app.clone(), Arc::clone(&c.core)));
        }
        let app = (self.make)(pid)?;
        let full_tree = Some(FullTree::request(&app));
        let core = Arc::new(SourceCore::new(Some(app.clone()), self.limits));
        *slot = Some(Current {
            pid,
            app: app.clone(),
            core: Arc::clone(&core),
            _full_tree: full_tree,
        });
        Some((app, core))
    }

    /// ブロッキング。最前面のアプリの、キーボードの焦点を持つ入力欄。そのアプリに
    /// まだフルツリーを求めていなければ、読む前に求める(Chromium のページの欄は、
    /// これがないと accessibility に見えない)。最前面のアプリがホスト(または不明)、
    /// 焦点がない、読めないときは `None`。
    pub fn focused_field(&self) -> Option<vsa_types::FocusedField> {
        let (app, _) = self.current_for_front()?;
        crate::focus::read_focused_field(&app)
    }

    /// ブロッキング。このフレームの、最前面のアプリのテーブル。最前面のアプリが
    /// ホスト(または不明)の場合や、ウィンドウがない場合は `None`。
    #[cfg(test)]
    pub fn read(&self, mapping: Mapping, frame_seq: u64) -> Option<Arc<ElementTable>> {
        self.read_seen(mapping, frame_seq, None)
    }

    /// [`Self::read`]。`picture` は絵の鍵。前のテーブルを使い回してよいかの判断に使う
    /// ([`SourceCore::read_seen`])。
    pub fn read_seen(
        &self,
        mapping: Mapping,
        frame_seq: u64,
        picture: Option<u64>,
    ) -> Option<Arc<ElementTable>> {
        self.core_for_front()?
            .read_seen(mapping, frame_seq, picture)
    }

    /// 最後に読んだアプリの、ハンドルつきの最新テーブル。
    pub fn latest(&self) -> Option<Arc<StoredTable<N>>> {
        let slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().and_then(|c| c.core.latest())
    }

    /// 最後に読んだアプリの pid。
    pub fn pid(&self) -> Option<i32> {
        let slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|c| c.pid)
    }
}

/// ブロッキングのステップが、要素コマンドについて下した判断。
#[derive(Debug, PartialEq)]
enum Step {
    /// accessibility で実行した(live でない場合は、実行するはずだった)。
    Ax(Via),
    /// 要素の中心(グローバルポイント)をポインタでクリックする。
    Click(GlobalPoint),
    /// フィールドの中心をクリックしてから入力する。
    ClickThenType(GlobalPoint),
    Failed(ExecError),
}

fn stale(why: Staleness) -> ExecError {
    let detail = match why {
        Staleness::Gone => "the element is gone",
        Staleness::RoleChanged => "the element's role changed",
        Staleness::NameChanged => "the element's name changed",
        Staleness::FrameChanged => "the element moved",
    };
    ExecError::StaleTarget(detail.to_owned())
}

/// ブロッキング。要素を再確認して判断する(live の場合は accessibility の
/// アクションも実行する)。
fn decide<N: AxNode>(
    node: &N,
    then: &Snapshot,
    cmd: &Command,
    nothing_held: bool,
    live: bool,
    stop: &StopFlag,
) -> Step {
    let now = snapshot_of(node);
    if let Err(why) = check_stale(then, now.as_ref()) {
        return Step::Failed(stale(why));
    }
    let Some(now) = now else {
        return Step::Failed(stale(Staleness::Gone));
    };
    let focus_only = matches!(cmd, Command::FocusElement { .. });
    if !focus_only && !now.enabled {
        return Step::Failed(ExecError::ElementDisabled);
    }
    let (cx, cy) = now.frame.center();
    let center = GlobalPoint::new(cx, cy);
    if stop.is_stopped() {
        return Step::Failed(ExecError::Stopped);
    }
    let text = is_text_role(&now.role);
    match cmd {
        Command::TypeElement { .. } => Step::ClickThenType(center),
        Command::FocusElement { .. } => {
            if !live {
                return Step::Ax(Via::DryRun);
            }
            if focus(node) {
                Step::Ax(Via::AxFocus)
            } else if text {
                Step::Click(center)
            } else {
                Step::Failed(ExecError::Failed("cannot focus this element".to_owned()))
            }
        }
        _ => {
            let pressable = DRIVE_PRESS_ROLES.contains(&now.role.as_str())
                && nothing_held
                && node.actions().iter().any(|a| a == attr::PRESS);
            if !pressable {
                return Step::Click(center);
            }
            if !live {
                return Step::Ax(Via::DryRun);
            }
            if node.perform(attr::PRESS) {
                Step::Ax(Via::AxPress)
            } else {
                Step::Click(center)
            }
        }
    }
}

/// Drive モードの executor(モジュールのドキュメントを参照)。
pub(crate) struct DriveExecCore<N: AxNode> {
    source: Arc<DriveSourceCore<N>>,
    fallback: Box<dyn CommandSink>,
    clock: SessionClock,
    stop: StopFlag,
    live: bool,
}

impl<N: AxNode> DriveExecCore<N> {
    pub fn new(
        source: Arc<DriveSourceCore<N>>,
        fallback: Box<dyn CommandSink>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        Self {
            source,
            fallback,
            clock,
            stop,
            live,
        }
    }

    pub fn held(&self) -> HeldState {
        self.fallback.held()
    }

    pub fn release_all(&mut self) -> Vec<OsEvent> {
        self.fallback.release_all()
    }

    pub async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        let Some(id) = (match &cmd.command {
            Command::PressElement { id }
            | Command::TypeElement { id, .. }
            | Command::FocusElement { id } => Some(*id),
            _ => None,
        }) else {
            return self.fallback.execute(cmd, frame).await;
        };
        if self.stop.is_stopped() {
            return ExecOutcome::failed(ExecError::Stopped);
        }
        let Some(stored) = self.source.latest() else {
            return ExecOutcome::failed(ExecError::NoElementTable);
        };
        let Some((node, then)) = stored.lookup(id) else {
            return ExecOutcome::failed(ExecError::UnknownElement(id));
        };
        let nothing_held = self.fallback.held().is_empty();
        let (live, stop, command) = (self.live, self.stop.clone(), cmd.command.clone());
        let step =
            blocking(move || decide(&node, &then, &command, nothing_held, live, &stop)).await;
        // イベント executor が受け取るフレームのピクセル(フレームがなければ
        // テーブル自身の mapping)。
        let mapping = frame.map(Mapping::for_frame).unwrap_or(stored.mapping);
        let to_shot = |g: GlobalPoint| mapping.to_shot(g);
        match step {
            None => ExecOutcome::failed(ExecError::Failed("ax_failed".to_owned())),
            Some(Step::Failed(e)) => ExecOutcome::failed(e),
            Some(Step::Ax(via)) => ok(via, self.clock.now(), self.live),
            Some(Step::Click(g)) => match to_shot(g) {
                Some(at) => {
                    self.fallback
                        .execute(&click_command(at, cmd.index), frame)
                        .await
                }
                None => ExecOutcome::failed(ExecError::NoMapping),
            },
            Some(Step::ClickThenType(g)) => {
                let Command::TypeElement { text, .. } = &cmd.command else {
                    return ExecOutcome::failed(ExecError::Failed("ax_failed".to_owned()));
                };
                let Some(at) = to_shot(g) else {
                    return ExecOutcome::failed(ExecError::NoMapping);
                };
                let clicked = self
                    .fallback
                    .execute(&click_command(at, cmd.index), frame)
                    .await;
                if !clicked.ok() {
                    return clicked;
                }
                let mut typed = self
                    .fallback
                    .execute(&type_command(text, cmd.index), frame)
                    .await;
                let mut events = clicked.events;
                events.append(&mut typed.events);
                typed.events = events;
                typed.injected |= clicked.injected;
                typed
            }
        }
    }
}

#[cfg(test)]
mod tests;
