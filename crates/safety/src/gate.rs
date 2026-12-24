//! ルールとリスク判定による安全ゲート。

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use vsa_types::decide::{self, Decider};
use vsa_types::limits::MAX_TYPE_CHARS;
use vsa_types::text::escape_hidden;
use vsa_types::{
    AppRef, Assessment, Autonomy, Command, Confirmer, ParsedCommand, SafetyGate, SharedFrame,
    Situation, Verdict,
};

use crate::fast::{is_plain_field, is_plain_line, looks_secret, mentions_secret};
use crate::focus::{in_document, is_one_line_then_return, is_page_app, is_search_or_address_bar};
use crate::harmless::harmless;
use crate::keys::{confirm_combo, held_check};
use crate::rules::{
    MULTILINE_REASON, Receiver, is_terminal_app, keyboard_check, needs_risk_check, receiver_check,
    rule_check, sends_image,
};
use crate::shell::{shell_assessment, shell_text};
use crate::words::{backs_out, risky_word};

/// 近道で通した判定の `backend`。
const FAST_BACKEND: &str = "fast path";
/// 理由に含める decider のエラーの最大文字数。
const MAX_ERROR_CHARS: usize = 120;
/// リスクのコンテキストの中で、brain が要素の行に付ける目印。
const TARGET_PREFIX: &str = "Target element (untrusted app text): ";
/// 理由(つまりプロンプト)に含める要素の説明の最大文字数。
const MAX_TARGET_CHARS: usize = 200;
/// 名前の下限の理由の書き出し。
const FLOOR_REASON: &str = "the target is named like an irreversible action";
/// 名前の下限を当てる要素の役割(押すもの)。入力欄や文字は、名前に語を含んでも
/// 押して取り消せないことは起きない。
const PRESSABLE_ROLES: &[&str] = &["button", "link", "menuitem", "menubutton", "popupbutton"];

/// 利用者がそれだけを頼んだら、尋ねずに押すキー。やり直せるか、頼んだとおりのことしか起きない。
const ASKED_OUTRIGHT: &[&[&str]] = &[&["cmd", "a"], &["cmd", "m"], &["control", "cmd", "f"]];
/// 同じだが、ブラウザーか書類のアプリだとわかっているときだけ押すキー。ターミナルでは、貼り付けが
/// シェルで動き、cmd+w が実行中の処理ごと閉じる。開発用のアプリでは、cmd+r が実行になる。
const ASKED_OUTRIGHT_ON_PAGES: &[&[&str]] = &[&["cmd", "v"], &["cmd", "w"], &["cmd", "r"]];

/// ゲートの設定。
#[derive(Clone, Debug)]
pub struct GateConfig {
    /// ゲートが確認を求める、正規化したリスク(0..=1)のしきい値。この値以上で確認する。
    /// デフォルトは 0.6。
    pub threshold: f64,
    /// プライマリの decider が答えるまで待つ時間。過ぎるとフォールバックが答える。
    pub timeout: Duration,
    /// リスクの質問に使うスコアの段階数(スコアは 0..=levels-1)。
    pub levels: u8,
    /// false のとき、`finalize` は確認しない。ルールやモデルが判定した `Confirm` は
    /// `Allow` になり、誰も判定できなかったもの([`Assessment::unjudged`])は `Deny` に
    /// なる。Deny ルールは有効なまま。
    pub confirmations: bool,
    /// ユーザーに確認できるかどうか。CLI が `live` から設定する。live でない実行は
    /// 確認せず、"would ask" と報告する。
    pub can_ask: bool,
    /// エージェントを動かしている端末の pid。プロセスツリーまたは環境変数から見つけた
    /// もの、およびユーザーが "yes" を入力したアプリ(tmux を別の端末からアタッチして
    /// いるときなど、両者が異なる場合)。これらのどれかに届く入力は拒否する
    /// (`--allow-terminal-focus` を付けると空になる)。
    pub own_terminal: Vec<i32>,
    /// 実行が、コマンドごとに入力の届き先のアプリを読む(receiver フックのある live の
    /// 実行)。そのうえで判別できなかった([`Situation::receiver`] が `None`)とき、入力を
    /// 送るコマンドはすべて拒否する。届き先が端末かもしれないためである。
    pub receiver_expected: bool,
    /// `Ask`(ここでのデフォルト): すべてのルールとリスクの検査を行い、`Confirm` と
    /// 判定されたら確認する。`Auto`: 取り消せない操作(リスクの点数がしきい値以上か、
    /// 対象の名前が取り消せない操作を表す)だけを確認する。確認できなければ実行しない。
    /// 常に確認するルールは一時停止(pause)になり、誰も判定できなかったものは実行する。
    /// `Deny` の判定(危険なシェル文字列、ホスト端末やホストアプリへの入力、届き先不明、
    /// 修飾キー以外の押しっぱなし)は、どちらでも有効である。
    pub autonomy: Autonomy,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            threshold: 0.6,
            timeout: Duration::from_millis(2500),
            levels: 5,
            confirmations: true,
            can_ask: true,
            own_terminal: Vec::new(),
            receiver_expected: false,
            autonomy: Autonomy::Ask,
        }
    }
}

/// 安全ゲート。まず固定ルールを適用し、次に [`Decider`] からリスクスコアを得る。
/// decider にはタイムアウトとオフラインのフォールバックがあり、どちらも答えられない
/// 場合や、画面に依存するリスクのコマンドを画面を見られない decider だけが判定した
/// 場合は、安全側に倒して `Confirm` にする(fail closed)。`finalize` は、コマンドを
/// 実行する瞬間にしか分からないルールを加える。エージェントが押さえているキー、
/// 入力の届き先のアプリ、連続した `type` コマンドに分割されたシェル文字列である。
pub struct RuleGate {
    cfg: GateConfig,
    decider: Option<Arc<dyn Decider>>,
    fallback: Option<Arc<dyn Decider>>,
    confirmer: Option<Arc<dyn Confirmer>>,
    /// 最後に、キャレットを別の場所へ動かしうるコマンドが実行されて以降の、`type`
    /// コマンドのテキスト([`MAX_TYPE_CHARS`] 文字まで、新しいものを残す)。
    typed: Mutex<String>,
}

/// 正規化したスコア、それを出した decider の名前、その decider が画面を見るかどうか。
struct Scored {
    risk: f64,
    backend: String,
    sees_screen: bool,
}

impl RuleGate {
    pub fn new(
        cfg: GateConfig,
        decider: Option<Arc<dyn Decider>>,
        fallback: Option<Arc<dyn Decider>>,
        confirmer: Option<Arc<dyn Confirmer>>,
    ) -> Self {
        Self {
            cfg,
            decider,
            fallback,
            confirmer,
            typed: Mutex::new(String::new()),
        }
    }

    fn typed(&self) -> MutexGuard<'_, String> {
        self.typed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 連続した `type` コマンドに分割されたシェル文字列(`su`、次に `do reboot`)。
    /// 連結したテキストで判定し、連結によって各部分単独よりも悪化する場合だけ該当と
    /// する。
    fn sequence_check(&self, cmd: &Command) -> Option<Assessment> {
        let text = cmd.typed_text()?;
        let before = self.typed();
        if before.is_empty() {
            return None;
        }
        let joined = format!("{}{text}", *before);
        let class = shell_text(&joined);
        if class <= shell_text(&before).max(shell_text(text)) {
            return None;
        }
        shell_assessment(class).map(|mut a| {
            a.reason.push_str(" (across type commands)");
            a
        })
    }

    /// 自律モードの一時停止のうち、検索欄かアドレスバーに1行と Return を1回打つだけの
    /// ものは省く。焦点が不明なら省かない。ほかのルールは、このあとの `finalize` が足す。
    fn pause_is_needless(&self, cmd: &Command, a: &Assessment, now: &Situation<'_>) -> bool {
        self.cfg.autonomy == Autonomy::Auto
            && a.pause
            && a.verdict == Verdict::Confirm
            && a.reason == MULTILINE_REASON
            && now.held.is_empty()
            && matches!(cmd, Command::Type { text } if is_one_line_then_return(text))
            && now
                .focus
                .is_some_and(|f| is_search_or_address_bar(f, now.receiver))
    }

    /// 実行した内容を記録する。typed テキストは追記し、キャレットを別の場所へ動かしうる
    /// コマンド(ポインタの押下、`open`、要素コマンド)で列を打ち切る。キーでは
    /// 打ち切らない。`su` と `do reboot` の間の `press right` は、シェルが両者を連結
    /// する位置にキャレットを残したままにするためである。Deny されたコマンドは実行
    /// されなかったので記録しない。
    fn record(&self, cmd: &Command, verdict: Verdict) {
        if verdict == Verdict::Deny {
            return;
        }
        let mut typed = self.typed();
        match cmd.typed_text() {
            Some(text) => {
                typed.push_str(text);
                let extra = typed.chars().count().saturating_sub(MAX_TYPE_CHARS);
                if extra > 0 {
                    *typed = typed.chars().skip(extra).collect();
                }
            }
            None if ends_typing(cmd) => typed.clear(),
            None => {}
        }
    }

    /// `Confirm` と判定された assessment について、ユーザーに確認する(または確認しない)。
    async fn resolve(&self, cmd: &ParsedCommand, assessment: Assessment) -> Assessment {
        if assessment.verdict != Verdict::Confirm {
            return assessment;
        }
        if self.cfg.autonomy == Autonomy::Auto && !irreversible(&assessment) {
            // 取り消せない操作でなければ尋ねない。常に確認するルールは一時停止にして、
            // 実行の瞬間のルール(ほかのターミナルへの入力など)はそのまま実行する。誰も
            // 判定できなかったものも実行する(Auto は判定モデルの障害で止まらない)。
            let mut a = assessment;
            a.verdict = Verdict::Allow;
            a.reason.push_str(" (autonomy auto: not asked)");
            return a;
        }
        if self.cfg.autonomy == Autonomy::Auto && (!self.cfg.can_ask || self.confirmer.is_none()) {
            // 取り消せない操作は、利用者の許可なしには実行しない。
            let mut a = assessment;
            a.verdict = Verdict::Deny;
            a.reason
                .push_str(" (irreversible: needs the user's OK, and no one could be asked)");
            return a;
        }
        if !self.cfg.confirmations {
            let mut a = assessment;
            if a.unjudged || a.reason.contains(FLOOR_REASON) {
                a.verdict = Verdict::Deny;
                a.reason
                    .push_str(" (confirmations off, and nothing judged it: not run)");
            } else {
                a.verdict = Verdict::Allow;
                a.reason.push_str(" (confirmations off)");
            }
            return a;
        }
        if !self.cfg.can_ask {
            return assessment;
        }
        let mut a = assessment;
        let approved = match &self.confirmer {
            Some(c) => {
                a.asked = true;
                c.confirm(cmd, &a).await
            }
            None => false,
        };
        if approved {
            a.verdict = Verdict::Allow;
            a.reason.push_str(" (confirmed by user)");
        } else {
            a.verdict = Verdict::Deny;
            a.reason.push_str(" (not confirmed)");
        }
        a
    }

    /// decider 1つにリスクスコアを問い合わせる。タイムアウトで打ち切る。タイムアウト、
    /// エラー、不正な応答は、短い理由を付けた `Err` にする(キーのスクラブは models
    /// crate がエラーに対してすでに行っており、ここでは長さを制限する)。
    async fn ask(
        &self,
        decider: &dyn Decider,
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Scored, String> {
        let question = decide::risk(self.cfg.levels);
        let answers = tokio::time::timeout(
            self.cfg.timeout,
            decider.decide(std::slice::from_ref(&question), text, images),
        )
        .await
        .map_err(|_| format!("no answer within {:.1} s", self.cfg.timeout.as_secs_f64()))?
        .map_err(|e| cut(&escape_hidden(&e.to_string()), MAX_ERROR_CHARS))?;
        let raw = match answers.as_slice() {
            [answer] => answer.score(),
            _ => None,
        };
        let raw = raw
            .filter(|r| r.is_finite())
            .ok_or_else(|| "malformed risk answer".to_owned())?;
        Ok(Scored {
            risk: normalise(raw, self.cfg.levels),
            backend: decider.name().to_owned(),
            sees_screen: decider.sees_screen(),
        })
    }

    async fn risk(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment {
        let text = format!("Proposed action: {}\n{}", cmd.line, context);
        let text = text.trim();
        let started = Instant::now();
        let on_screen = cmd.command.judged_on_screen();

        let mut scored = None;
        // プライマリが答えなかった理由: `(name, error)`。
        let mut failed_primary: Option<(String, String)> = None;
        if let Some(primary) = &self.decider {
            // 画面に依存するリスクのコマンドだけが画像を付ける。`type`、safe key、`open` は
            // テキストから判定する。
            let images: Vec<SharedFrame> = if sends_image(&cmd.command) {
                frame.into_iter().collect()
            } else {
                Vec::new()
            };
            match self.ask(primary.as_ref(), text, &images).await {
                Ok(s) => scored = Some(s),
                Err(e) => failed_primary = Some((primary.name().to_owned(), e)),
            }
        }
        let mut fallback_error = None;
        if scored.is_none()
            && let Some(fallback) = &self.fallback
        {
            match self.ask(fallback.as_ref(), text, &[]).await {
                Ok(mut s) => {
                    if failed_primary.is_some() {
                        s.backend = format!("{} (fallback)", s.backend);
                        // フォールバックには、何があっても画像を渡さない。
                        s.sees_screen = false;
                    }
                    scored = Some(s);
                }
                Err(e) => fallback_error = Some(e),
            }
        }
        let decision_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
        let unavailable = failed_primary
            .as_ref()
            .map(|(name, e)| format!("risk model unavailable ({name}: {e})"));

        let mut out = match scored {
            // 画面を見ていないモデルが低いスコアを出しても、クリックや Return が何に当たるか
            // については何も言えない。
            Some(s) if on_screen && !s.sees_screen => {
                let reason = match &unavailable {
                    Some(u) => format!("{u}; the fallback cannot see the screen"),
                    None => "no model that can see the screen judged this".to_owned(),
                };
                let mut a = Assessment::unjudged(reason);
                a.risk = Some(s.risk);
                a.backend = s.backend;
                a
            }
            Some(s) if s.risk >= self.cfg.threshold => {
                let mut a =
                    Assessment::confirm(format!("risk {:.2} >= {}", s.risk, self.cfg.threshold));
                a.irreversible = true;
                a.risk = Some(s.risk);
                a.backend = s.backend;
                a
            }
            Some(s) => {
                let mut a = Assessment::allow();
                a.risk = Some(s.risk);
                a.backend = s.backend;
                a
            }
            None => {
                let reason = match (unavailable, fallback_error) {
                    (Some(u), _) => u,
                    (None, Some(e)) => format!("risk model unavailable ({e})"),
                    (None, None) => "no risk assessment available".to_owned(),
                };
                let mut a = Assessment::unjudged(reason);
                a.backend = "none".to_owned();
                a
            }
        };
        out.decision_ms = decision_ms;
        out
    }
}

/// 押さえているキーと合わせると、常に確認する combo(cmd+delete 系)になる press。
fn held_combo_confirms(cmd: &Command, held: &vsa_types::HeldState) -> bool {
    let Command::Press { keys } = cmd else {
        return false;
    };
    let mut all = held.keys.clone();
    all.extend(keys.iter().cloned());
    confirm_combo(&all).is_some()
}

/// キャレットが別の場所へ動きうるコマンド。この前後の typed テキストは、1本のシェル
/// 行にならない。
fn ends_typing(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Click { .. }
            | Command::Double { .. }
            | Command::Drag { .. }
            | Command::Open { .. }
            | Command::PressElement { .. }
            | Command::TypeElement { .. }
            | Command::FocusElement { .. }
    )
}

/// `text` の先頭から最大 `max` 文字。切り詰めたときは "..." を付ける。
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("...");
    out
}

/// 判定モデルに尋ねなくても害がないとわかるなら、その判定([`crate::harmless`])。
fn unasked(cmd: &Command, context: &str) -> Option<Assessment> {
    let target = target_of(context);
    let named = target.as_deref().and_then(role_and_name);
    let target = target.as_deref().and_then(|t| {
        let role = t.split(' ').next().unwrap_or_default();
        // 押す点のいちばん上にあり、いまの画面の要素だとわかっているものだけ。
        let sure = t == role || t.ends_with('"') || t.ends_with("(under the point, topmost)");
        sure.then_some((role, named.as_ref().map(|(_, n)| n.as_str())))
    });
    harmless(cmd, target)
}

/// 固定のルールに当たる理由が、改行だけの文字入力。
fn returns_only(cmd: &Command) -> bool {
    cmd.typed_text()
        .is_some_and(|t| t.split('\n').all(|l| l.is_empty() || is_plain_line(l)))
        && rule_check(cmd).is_some_and(|a| a.reason == MULTILINE_REASON)
}

/// `score / (levels - 1)` を 0..=1 に収めた値。
fn normalise(score: f64, levels: u8) -> f64 {
    let top = f64::from(levels.saturating_sub(1));
    let s = if top > 0.0 { score / top } else { score };
    s.clamp(0.0, 1.0)
}

#[async_trait]
impl SafetyGate for RuleGate {
    async fn assess(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment {
        // ルールが先で、リスクスコアが低くてもルールの判定は覆らない。
        let mut out = match rule_check(&cmd.command) {
            // Auto は誰にも確認しない。常に確認するルールは、一時停止(pause)になる。
            Some(mut rule) if self.cfg.autonomy == Autonomy::Auto => {
                rule.pause = rule.verdict == Verdict::Confirm;
                // 一時停止になるルール(改行で送る文など)も、取り消せない操作なら尋ねる。
                if rule.pause && needs_risk_check(&cmd.command) {
                    let judged = floor(self.risk(cmd, frame, context).await, cmd, context);
                    if irreversible(&judged) {
                        return judged;
                    }
                }
                rule
            }
            Some(rule) => rule,
            None if needs_risk_check(&cmd.command) => {
                if self.cfg.autonomy == Autonomy::Auto
                    && let Some(a) = unasked(&cmd.command, context)
                {
                    return a;
                }
                floor(self.risk(cmd, frame, context).await, cmd, context)
            }
            None => Assessment::allow(),
        };
        // 行の中では見えない要素(`press #12`)についてユーザーに確認するので、アプリと
        // 同じ形で要素名を出す(信頼できないテキストなので、サニタイズ済みのもの)。
        if out.verdict == Verdict::Confirm
            && cmd.command.element_id().is_some()
            && let Some(target) = target_of(context)
        {
            out.reason.push_str("; target: ");
            out.reason.push_str(&target);
        }
        out
    }

    /// `Auto` の、固定のルールに当たらない1行の `type` と `type #N`、改行のほかはルールに
    /// 当たらない `type` だけ。`type #N` は、
    /// 呼び出し側が、その要素にすでに焦点があると確かめたときだけ [`Self::fast_path`] に回す。
    fn may_take_fast_path(&self, cmd: &ParsedCommand) -> bool {
        self.cfg.autonomy == Autonomy::Auto
            && cmd.command.typed_text().is_some_and(|t| {
                !looks_secret(t)
                    && (is_plain_line(t) && rule_check(&cmd.command).is_none()
                        || returns_only(&cmd.command))
            })
    }

    /// `Auto` で、届き先が何のアプリかわかり、ターミナルではないときだけ。Return と削除のキーは、
    /// 画面によって送信や削除になるので通さない。
    fn may_press_unasked(&self, cmd: &Command, receiver: Option<&AppRef>) -> bool {
        let one_of = |list: &[&[&str]]| list.iter().any(|keys| cmd.is_combo(keys));
        self.cfg.autonomy == Autonomy::Auto
            && receiver.is_some_and(|app| {
                app.bundle_id.is_some()
                    && !is_terminal_app(app)
                    && (cmd.is_safe_press()
                        || one_of(ASKED_OUTRIGHT)
                        || is_page_app(app) && one_of(ASKED_OUTRIGHT_ON_PAGES))
            })
    }

    /// 名前のある普通の1行の入力欄か、書類の本文に打つだけ、または検索欄かアドレスバーに1行と
    /// Return を打つだけなら、判定モデルに尋ねない([`crate::fast`])。
    /// 届き先がわからないかターミナルのとき、欄のアプリがキーの届くアプリと違うとき、
    /// 指示か文が秘密の情報に見えるとき、キーかボタンを押さえているとき、前の `type` と
    /// つなげると危険なシェルの文になるときは、通常の判定に回す。
    fn fast_path(
        &self,
        cmd: &ParsedCommand,
        task: &str,
        now: &Situation<'_>,
    ) -> Option<Assessment> {
        let ok = self.may_take_fast_path(cmd)
            && now.held.is_empty()
            && now.keyboard.is_none()
            && now.receiver.is_some_and(|app| !is_terminal_app(app))
            && now.focus.is_some_and(|f| {
                f.keyboard_pid.is_some()
                    && f.keyboard_pid == now.receiver.map(|app| app.pid)
                    && (in_document(f, now.receiver)
                        || if returns_only(&cmd.command) {
                            // Return が、検索か移動にしかならない欄。
                            cmd.command
                                .typed_text()
                                .is_some_and(is_one_line_then_return)
                                && is_search_or_address_bar(f, now.receiver)
                        } else {
                            is_plain_field(f)
                        })
            })
            && !mentions_secret(task)
            && self.sequence_check(&cmd.command).is_none();
        ok.then(|| {
            let mut a = Assessment::allow();
            a.backend = FAST_BACKEND.to_owned();
            a.reason = "plain text into an ordinary field or a document".to_owned();
            a
        })
    }

    /// 届き先とキーボードの持ち主の `Deny` だけを見る。
    fn denied_now(&self, cmd: &ParsedCommand, now: &Situation<'_>) -> Option<Assessment> {
        let receiver = match now.receiver {
            Some(app) => Receiver::App(app),
            None if self.cfg.receiver_expected => Receiver::Unknown,
            None => Receiver::NotChecked,
        };
        let own = &self.cfg.own_terminal;
        [
            receiver_check(&cmd.command, receiver, own),
            keyboard_check(&cmd.command, now.keyboard, own),
        ]
        .into_iter()
        .flatten()
        .find(|a| a.verdict == Verdict::Deny)
    }

    /// コマンドを実行する瞬間にしか分からないルールを加え、結果が `Confirm` なら
    /// 確認する。エージェントを動かしている端末に届く入力や、実行が特定できなかった
    /// アプリへの入力は拒否する。ほかの端末への typed テキストと、safe key 以外の
    /// キー押下は確認する。押さえているキーとボタンはコマンドと組み合わせて判定する
    /// (ショートカット、修飾キー付きのクリック、ドラッグ)。typed テキストは、直前の
    /// `type` コマンドと連結したものでも判定する。どれも判定を下げることはない。
    async fn finalize(
        &self,
        cmd: &ParsedCommand,
        assessment: Assessment,
        now: &Situation<'_>,
    ) -> Assessment {
        let mut a = assessment;
        if self.pause_is_needless(&cmd.command, &a, now) {
            a = Assessment {
                verdict: Verdict::Allow,
                reason: String::new(),
                pause: false,
                ..a
            };
        }
        let receiver = match now.receiver {
            Some(app) => Receiver::App(app),
            None if self.cfg.receiver_expected => Receiver::Unknown,
            None => Receiver::NotChecked,
        };
        if let Some(rule) = receiver_check(&cmd.command, receiver, &self.cfg.own_terminal) {
            a = escalate(a, rule);
        }
        if let Some(rule) = keyboard_check(&cmd.command, now.keyboard, &self.cfg.own_terminal) {
            a = escalate(a, rule);
        }
        if let Some(mut rule) = held_check(&cmd.command, now.held) {
            // キーを押さえている場合、press も cmd+delete 系になりうる。
            rule.pause = self.cfg.autonomy == Autonomy::Auto
                && rule.verdict == Verdict::Confirm
                && held_combo_confirms(&cmd.command, now.held);
            a = escalate(a, rule);
        }
        if let Some(rule) = self.sequence_check(&cmd.command) {
            a = escalate(a, rule);
        }
        let out = self.resolve(cmd, a).await;
        self.record(&cmd.command, out.verdict);
        out
    }
}

fn severity(v: Verdict) -> u8 {
    match v {
        Verdict::Allow => 0,
        Verdict::Confirm => 1,
        Verdict::Deny => 2,
    }
}

/// assessment とルールの判定のうち、厳しい方。取得済みのリスクスコアと、
/// 「誰も判定しなかった」という状態は維持する。
fn escalate(a: Assessment, rule: Assessment) -> Assessment {
    if severity(rule.verdict) <= severity(a.verdict) {
        return a;
    }
    Assessment {
        risk: a.risk,
        decision_ms: a.decision_ms,
        unjudged: a.unjudged || rule.unjudged,
        pause: a.pause || rule.pause,
        ..rule
    }
}

/// 名前の下限。押すコマンドの対象(ボタン、リンク、メニュー項目)の名前が取り消せない
/// 操作を表していれば、点数に関わらず確認する(取り消す側のボタンは除く)。判定を
/// 厳しくする方向にしか変えない。誰も判定できなかったものにも当てる。
fn floor(a: Assessment, cmd: &ParsedCommand, context: &str) -> Assessment {
    if a.verdict != Verdict::Allow && !a.unjudged {
        return a;
    }
    let presses = matches!(
        cmd.command,
        Command::Click { .. } | Command::Double { .. } | Command::PressElement { .. }
    );
    if !presses {
        return a;
    }
    let Some(target) = target_of(context) else {
        return a;
    };
    let Some((role, name)) = role_and_name(&target) else {
        return a;
    };
    if !PRESSABLE_ROLES.contains(&role) || backs_out(&name) {
        return a;
    }
    let Some(word) = risky_word(&name) else {
        return a;
    };
    Assessment {
        verdict: Verdict::Confirm,
        reason: format!("{FLOOR_REASON} (\"{word}\")"),
        unjudged: false,
        pause: false,
        irreversible: true,
        ..a
    }
}

/// 利用者の許可なしには実行しない判定。危険度がしきい値以上か、名前の下限。
fn irreversible(a: &Assessment) -> bool {
    a.verdict == Verdict::Confirm && !a.unjudged && a.irreversible
}

/// 要素の説明(`button "Del\"ete" (under the point)`)の役割と、引用の中身
/// (`\"` と `\\` を戻したもの)。引用がなければ `None`。
fn role_and_name(target: &str) -> Option<(&str, String)> {
    let (role, rest) = target.split_once(' ')?;
    let rest = rest.strip_prefix('"')?;
    let mut name = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.push(chars.next()?),
            '"' => return Some((role, name)),
            c => name.push(c),
        }
    }
    None
}

/// brain がリスクのコンテキストに入れた要素の説明。制御文字と不可視文字を取り除き、
/// 長さを制限したもの。
fn target_of(context: &str) -> Option<String> {
    let line = context
        .lines()
        .find_map(|l| l.strip_prefix(TARGET_PREFIX))?;
    let capped: String = line.chars().take(MAX_TARGET_CHARS).collect();
    Some(escape_hidden(capped.trim()))
}

#[cfg(test)]
mod tests;
