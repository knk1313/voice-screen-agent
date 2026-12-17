//! [`crate::Brain`] の設定と依存。

use std::sync::Arc;
use std::time::Duration;

use vsa_types::{
    Activity, AppRef, Autonomy, CommandSink, CoordinateSpace, Decider, Effort, ElementSource,
    EventLog, FrameFeed, GlobalPoint, InterruptFlag, Mode, NullLog, NullPresenter, Presenter,
    Provider, SafetyGate, SessionClock, StopFlag,
};

/// ポインタのいまの位置。グローバルなポイントで表す（`None` は不明）。
pub type CursorFn = Arc<dyn Fn() -> Option<GlobalPoint> + Send + Sync>;
/// 最前面のアプリの名前（`None` は不明）。
pub type FrontmostAppFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;
/// いま入力が届くアプリ。Drive では最前面のアプリ、Background では
/// 対象アプリ（`None` は不明）。
/// いま、キーボードの焦点を持つ入力欄を読む。読めない、焦点がないときは `None`。
pub type FocusFn = Arc<dyn Fn() -> Option<vsa_types::FocusedField> + Send + Sync>;
pub type ReceiverFn = Arc<dyn Fn() -> Option<AppRef> + Send + Sync>;
/// エージェントがいま入力を投稿してよいか。だめなときは `Err` が理由を
/// 伝える（例: "Secure Input hides keys from the kill switch"）。
pub type CanActFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// 同じ画面に戻るループ（[`crate::progress`]）の扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopCheck {
    /// 指紋を取らない。
    Off,
    /// 指紋と、前のターンとの違いをログに書くだけ。
    Log,
    /// ループを見つけたら、次のターンのフィードバックで伝える。
    Feedback,
    /// フィードバックに加え、2 回目からのループでは、そのターンだけ考える量を上げる。
    Escalate,
}

/// プランナーのループの上限と振る舞い。
#[derive(Clone, Debug)]
pub struct BrainConfig {
    /// 1 回の実行あたりのプランナーのターン数。
    pub max_turns: u32,
    /// 1 回の実行に使える実時間の予算（秒）。
    pub max_seconds: f64,
    /// プランナーの返信 1 回あたりの出力トークンの上限。思考もここに数えられ、
    /// 足りないと思考だけで打ち切られて、そのターンのコマンドがなくなる。
    pub max_tokens: u32,
    /// プランナーが返信の前に考える量。`None` ならモデルの既定（Haiku 5.5 は medium）。
    pub effort: Option<Effort>,
    /// 文字入力がうまくいった直後のターンだけ、モデルに考えさせない。最初のターンと、
    /// エラー、割り込み、完了の差し戻しのあとは考えさせる。思考を切れないモデルでは無視する。
    pub quick_turns: bool,
    /// 同じ画面に戻るループの扱い。
    pub loop_check: LoopCheck,
    /// 操作のあと、画面が反応するのを待つ時間。
    pub app_response_timeout: Duration,
    pub mode: Mode,
    /// コマンドが OS に届くかどうか。既定ではオフ。実行は、そのモードが行うはずの
    /// ことを、計画し、判定し、記録するだけで、何も投稿しない。
    pub live: bool,
    /// モデルが `done` と書いたとき、decider に `step_done` を尋ねる。
    pub verify_done: bool,
    /// `step_done` がこれを下回れば、続けるか、未検証として報告する。
    pub done_threshold: f64,
    /// 操作したターンのあと、次のプランナーのターンが始まるのと並行して、
    /// タスク全体について `step_done` を尋ねる。これ以上なら、実行は検証済みで
    /// 終わり、そのターンのコマンドは実行されない。`None` で無効にする。
    pub early_done_threshold: Option<f64>,
    /// ストリームの途中での、計画が古くなっていないかの検査。`None` は、
    /// `Autonomy::Ask` で操作する実行のときだけオンにする。
    pub replan_check: Option<bool>,
    /// フレームのこの割合より小さい画面の変化は、`needs_replan` に
    /// 尋ねない。
    pub replan_min_area: f64,
    /// プランナーが X Y をどう書くか。`None` は、プロバイダの慣例に従う。
    pub coordinate_space: Option<CoordinateSpace>,
    /// ターンのフレームの要素テーブルを、時間を区切って待つ。
    pub element_wait: Duration,
    /// 割り込みのあと、ループが再計画するまでに、ユーザーが入力に触れずに
    /// いなければならない時間。
    pub idle_before_resume: Duration,
    /// decider の 1 回の呼び出し（`step_done`、`needs_replan`）の上限時間。
    pub decision_timeout: Duration,
    /// 実行が最初のフレームを待つ時間。
    pub first_frame_timeout: Duration,
    /// プランナーの返信 1 回で実行するコマンド行の数。それ以降の行は
    /// フィードバック付きで無視する（暴走した返信が、長く盲目的に操作することはない）。
    pub max_commands_per_turn: u32,
    /// 最新のフレーム（またはその最後の検証）がこれより古いとき、
    /// live の実行は計画を拒む。キャプチャがエラーを報告したかどうかは問わない。
    pub stale_frame_limit: Duration,
    /// `needs_replan` がこれ以上なら、ストリーム中のターンを中断する。
    pub replan_threshold: f64,
    /// 自分の変更を伴うディスパッチの直後にこの程度の画面変化があっても、
    /// それはアプリが私たちに反応しているのであって、古い計画ではない。
    pub own_dispatch_window: Duration,
    /// `Ask`（ここでの既定）: `docs/design/turn-loop.md` の「画面での判定」の
    /// すべての検査（画面で判定するコマンドは、返信の最後の操作のあとのフレームで
    /// 判定し直し、その画面が保たれている間だけ実行する）、早期の `step_done`、
    /// 再計画の監視。
    /// `Auto`: そのどれも行わない。行はパースした瞬間にディスパッチし、
    /// `done` は 1 度だけ検証する。
    pub autonomy: Autonomy,
    /// `Autonomy::Auto` で操作する実行のとき、固定のルールなら尋ねるはずの
    /// コマンド（`Assessment::pause`）の前に、`Presenter::pausing` で表示して待つ時間。
    /// 待っている間に stop や操作の引き継ぎがあれば、コマンドは飛ばす。
    /// 0 なら、すぐに実行する。
    pub auto_pause: Duration,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            max_turns: 30,
            max_seconds: 300.0,
            max_tokens: 1500,
            effort: Some(Effort::Low),
            quick_turns: false,
            loop_check: LoopCheck::Log,
            app_response_timeout: Duration::from_millis(1500),
            mode: Mode::Drive,
            live: false,
            verify_done: true,
            done_threshold: 0.5,
            early_done_threshold: Some(0.8),
            replan_check: None,
            replan_min_area: 0.02,
            coordinate_space: None,
            element_wait: Duration::from_millis(300),
            idle_before_resume: Duration::from_millis(1500),
            decision_timeout: Duration::from_secs(8),
            first_frame_timeout: Duration::from_secs(5),
            max_commands_per_turn: 12,
            stale_frame_limit: Duration::from_secs(5),
            replan_threshold: 0.6,
            own_dispatch_window: Duration::from_secs(1),
            autonomy: Autonomy::Ask,
            auto_pause: Duration::from_secs(3),
        }
    }
}

impl BrainConfig {
    /// コマンドが OS に届きうるなら true。live で、かつ Guide モードでない。
    pub fn acts(&self) -> bool {
        self.live && self.mode != Mode::Guide
    }

    /// ストリームの途中での、計画が古くなっていないかの検査を行うか
    /// （Guide モードでは行わない。既定では、`Autonomy::Ask` で操作する実行のときだけ）。
    pub fn replan_enabled(&self) -> bool {
        self.mode != Mode::Guide && self.replan_check.unwrap_or(self.acts() && self.asks())
    }

    /// `Autonomy::Ask`: 画面の検査、早期の `step_done`、再計画の監視が
    /// オンになる。
    pub fn asks(&self) -> bool {
        self.autonomy == Autonomy::Ask
    }
}

/// brain がやり取りする相手のすべて。
pub struct BrainDeps {
    pub provider: Arc<dyn Provider>,
    pub decider: Option<Arc<dyn Decider>>,
    pub feed: Arc<dyn FrameFeed>,
    /// 所有する。1 つのディスパッチャが、コマンドを順に実行する。
    pub sink: Box<dyn CommandSink>,
    pub gate: Arc<dyn SafetyGate>,
    pub clock: SessionClock,
    pub stop: StopFlag,
    pub interrupt: InterruptFlag,
    pub presenter: Arc<dyn Presenter>,
    pub log: Arc<dyn EventLog>,
    /// アクセシビリティの要素テーブル（background モード）。
    pub elements: Option<Arc<dyn ElementSource>>,
    /// ユーザーが操作していない時間（割り込みのあとで再開するため）。
    pub activity: Option<Arc<dyn Activity>>,
    pub cursor: Option<CursorFn>,
    pub frontmost_app: Option<FrontmostAppFn>,
    /// コマンドを確定する直前ごとに読む。gate が、エージェントを動かしている
    /// ターミナルに届いてしまう入力を、拒否できるようにするため。
    pub receiver: Option<ReceiverFn>,
    /// 入力を投稿するコマンドを実行する直前に検査する（`say`、`note`、
    /// show コマンドなどの前では検査しない）。`Err` のときは、押されている入力を離し、
    /// その理由でコマンドを飛ばして、ターンを終わらせる。
    pub can_act: Option<CanActFn>,
    /// コマンドを確定する直前ごとに読む。キー入力が届くウィンドウの持ち主が、入力しては
    /// いけないプロセスなら、そのアプリ(gate がキーを拒否する)。
    pub keyboard: Option<ReceiverFn>,
    /// 一時停止になりうる(`Assessment::pause`)テキスト入力コマンドを確定する直前にだけ
    /// 読む(AX の往復を、一時停止のルールが働くコマンドに限るため)。gate が、検索欄と
    /// アドレスバーへの1行の入力に自律モードの一時停止を省けるようにするため。ターン冒頭の要素表の `focused` は、
    /// モデルの応答を待つ間に古くなるので、代わりには使わない。
    pub focus: Option<FocusFn>,
    /// 区切りフラグ。立つと、まだ始めていないコマンドを始めず、実行中のコマンドと
    /// `done` の確認を終えてから、実行を `Stopped`(要約 `superseded`)で終える。
    /// 次の指示が来たときにサーバーが立てる。既定は立たないフラグ。
    pub wrap_up: InterruptFlag,
}

impl BrainDeps {
    /// 必須の部品。それ以外はすべて空で始まる（decider なし、新しい
    /// 時計とフラグ、presenter の出力なし、ログなし）。
    pub fn new(
        provider: Arc<dyn Provider>,
        feed: Arc<dyn FrameFeed>,
        sink: Box<dyn CommandSink>,
        gate: Arc<dyn SafetyGate>,
    ) -> Self {
        Self {
            provider,
            decider: None,
            feed,
            sink,
            gate,
            clock: SessionClock::new(),
            stop: StopFlag::new(),
            interrupt: InterruptFlag::new(),
            presenter: Arc::new(NullPresenter),
            log: Arc::new(NullLog),
            elements: None,
            activity: None,
            cursor: None,
            frontmost_app: None,
            receiver: None,
            can_act: None,
            keyboard: None,
            focus: None,
            wrap_up: InterruptFlag::new(),
        }
    }
}
