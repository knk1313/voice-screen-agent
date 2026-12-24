//! 安全性の判定結果と、gate の契約。
//!
//! すべてのコマンドは、実行前に gate を通る。評価（ルールとリスクスコア）には
//! 副作用がなく、ストリームで届く複数のコマンドについて並行して行ってよい。
//! 確定（ユーザーへの確認）は、コマンドの順に行う。

use async_trait::async_trait;

use crate::command::ParsedCommand;
use crate::event::HeldState;
use crate::frame::SharedFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// 実行する前に、ユーザーの了承が要る。
    Confirm,
    Deny,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Confirm => "confirm",
            Self::Deny => "deny",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Assessment {
    pub verdict: Verdict,
    pub reason: String,
    /// リスクスコアを取ったときは、0..=1 に正規化した値。
    pub risk: Option<f64>,
    pub decision_ms: Option<f64>,
    pub backend: String,
    /// 誰もコマンドを判定しなかったとき true。リスクスコアが必要なのに
    /// decider が答えなかった、または画面を見られない decider しか答えなかった。
    /// 確認を切っているときは、このような `Confirm` は `Deny` になり、
    /// `Allow` になることはない。
    pub unjudged: bool,
    /// gate がこのコマンドについてユーザーに尋ねたとき（confirmer が呼ばれた）true。
    /// 答えは問わない。質問が開いている間に、画面が変わっていることがある。
    pub asked: bool,
    /// `Autonomy::Auto` のときだけ。固定のルール（decider なし）なら、このコマンドに
    /// ついて尋ねていた。コマンドは許可されるが、ユーザーが止められるように、
    /// brain は実行前に一時停止する（`BrainConfig::auto_pause`）。
    pub pause: bool,
    /// 取り消せない操作（送信、投稿、削除、支払いなど）と判定した。危険度がしきい値以上か、
    /// 対象の名前がそう読める。許可されたあとも残るので、brain は、承認されて実行したものを
    /// 繰り返さないために使う。
    pub irreversible: bool,
}

impl Assessment {
    pub fn allow() -> Self {
        Self {
            verdict: Verdict::Allow,
            reason: String::new(),
            risk: None,
            decision_ms: None,
            backend: String::new(),
            unjudged: false,
            asked: false,
            pause: false,
            irreversible: false,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Deny,
            reason: reason.into(),
            ..Self::allow()
        }
    }

    pub fn confirm(reason: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Confirm,
            reason: reason.into(),
            ..Self::allow()
        }
    }

    /// 誰もコマンドを判定できなかったための `Confirm`
    /// （[`Assessment::unjudged`] を参照）。
    pub fn unjudged(reason: impl Into<String>) -> Self {
        Self {
            unjudged: true,
            ..Self::confirm(reason)
        }
    }
}

/// 入力が届きうるアプリ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRef {
    pub pid: i32,
    /// 表示名。メッセージ専用で、これで同一性を比べてはならない。
    pub name: String,
    /// バンドル識別子（`com.apple.Terminal`）。アプリが持っている場合。
    pub bundle_id: Option<String>,
}

/// キーボードの焦点を持つ入力欄について、アクセシビリティが答えた分類の材料。
/// 文字列はアプリの文字なので信頼しない。分類に使うだけで、表示や記録には使わない。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FocusedField {
    /// `AXRole`。例: "AXTextField"。
    pub role: String,
    /// `AXSubrole`。例: "AXSearchField"。
    pub subrole: Option<String>,
    /// `AXRoleDescription`。
    pub role_description: Option<String>,
    /// 名前、タイトル、プレースホルダーのうち、人が読める最良のもの。
    pub label: Option<String>,
    /// `label` に、プレースホルダー以外の名前（タイトル、説明、ラベルの要素）があるか。
    pub named: bool,
    /// `AXIdentifier`。
    pub identifier: Option<String>,
    /// この欄を読んだアプリのプロセスID。別のアプリがキー入力を受けているとわかったとき
    /// （`AXFocusedApplication` が別のアプリを返したとき）は `None`。
    pub keyboard_pid: Option<i32>,
    /// 欄の位置と大きさ（`AXPosition`、`AXSize`）。直前のクリックの点を含むかの確認に使う。
    pub frame: Option<FieldFrame>,
}

/// グローバルなポイントでの矩形。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldFrame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl FieldFrame {
    pub fn contains(&self, p: crate::GlobalPoint) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }
}

/// コマンドを実行する時点で成り立っていること。それに依存するルールが使う。
#[derive(Clone, Copy, Debug)]
pub struct Situation<'a> {
    /// エージェントがいま保持しているもの（このコマンドと組み合わせて
    /// ルールが見るキーとボタン）。
    pub held: &'a HeldState,
    /// 入力が届くアプリ。Drive では最前面のアプリ、Background では
    /// 対象アプリ。不明なら `None`（対象のない dry-run も同じ）。
    pub receiver: Option<&'a AppRef>,
    /// キー入力が届くウィンドウの持ち主が、エージェントが入力してはいけないプロセス
    /// (メニューバーのパネルなど)のとき、そのアプリ。前面のアプリを切り替えずに
    /// キーウィンドウになるパネルがあるため、`receiver` とは別に見る。ほかのときは `None`。
    pub keyboard: Option<&'a AppRef>,
    /// キーボードの焦点を持つ入力欄。このコマンドの直前に読めたものだけを入れる。
    /// 読めない、古いかもしれない、焦点がないときは `None`（`None` は「不明」で、
    /// 不明な欄を安全な欄として扱ってはならない）。
    pub focus: Option<&'a FocusedField>,
}

impl<'a> Situation<'a> {
    /// `held` を保持していて、受信先は不明。
    pub fn held(held: &'a HeldState) -> Self {
        Self {
            held,
            receiver: None,
            keyboard: None,
            focus: None,
        }
    }
}

#[async_trait]
pub trait SafetyGate: Send + Sync {
    /// ルールとリスクスコア。ユーザーとのやり取りも、状態の変更もない。
    /// `context` は、リスクの質問に添える短い自由記述（タスクや直近のコマンド）。
    async fn assess(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment;

    /// 焦点の入力欄がわかれば、判定モデルの答えを待たずに通せるかもしれないコマンドか。
    /// true のときだけ、呼び出し側は焦点を読んで [`Self::fast_path`] を呼ぶ。
    fn may_take_fast_path(&self, _cmd: &ParsedCommand) -> bool {
        false
    }

    /// 利用者がそれだけを頼んだキー（「タブを閉じて」など）を、`receiver` に、危険度を尋ねずに
    /// 押してよいか。通したコマンドも [`Self::finalize`] に渡す。
    fn may_press_unasked(&self, _cmd: &crate::Command, _receiver: Option<&AppRef>) -> bool {
        false
    }

    /// 判定モデルの答えを待たずに通してよければ、その判定。`None` は通常の判定に回す。
    /// 呼び出し側は、返った判定も [`Self::finalize`] に渡す。`task` は利用者の指示。
    fn fast_path(
        &self,
        _cmd: &ParsedCommand,
        _task: &str,
        _now: &Situation<'_>,
    ) -> Option<Assessment> {
        None
    }

    /// 判定のあとに待った(一時停止、確認の質問)コマンドを、実行の直前にもう一度見る。待つ間に
    /// 届き先が変わって送ってはいけなくなっていれば、その理由。尋ねることはしない。
    fn denied_now(&self, _cmd: &ParsedCommand, _now: &Situation<'_>) -> Option<Assessment> {
        None
    }

    /// 評価を最終的な判定にする。`Confirm` のときは、ユーザーに尋ねる。
    /// コマンドの順に、実行の直前で呼ばれる。そのため `now` は、その時点の状況を
    /// 表す。エージェントが保持しているものと、入力を受け取るアプリである。
    /// それに依存するルール（押されているキー、エージェントを動かしている
    /// ターミナル）は、ここで適用する。
    ///
    /// gate が尋ねられるときの結果は `Allow` か `Deny`。`Confirm` が返るのは
    /// 「尋ねられなかった」という意味である。live でなければ、呼び出し側は
    /// 「尋ねることになる」と報告する。live なら、呼び出し側はコマンドを
    /// 実行してはならない。
    async fn finalize(
        &self,
        cmd: &ParsedCommand,
        assessment: Assessment,
        now: &Situation<'_>,
    ) -> Assessment;
}

/// コマンドを実行してよいか、ユーザーに尋ねる。答えがなければ、拒否と同じ。
#[async_trait]
pub trait Confirmer: Send + Sync {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_set_unjudged_only_for_unjudged() {
        assert!(!Assessment::allow().unjudged);
        assert!(!Assessment::deny("x").unjudged);
        assert!(!Assessment::confirm("x").unjudged);
        let u = Assessment::unjudged("risk model unavailable");
        assert_eq!((u.verdict, u.unjudged), (Verdict::Confirm, true));
        assert_eq!(u.reason, "risk model unavailable");
    }

    #[test]
    fn situation_from_held_has_no_receiver() {
        let held = HeldState::default();
        let s = Situation::held(&held);
        assert!(s.receiver.is_none() && s.held.is_empty());
    }
}
