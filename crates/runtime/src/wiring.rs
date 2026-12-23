//! セッションの部品を組み立てる: モデル、フレームのソース、コマンドの sink、
//! 安全ゲート、brain の設定。エージェントのロジックはここにはなく、ライブラリの
//! 型の中から選ぶだけである。
//!
//! [`plan_session`] は、`(mode, live)` を brain の設定、ゲートの設定、sink、引き継ぎ
//! ポリシーに変換する唯一の場所である。そのため、3つの liveness のフラグ(brain、
//! ゲート、executor)が食い違うことはない。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vsa_act::{EventExecutor, RecordingBackend};
use vsa_brain::{BrainConfig, FocusFn, LoopCheck, ReceiverFn};
use vsa_capture::{CaptureConfig, Capturer, FocusArea, FocusAreaFn, FrameRing, ReplayGrabber};
use vsa_macos::{
    AppInfo, CgEventBackend, CliGrabber, DisplaySwitch, FilterInvalidator, GrabOptions, MacOpener,
    ScreenshotGrabber,
};
use vsa_macos_ax::{AxElementSource, BackgroundExecutor, DriveElementSource, DriveExecutor};
use vsa_models::{
    FakeProvider, LocalDecider, ModelConfig, default_decider_for, is_fake_spec, required_key_env,
};
use vsa_safety::{GateConfig, RuleGate, Takeover};
use vsa_types::decide::Decider;
use vsa_types::{
    AppOpener, AppRef, Autonomy, CommandSink, Confirmer, CoordinateSpace, DisplayGeometry, Effort,
    ElementSource, InterruptFlag, Mode, PostTarget, Provider, ScreenGrabber, SessionClock,
    StopFlag, Stt,
};

use crate::input::SharedInput;

/// macOS でのスクリーンショットの撮り方。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureKind {
    /// ScreenCaptureKit によるワンショットのスクリーンショット。
    #[default]
    Sck,
    /// `/usr/sbin/screencapture`(遅いフォールバック。overlay は隠せない)。
    Cli,
}

/// セッションのモデルの spec。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelChoice {
    pub provider: String,
    /// `None`: planner 自身のモデル(`default_decider_for`)。
    pub decider: Option<String>,
    /// speech-to-text。音声入力のときだけ使う。
    pub stt: Option<String>,
}

/// 環境変数名を値に解決する(`None`: 未設定)。
pub type KeyLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// 再生する画像1枚を「画面に表示している」時間の長さ。
const REPLAY_PERIOD: Duration = Duration::from_secs(1);
/// planner のために保持するフレーム数。
const RING_SIZE: usize = 8;
/// オフラインのキーワードヒューリスティックの decider の spec。選んだ decider に
/// キーがないときに使う。(画面を見られない decider をゲートがどう扱うかは
/// `Decider::sees_screen` で決まり、この名前では決して決まらない。)
pub const LOCAL_DECIDER: &str = "local";

/// コマンドの届け先。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkKind {
    /// イベントを計画するだけで、何も送らない(Drive のドライランと、Guide)。
    Plan,
    /// システムのイベントストリーム: 実際のポインタとキーボード。
    Hid,
    /// 1つのアプリの中に、アクセシビリティ経由で届ける。フォールバックとして、その
    /// pid へのイベントを使う(Background。live でもドライランでも)。
    App,
}

/// `(mode, live)` から決まるセッションの設定。
#[derive(Clone, Debug)]
pub struct SessionPlan {
    pub brain: BrainConfig,
    pub gate: GateConfig,
    pub sink: SinkKind,
    pub takeover: Takeover,
    /// Drive モードで、前面のアプリの要素テーブルを使う。
    pub drive_elements: bool,
}

impl SessionPlan {
    /// コマンドが OS に届く: kill switch、端末、yes が必要。
    pub fn acts(&self) -> bool {
        self.brain.acts()
    }

    /// ポインティングとインクを端末に出力する(guide モードの答え)。
    pub fn show_targets(&self) -> bool {
        self.brain.mode == Mode::Guide
    }
}

/// mode に依存しないオプション。
#[derive(Clone, Copy, Debug)]
pub struct PlanOptions {
    pub autonomy: Autonomy,
    pub coords: Option<CoordinateSpace>,
    pub max_turns: u32,
    pub max_seconds: f64,
    pub auto_pause: Duration,
    pub effort: Option<Effort>,
    pub quick_turns: bool,
    pub loop_check: LoopCheck,
    /// Drive モードは、前面のアプリの要素テーブルを読む(再生したフレームのときは
    /// 読まない。テーブルが別の画面を表してしまうため)。
    pub drive_elements: bool,
}

impl Default for PlanOptions {
    fn default() -> Self {
        let brain = BrainConfig::default();
        Self {
            autonomy: Autonomy::Ask,
            coords: None,
            max_turns: brain.max_turns,
            max_seconds: brain.max_seconds,
            auto_pause: brain.auto_pause,
            effort: brain.effort,
            quick_turns: brain.quick_turns,
            loop_check: brain.loop_check,
            drive_elements: false,
        }
    }
}

/// Drive モードで、1ターンが前面のアプリのテーブルを待つ時間(走査そのものは、
/// 約 0.8 秒で打ち切る)。
const DRIVE_ELEMENT_WAIT: Duration = Duration::from_millis(1000);

/// liveness に依存するすべての設定を導く、唯一の関数。Guide は動作しないので、
/// Guide で `live` を指定するとエラーになる。
pub fn plan_session(mode: Mode, live: bool, opts: PlanOptions) -> Result<SessionPlan, String> {
    if live && mode == Mode::Guide {
        return Err("guide mode never acts: leave out --live.".to_owned());
    }
    let sink = match (mode, live) {
        (Mode::Guide, _) | (Mode::Drive, false) => SinkKind::Plan,
        (Mode::Drive, true) => SinkKind::Hid,
        (Mode::Background, _) => SinkKind::App,
    };
    let defaults = BrainConfig::default();
    let brain = BrainConfig {
        mode,
        live,
        coordinate_space: opts.coords,
        autonomy: opts.autonomy,
        max_turns: opts.max_turns,
        max_seconds: opts.max_seconds,
        auto_pause: opts.auto_pause,
        effort: opts.effort,
        quick_turns: opts.quick_turns,
        loop_check: opts.loop_check,
        element_wait: if mode == Mode::Drive && opts.drive_elements {
            DRIVE_ELEMENT_WAIT
        } else {
            defaults.element_wait
        },
        ..defaults
    };
    let gate = GateConfig {
        can_ask: brain.acts(),
        autonomy: opts.autonomy,
        ..GateConfig::default()
    };
    Ok(SessionPlan {
        gate,
        sink,
        takeover: Takeover::for_mode(mode, live),
        drive_elements: opts.drive_elements && mode == Mode::Drive,
        brain,
    })
}

/// キー変数の上書き(`vendor`, `ENV`)、base URL(`vendor`, `URL`)、キーの lookup を
/// すべて適用したモデル設定。
pub fn model_config(
    key_envs: &[(String, String)],
    base_urls: &[(String, String)],
    lookup: Option<&KeyLookup>,
) -> ModelConfig {
    let mut cfg = ModelConfig::default();
    for (vendor, env) in key_envs {
        cfg = cfg.with_key_env(vendor, env);
    }
    for (vendor, url) in base_urls {
        cfg = cfg.with_base_url(vendor, url);
    }
    if let Some(f) = lookup {
        let f = Arc::clone(f);
        cfg = cfg.with_key_lookup(move |name| f(name));
    }
    cfg
}

/// 変数が設定されていて、空白でないとき true。値はそれ以上読まない。
pub fn env_is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

/// キー変数が設定されているかどうか。`lookup` があればそれを通し、なければ
/// プロセスの環境で調べる。値は保持しない。
pub fn key_is_set(lookup: Option<&KeyLookup>, name: &str) -> bool {
    match lookup {
        Some(f) => f(name).is_some_and(|v| !v.trim().is_empty()),
        None => env_is_set(name),
    }
}

/// `spec` が必要とする変数のうち、設定されていないもの(あれば)。`present` は変数が
/// 設定されているかを返す(テストが環境を必要としないように、注入する)。
pub fn missing_key_env(
    spec: &str,
    cfg: &ModelConfig,
    present: &dyn Fn(&str) -> bool,
) -> Option<String> {
    required_key_env(spec, cfg).filter(|env| !present(env))
}

/// run が使う decider の spec。フォールバックしたときは、その通知も返す:
/// `--decider`、なければ planner 自身のモデル(`default_decider_for`)。それに
/// 設定されていないキーが必要なら、オフラインの `local` decider。
pub fn decider_choice(
    m: &ModelChoice,
    cfg: &ModelConfig,
    present: &dyn Fn(&str) -> bool,
) -> (String, Option<String>) {
    let spec = m
        .decider
        .clone()
        .unwrap_or_else(|| default_decider_for(&m.provider));
    match missing_key_env(&spec, cfg, present) {
        Some(env) => (
            LOCAL_DECIDER.to_owned(),
            Some(format!(
                "decider {spec}: {env} is not set, using the offline 'local' decider"
            )),
        ),
        None => (spec, None),
    }
}

/// decider が画面を見られない(`!Decider::sees_screen()`。たとえばオフラインの
/// `local`)とき、live の `Autonomy::Ask` セッションがどうなるか: リスクが画面に
/// 依存するコマンドは判定されないので、確認する。
pub fn blind_decider_warning(decider: &str) -> String {
    format!(
        "WARNING: live run with a decider that cannot see the screen ({}): risk checks are \
         keyword-only (send, delete, pay, password...). Clicks, drags, double clicks, holding \
         the mouse, element presses and every key press except arrows, Tab, Escape and a few \
         safe shortcuts ask you every time (nothing can judge them from the screen). Typing \
         and open run unless a keyword or a fixed rule flags them. Set the decider's API key \
         for screen-aware risk checks, or use --autonomy auto.",
        vsa_types::text::escape_hidden(decider)
    )
}

/// `Autonomy::Auto` の live の実行を開始するときの行。
pub const AUTO_LINE: &str = "autonomy auto: the agent acts without asking, except before \
     what cannot be undone (send, post, delete, pay, credentials): that needs your OK, and \
     without anyone to ask it is not run. It never types dangerous shell commands or into the \
     app that runs it, pauses a few seconds before the cmd+delete family and text that presses \
     Return (stop it then), and your own mouse or keyboard input takes over in drive mode.";

/// テスト用の代役は、live の実行を判定してはならない: fake の decider はすべてを
/// 0 と採点する。
pub fn check_live_decider(acts: bool, decider_spec: &str) -> Result<(), String> {
    if acts && is_fake_spec(decider_spec) {
        return Err(format!(
            "the decider {} is a test double (it scores every command as safe): a live run \
             needs a real decider, or leave out --decider.",
            vsa_types::text::escape_hidden(decider_spec)
        ));
    }
    Ok(())
}

/// planner。キーがないときは、変数名を示すエラーにする。`fake_replies` は、`fake:`
/// planner の台本を置き換える(テスト用)。
pub fn planner(
    spec: &str,
    cfg: &ModelConfig,
    fake_replies: &[String],
) -> Result<Arc<dyn Provider>, String> {
    if !fake_replies.is_empty() {
        let model = spec.trim().strip_prefix("fake:").unwrap_or("script");
        return Ok(Arc::new(
            FakeProvider::new(model).with_replies(fake_replies.iter().cloned()),
        ));
    }
    vsa_models::provider(spec, cfg).map_err(|e| format!("planner {spec}: {e}"))
}

/// `spec` の decider([`decider_choice`] がすでに選んだもの)。
pub fn decider(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Decider>, String> {
    vsa_models::decider(spec, cfg).map_err(|e| format!("decider {spec}: {e}"))
}

/// speech-to-text(キーがないことは、呼び出し側が検査する)。
pub fn stt(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Stt>, String> {
    vsa_models::stt(spec, cfg).map_err(|e| format!("speech-to-text {spec}: {e}"))
}

/// ルールゲート: 選んだ decider が先で、オフラインのものがフォールバック。計画が
/// 確認できるなら `confirmer`。vsa を動かしている端末の pid(そこに届く入力は拒否
/// する)。brain がコマンドごとに届き先を読むか(`receiver_expected`: 読む場合は、
/// 判別できない届き先も拒否する)。画面を見られない decider は、ゲートが扱う
/// (`Decider::sees_screen`)。
pub fn gate(
    plan: &SessionPlan,
    decider: Arc<dyn Decider>,
    confirmer: Option<Arc<dyn Confirmer>>,
    own_terminal: Vec<i32>,
    receiver_expected: bool,
) -> Arc<RuleGate> {
    let confirmer = confirmer.filter(|_| plan.gate.can_ask);
    let cfg = GateConfig {
        own_terminal,
        receiver_expected: receiver_expected && plan.acts(),
        ..plan.gate.clone()
    };
    Arc::new(RuleGate::new(
        cfg,
        Some(decider),
        Some(Arc::new(LocalDecider::new())),
        confirmer,
    ))
}

/// 今、誰が入力を受け取るか(ゲート用): live の drive の実行では最前面のアプリ、
/// background モードでは対象のアプリ。それ以外の実行では `None`(どのアプリにも
/// 届かない)。
pub fn receiver(plan: &SessionPlan, target: Option<&AppInfo>) -> Option<ReceiverFn> {
    match (plan.sink, target) {
        (SinkKind::App, Some(t)) => {
            let app = AppRef::from(t.clone());
            Some(Arc::new(move || Some(app.clone())))
        }
        // 認証の画面は、最前面のアプリにならずに出ることがある。見えていれば、届き先とみなして
        // 入力を断る(gate の `receiver_check`)。
        (SinkKind::Hid, _) => Some(Arc::new(|| {
            vsa_macos::auth_prompt()
                .or_else(vsa_macos::frontmost_app)
                .map(AppRef::from)
        })),
        _ => None,
    }
}

/// キー入力が届くウィンドウの持ち主を見るフック(gate 用): live の drive の実行だけ。
/// キーボードの焦点を持つアプリが `protected` のどれかなら、そのアプリを返す
/// ([`keyboard_owner`])。background モードでは、キーは対象のプロセスに直接送るので要らない。
pub fn keyboard(plan: &SessionPlan, protected: Vec<i32>) -> Option<ReceiverFn> {
    match plan.sink {
        SinkKind::Hid if !protected.is_empty() => Some(Arc::new(move || {
            keyboard_owner(vsa_macos_ax::focused_app_pid(), &protected)
        })),
        _ => None,
    }
}

/// キーボードの焦点を持つアプリ(`focused`)が、入力してはいけないプロセスならその
/// アプリ。メニューバーのパネルは前面のアプリを切り替えずにキーウィンドウになるので、
/// 前面のアプリだけを見ると、エージェントのキーがパネルの入力欄に入る。焦点が分からない
/// ときは `None` で、前面のアプリの判定([`receiver`])に任せる。
pub fn keyboard_owner(focused: Option<i32>, protected: &[i32]) -> Option<AppRef> {
    let pid = focused.filter(|p| protected.contains(p))?;
    Some(AppRef {
        pid,
        name: format!("process {pid}"),
        bundle_id: None,
    })
}

/// grabber と、ScreenCaptureKit の場合はコンテンツフィルターを作り直させるハンドル
/// (overlay は、自分のウィンドウが変わったときにこれを呼ぶ)。
pub struct Grabber {
    pub grabber: Box<dyn ScreenGrabber>,
    pub invalidator: Option<FilterInvalidator>,
    /// 撮るディスプレイを変えるハンドル。画像の再生にはない。
    pub switch: Option<DisplaySwitch>,
}

/// ScreenCaptureKit から見た Screen Recording: preflight
/// (`CGPreflightScreenCaptureAccess`)は、端末の下で動かすツールでは
/// ScreenCaptureKit と食い違うことがある。そのため、ScreenCaptureKit の grabber を
/// 作れたとき(`sck_grabber_made`)は、preflight が報告した Screen Recording の
/// 不足を無視する。作れなかったときは、そのまま残す。`None`: screencapture の
/// フォールバックで、その場合は preflight が決める。
pub fn screen_recording_by_capture(
    mut missing: Vec<vsa_macos::MissingPermission>,
    sck_grabber_made: Option<bool>,
) -> Vec<vsa_macos::MissingPermission> {
    if sck_grabber_made == Some(true) {
        missing.retain(|m| m.kind != vsa_macos::PermissionKind::ScreenRecording);
    }
    missing
}

/// 撮るディスプレイ: `pid` のアプリ(不明なら最前面)のウィンドウがある画面。そのアプリに
/// ウィンドウがなければ、まだつながっている `current`、ポインタの下の画面、メインの画面の順に選ぶ。
pub fn display_to_capture(
    pid: Option<i32>,
    skip_pids: &[i32],
    current: u32,
) -> Option<DisplayGeometry> {
    vsa_macos::working_display(pid, skip_pids)
        .or_else(|| {
            vsa_macos::displays()
                .into_iter()
                .find(|d| d.display_id == current)
        })
        .or_else(vsa_macos::display_under_cursor)
        .or_else(|| vsa_macos::displays().into_iter().next())
}

/// 再生する画像、または macOS ではポインタの下の画面(ランタイムは、指示の始めに
/// [`display_to_capture`] の画面へ切り替える)。`hide_pids` のプロセスのウィンドウは、
/// ScreenCaptureKit の画像に写さない(自分自身のウィンドウはいつも写さない)。
pub fn grabber(
    frames: &[PathBuf],
    kind: CaptureKind,
    hide_pids: &[i32],
) -> Result<Grabber, String> {
    if !frames.is_empty() {
        let g = ReplayGrabber::new(frames.to_vec(), REPLAY_PERIOD)
            .map_err(|e| format!("cannot replay frames: {e}"))?;
        return Ok(Grabber {
            grabber: Box::new(g),
            invalidator: None,
            switch: None,
        });
    }
    if !cfg!(target_os = "macos") {
        return Err(format!(
            "screen capture needs macOS (this is {}). Pass --frames a.png b.png to replay images.",
            std::env::consts::OS
        ));
    }
    let display = vsa_macos::display_under_cursor()
        .or_else(|| vsa_macos::displays().into_iter().next())
        .ok_or("no display found to capture")?;
    match kind {
        CaptureKind::Sck => {
            let options = GrabOptions {
                exclude_pids: hide_pids.to_vec(),
                ..GrabOptions::default()
            };
            let g = ScreenshotGrabber::new(display, options)
                .map_err(|e| format!("screen capture: {e}"))?;
            let invalidator = Some(g.invalidator());
            let switch = Some(g.display_switch());
            Ok(Grabber {
                grabber: Box::new(g),
                invalidator,
                switch,
            })
        }
        CaptureKind::Cli => {
            let g = CliGrabber::new(display).map_err(|e| format!("screen capture: {e}"))?;
            let switch = Some(g.display_switch());
            Ok(Grabber {
                grabber: Box::new(g),
                invalidator: None,
                switch,
            })
        }
    }
}

/// 操作中のアプリの範囲を返すフック。操作する Drive の実行だけに付ける。Background では、
/// 操作するアプリが最前面とは限らないので付けない。`skip_pids` は画像に写さないプロセス。
pub fn focus_area(plan: &SessionPlan, skip_pids: Vec<i32>) -> Option<FocusAreaFn> {
    (plan.sink == SinkKind::Hid).then(|| -> FocusAreaFn {
        let mut skip = skip_pids;
        // このプロセスのウィンドウ(オーバーレイ)も画像に写らない。
        skip.extend(i32::try_from(std::process::id()));
        let mut before = Vec::new();
        Box::new(move |display, width, height| {
            let (include, now) = vsa_macos::working_area(display, width, height, &skip)?;
            // 画像は、前回と今回の一覧の間に撮っている。動いている窓は、両方の位置を除く。
            let mut exclude = std::mem::replace(&mut before, now.clone());
            exclude.extend(now);
            Some(FocusArea { include, exclude })
        })
    })
}

/// 新しい ring へのキャプチャを用意する。run が始まるまでは、1枚も撮らない。
pub fn start_capture(
    grabber: Box<dyn ScreenGrabber>,
    clock: SessionClock,
    focus: Option<FocusAreaFn>,
) -> (Arc<FrameRing>, Capturer) {
    let ring = Arc::new(FrameRing::new(RING_SIZE));
    let cfg = CaptureConfig {
        start_idle: true,
        ..CaptureConfig::from_env()
    };
    let capturer = Capturer::start_with_focus(grabber, Arc::clone(&ring), clock, cfg, focus);
    (ring, capturer)
}

/// セッションが作ったあとで、overlay が grabber の [`FilterInvalidator`] を見つける
/// 場所(overlay が先にメインスレッドで起動する)。
#[derive(Clone, Default)]
pub struct InvalidatorSlot(Arc<Mutex<Option<FilterInvalidator>>>);

impl InvalidatorSlot {
    pub fn set(&self, inv: Option<FilterInvalidator>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = inv;
        }
    }

    /// overlay の「ウィンドウが変わった」コールバック。
    pub fn callback(&self) -> Box<dyn Fn() + Send> {
        let slot = Arc::clone(&self.0);
        Box::new(move || {
            if let Ok(slot) = slot.lock()
                && let Some(inv) = slot.as_ref()
            {
                inv.invalidate();
            }
        })
    }
}

/// background モードが操作するアプリ: `--target-app`(起動中のアプリ)、なければ
/// vsa を動かしている端末ではない、最前面のアプリ
/// (`vsa_macos::default_target_app`)。
pub fn target_app(name: Option<&str>, skip: &[i32]) -> Result<AppInfo, String> {
    match name {
        Some(n) => vsa_macos::find_app(n).ok_or_else(|| {
            format!(
                "{} is not running. Open it first, or leave out --target-app to use the app in \
                 front.",
                vsa_types::text::escape_hidden(n)
            )
        }),
        None => vsa_macos::default_target_app()
            .filter(|a| !skip.contains(&a.pid))
            .ok_or_else(|| {
                "no app other than this terminal is in front; name one with --target-app".to_owned()
            }),
    }
}

/// コマンド sink の構成要素。
pub struct SinkParts {
    pub sink: Box<dyn CommandSink>,
    /// brain が読む要素テーブル: 対象のアプリのもの(Background)、前面のアプリのもの
    /// (要素つきの Drive)。
    pub elements: Option<Arc<dyn ElementSource>>,
    /// 焦点の入力欄を読むフック(gate 用)。live の要素つき Drive だけ。
    pub focus: Option<FocusFn>,
}

/// 最前面のアプリの pid。読んではならない場合(エージェントをホストしているアプリ)
/// や不明な場合は `None`。
pub type FrontPid = Arc<dyn Fn() -> Option<i32> + Send + Sync>;

/// 焦点の入力欄を読むフック。実際に入力する Drive の実行(`SinkKind::Hid`)だけに付ける。
/// dry-run と background では `None`(gate は焦点を「不明」として扱い、一時停止を残す)。
fn focus_hook(sink: SinkKind, source: &Arc<DriveElementSource>) -> Option<FocusFn> {
    let source = Arc::clone(source);
    (sink == SinkKind::Hid).then(|| -> FocusFn { Arc::new(move || source.focused_field()) })
}

/// plan のほかに、sink が必要とするすべて。
pub struct SinkDeps<'a> {
    pub target: Option<&'a AppInfo>,
    pub clock: SessionClock,
    pub stop: &'a StopFlag,
    pub interrupt: &'a InterruptFlag,
    /// live のバックエンド。セッションごとに1回だけインストールする。これにより、
    /// kill switch が押さえているものを離せる。
    pub input: &'a SharedInput,
    /// 要素つきの Drive モード: テーブルを読むアプリ。
    pub front: Option<FrontPid>,
}

/// plan が求める command sink。live の sink は `input` を通して送る。
pub fn sink(plan: &SessionPlan, d: SinkDeps<'_>) -> Result<SinkParts, String> {
    let opener: Arc<dyn AppOpener> = Arc::new(MacOpener::new());
    let backend = |live: bool| -> Result<Box<dyn vsa_types::InputBackend>, String> {
        if !live {
            return Ok(Box::new(RecordingBackend::new()));
        }
        if !d.input.is_installed() {
            let b = CgEventBackend::new().map_err(|e| format!("cannot post input: {e}"))?;
            drop(d.input.install(Box::new(b)));
        }
        Ok(d.input.handle())
    };
    // Drive モード: 実際のポインタで、前面のアプリのテーブルの `#N` を操作する。
    let drive = |exec: EventExecutor| -> SinkParts {
        match (&d.front, plan.drive_elements) {
            (Some(front), true) => {
                let source = Arc::new(DriveElementSource::new(Arc::clone(front)));
                let sink = DriveExecutor::new(
                    Box::new(exec),
                    Arc::clone(&source),
                    d.clock,
                    d.stop.clone(),
                    plan.acts(),
                );
                let focus = focus_hook(plan.sink, &source);
                SinkParts {
                    sink: Box::new(sink),
                    elements: Some(source as Arc<dyn ElementSource>),
                    focus,
                }
            }
            _ => SinkParts {
                sink: Box::new(exec),
                elements: None,
                focus: None,
            },
        }
    };
    let executor = |target: PostTarget, live: bool| -> Result<EventExecutor, String> {
        Ok(
            EventExecutor::new(backend(live)?, target, d.clock, d.stop.clone(), live)
                .with_opener(Arc::clone(&opener))
                .with_interrupt(d.interrupt.clone()),
        )
    };
    match plan.sink {
        SinkKind::Plan if plan.brain.mode == Mode::Guide => Ok(SinkParts {
            sink: Box::new(executor(PostTarget::Hid, false)?),
            elements: None,
            focus: None,
        }),
        SinkKind::Plan => Ok(drive(executor(PostTarget::Hid, false)?)),
        SinkKind::Hid => Ok(drive(executor(PostTarget::Hid, true)?)),
        SinkKind::App => {
            let app = d.target.ok_or("background mode needs a target app")?;
            let fallback = executor(PostTarget::Process(app.pid), plan.acts())?;
            let source = Arc::new(AxElementSource::new(app.pid));
            let exec = BackgroundExecutor::new(
                app.pid,
                Box::new(fallback),
                Arc::clone(&source),
                Arc::clone(&opener),
                d.clock,
                d.stop.clone(),
                plan.acts(),
            )
            // ピクセル指定のクリックはスクリーンショットで判定する。そこには最前面のアプリが
            // 写っているので、対象のアプリが最前面にあるときだけ実行する。
            .with_front_check(Arc::new(|| vsa_macos::frontmost_app().map(|a| a.pid)));
            Ok(SinkParts {
                sink: Box::new(exec),
                elements: Some(source as Arc<dyn ElementSource>),
                focus: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [(Mode, bool); 6] = [
        (Mode::Drive, false),
        (Mode::Drive, true),
        (Mode::Background, false),
        (Mode::Background, true),
        (Mode::Guide, false),
        (Mode::Guide, true),
    ];

    #[test]
    fn one_function_keeps_the_liveness_flags_in_step() {
        for (mode, live) in ALL {
            let plan = plan_session(mode, live, PlanOptions::default());
            if mode == Mode::Guide && live {
                assert!(plan.is_err(), "guide live");
                continue;
            }
            let Ok(plan) = plan else {
                panic!("{mode} live={live}");
            };
            let acts = live && mode != Mode::Guide;
            assert_eq!(plan.brain.mode, mode);
            assert_eq!(plan.brain.live, live);
            assert_eq!(plan.brain.acts(), acts, "{mode} live={live}");
            assert_eq!(plan.gate.can_ask, acts, "{mode} live={live}");
            assert_eq!(plan.acts(), acts, "{mode} live={live}");
            assert_eq!(plan.takeover, Takeover::for_mode(mode, live));
            assert_eq!(plan.show_targets(), mode == Mode::Guide);
            assert!(
                plan.gate.own_terminal.is_empty(),
                "learnt at the start-up yes"
            );
            assert!(
                !plan.gate.receiver_expected,
                "set when the receiver is wired"
            );
            let want_sink = match (mode, live) {
                (Mode::Drive, true) => SinkKind::Hid,
                (Mode::Background, _) => SinkKind::App,
                _ => SinkKind::Plan,
            };
            assert_eq!(plan.sink, want_sink, "{mode} live={live}");
            assert!(plan.gate.confirmations);
            assert_eq!(plan.gate.autonomy, Autonomy::Ask);
            assert!(!plan.drive_elements);
        }
    }

    #[test]
    fn plan_options_reach_the_configs() {
        let plan = plan_session(
            Mode::Drive,
            true,
            PlanOptions {
                autonomy: Autonomy::Auto,
                coords: Some(CoordinateSpace::Norm1000),
                max_turns: 30,
                max_seconds: 300.0,
                auto_pause: Duration::from_secs(2),
                effort: Some(Effort::High),
                quick_turns: true,
                loop_check: LoopCheck::Log,
                drive_elements: true,
            },
        )
        .expect("plan");
        assert_eq!(plan.brain.effort, Some(Effort::High));
        assert!(plan.brain.quick_turns);
        assert_eq!(plan.brain.loop_check, LoopCheck::Log);
        assert_eq!(plan.gate.autonomy, Autonomy::Auto);
        assert_eq!(plan.brain.autonomy, Autonomy::Auto);
        assert_eq!((plan.brain.max_turns, plan.brain.max_seconds), (30, 300.0));
        assert_eq!(plan.brain.auto_pause, Duration::from_secs(2));
        assert!(plan.drive_elements);
        assert_eq!(plan.brain.element_wait, DRIVE_ELEMENT_WAIT);
        assert_eq!(plan.brain.coordinate_space, Some(CoordinateSpace::Norm1000));
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert_eq!(dry.brain.coordinate_space, None);
    }

    fn models(provider: &str, decider: Option<&str>) -> ModelChoice {
        ModelChoice {
            provider: provider.into(),
            decider: decider.map(str::to_owned),
            stt: None,
        }
    }

    #[test]
    fn the_decider_follows_the_planner_unless_given() {
        let cfg = ModelConfig::default();
        let all = |_: &str| true;
        let none = |_: &str| false;
        assert_eq!(
            decider_choice(&models("openai:gpt-x", None), &cfg, &all),
            ("structured:openai:gpt-x".to_owned(), None)
        );
        assert_eq!(
            decider_choice(&models("ollama:qwen:8b", None), &cfg, &none),
            ("structured:ollama:qwen:8b".to_owned(), None)
        );
        assert_eq!(
            decider_choice(&models("fake:demo", None), &cfg, &none),
            ("local".to_owned(), None)
        );
        assert_eq!(
            decider_choice(&models("fake:demo", Some("fake")), &cfg, &none),
            ("fake".to_owned(), None)
        );
        let (spec, notice) = decider_choice(&models("anthropic:m", None), &cfg, &none);
        assert_eq!(spec, "local");
        let notice = notice.expect("notice");
        assert!(
            notice.contains("ANTHROPIC_API_KEY") && notice.contains("'local'"),
            "{notice}"
        );
    }

    #[test]
    fn missing_key_respects_overrides_and_presence() {
        let cfg = ModelConfig::default().with_key_env("anthropic", "MY_ANTHROPIC");
        let none = |_: &str| false;
        let only_mine = |n: &str| n == "MY_ANTHROPIC";
        assert_eq!(
            missing_key_env("anthropic:m", &cfg, &none).as_deref(),
            Some("MY_ANTHROPIC")
        );
        assert_eq!(missing_key_env("anthropic:m", &cfg, &only_mine), None);
        assert_eq!(missing_key_env("fake:demo", &cfg, &none), None);
        assert_eq!(missing_key_env("openai-compatible:m", &cfg, &none), None);
    }

    #[test]
    fn model_config_applies_overrides_and_the_key_lookup() {
        let lookup: KeyLookup =
            Arc::new(|name: &str| (name == "OTHER").then(|| "sk-from-keychain".to_owned()));
        let cfg = model_config(
            &[("anthropic".into(), "OTHER".into())],
            &[("ollama".into(), "http://gpu-box:11434/v1".into())],
            Some(&lookup),
        );
        assert_eq!(
            required_key_env("anthropic:m", &cfg).as_deref(),
            Some("OTHER")
        );
        assert!(key_is_set(Some(&lookup), "OTHER"));
        assert!(!key_is_set(Some(&lookup), "ANTHROPIC_API_KEY"));
        let blank: KeyLookup = Arc::new(|_| Some("  ".to_owned()));
        assert!(!key_is_set(Some(&blank), "OTHER"));
    }

    #[test]
    fn planner_builds_fakes_with_scripted_replies() {
        let cfg = ModelConfig::default();
        assert!(planner("fake:demo", &cfg, &[]).is_ok());
        let p = planner("fake:t", &cfg, &["done \"x\"".to_owned()]).expect("fake");
        assert_eq!(p.name(), "fake:t");
    }

    fn click() -> vsa_types::ParsedCommand {
        use vsa_types::{Command, MouseButton, ParsedCommand, Point};
        ParsedCommand::canonical(
            Command::Click {
                at: Point::new(5, 5),
                button: MouseButton::Left,
                count: 1,
            },
            0,
        )
    }

    #[tokio::test]
    async fn a_decider_that_cannot_see_the_screen_asks_about_clicks_however_spelled() {
        use vsa_types::{Command, ParsedCommand, SafetyGate, Verdict};
        let typed = ParsedCommand::canonical(
            Command::Type {
                text: "hello".into(),
            },
            0,
        );
        let cfg = ModelConfig::default();
        for spec in ["local", "LOCAL", " local", "local:x"] {
            let local = decider(spec, &cfg).expect("local decider");
            assert!(!local.sees_screen(), "{spec}");
            for live in [true, false] {
                // ドライランは、live でやることを見せる。
                let plan = plan_session(Mode::Drive, live, PlanOptions::default()).expect("plan");
                let g = gate(&plan, Arc::clone(&local), None, Vec::new(), false);
                let v = g.assess(&click(), None, "").await;
                assert_eq!(v.verdict, Verdict::Confirm, "{spec} live={live}");
                assert!(v.unjudged, "{spec}");
                assert_eq!(g.assess(&typed, None, "").await.verdict, Verdict::Allow);
            }
        }
    }

    #[tokio::test]
    async fn auto_runs_what_no_one_could_judge_and_still_refuses_the_host() {
        use vsa_types::{HeldState, SafetyGate, Situation, Verdict};
        let plan = plan_session(
            Mode::Drive,
            true,
            PlanOptions {
                autonomy: Autonomy::Auto,
                ..PlanOptions::default()
            },
        )
        .expect("plan");
        let local = decider("local", &ModelConfig::default()).expect("local");
        let g = gate(&plan, local, None, vec![300], true);
        let held = HeldState::default();
        let app = AppRef {
            pid: 400,
            name: "TextEdit".into(),
            bundle_id: Some("com.apple.TextEdit".into()),
        };
        let now = Situation {
            held: &held,
            receiver: Some(&app),
            keyboard: None,
            focus: None,
        };
        // 画面を見られない `local` だけでは、クリックは誰も判定できない。Auto は止めない。
        let v = g.assess(&click(), None, "").await;
        assert!(v.unjudged, "{}", v.reason);
        let v = g.finalize(&click(), v, &now).await;
        assert_eq!(v.verdict, Verdict::Allow, "{}", v.reason);
        let host = AppRef { pid: 300, ..app };
        let now = Situation {
            held: &held,
            receiver: Some(&host),
            keyboard: None,
            focus: None,
        };
        let v = g.assess(&click(), None, "").await;
        assert_eq!(g.finalize(&click(), v, &now).await.verdict, Verdict::Deny);
        assert!(blind_decider_warning("local").contains("ask you every time"));
        assert!(AUTO_LINE.contains("takes over"));
    }

    #[tokio::test]
    async fn the_gate_refuses_input_to_the_terminal_that_runs_vsa() {
        use vsa_types::{HeldState, SafetyGate, Situation, Verdict};
        let plan = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        let screen = Arc::new(vsa_models::FakeDecider::new()) as Arc<dyn Decider>;
        let g = gate(&plan, screen, None, vec![300], true);
        let terminal = AppRef {
            pid: 300,
            name: "ターミナル".into(),
            bundle_id: Some("com.apple.Terminal".into()),
        };
        let held = HeldState::default();
        let now = Situation {
            held: &held,
            receiver: Some(&terminal),
            keyboard: None,
            focus: None,
        };
        let v = g.assess(&click(), None, "").await;
        let v = g.finalize(&click(), v, &now).await;
        assert_eq!(v.verdict, Verdict::Deny, "{}", v.reason);
        assert!(v.reason.contains("terminal"), "{}", v.reason);
        // 入力の届き先が分からない live の実行は、拒否する。
        let unknown = Situation {
            held: &held,
            receiver: None,
            keyboard: None,
            focus: None,
        };
        let v = g.assess(&click(), None, "").await;
        let v = g.finalize(&click(), v, &unknown).await;
        assert_eq!(v.verdict, Verdict::Deny, "{}", v.reason);
        assert!(
            v.reason.starts_with("cannot tell which app"),
            "{}",
            v.reason
        );
    }

    #[tokio::test]
    async fn keys_are_refused_while_a_protected_panel_holds_the_keyboard() {
        use vsa_types::{HeldState, SafetyGate, Situation, Verdict};
        // メニューバーのパネル(pid 300)が、前面のアプリ(TextEdit)を切り替えずに
        // キーウィンドウになっている。
        let protected = vec![300, 301];
        assert_eq!(
            keyboard_owner(Some(300), &protected).map(|a| a.pid),
            Some(300)
        );
        assert!(keyboard_owner(Some(400), &protected).is_none());
        assert!(keyboard_owner(None, &protected).is_none());
        let plan = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        assert!(keyboard(&plan, protected.clone()).is_some());
        assert!(keyboard(&plan, Vec::new()).is_none());
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert!(
            keyboard(&dry, protected.clone()).is_none(),
            "nothing reaches a window"
        );
        let screen = Arc::new(vsa_models::FakeDecider::new()) as Arc<dyn Decider>;
        let g = gate(&plan, screen, None, protected.clone(), true);
        let front = AppRef {
            pid: 400,
            name: "TextEdit".into(),
            bundle_id: Some("com.apple.TextEdit".into()),
        };
        let held = HeldState::default();
        let panel = keyboard_owner(Some(300), &protected);
        let now = Situation {
            held: &held,
            receiver: Some(&front),
            keyboard: panel.as_ref(),
            focus: None,
        };
        let typed = vsa_types::ParsedCommand::canonical(
            vsa_types::Command::Type {
                text: "hello".into(),
            },
            0,
        );
        let v = g.assess(&typed, None, "").await;
        let v = g.finalize(&typed, v, &now).await;
        assert_eq!(v.verdict, Verdict::Deny, "{}", v.reason);
        assert!(v.reason.contains("process 300"), "{}", v.reason);
        // クリックはキーウィンドウではなくポインタの下に届くので、このルールでは断らない。
        let v = g.assess(&click(), None, "").await;
        let v = g.finalize(&click(), v, &now).await;
        assert_ne!(v.verdict, Verdict::Deny, "{}", v.reason);
        // パネルがキーを持っていなければ、文字は前面のアプリに入ってよい。
        let free = Situation {
            keyboard: None,
            focus: None,
            ..now
        };
        let v = g.assess(&typed, None, "").await;
        let v = g.finalize(&typed, v, &free).await;
        assert_ne!(v.verdict, Verdict::Deny, "{}", v.reason);
    }

    #[test]
    fn screen_capture_kit_decides_screen_recording() {
        use vsa_macos::{MissingPermission, PermissionKind};
        let missing = |kind, name| MissingPermission {
            kind,
            name,
            settings_pane: "pane",
            needs_restart: false,
        };
        let both = vec![
            missing(PermissionKind::ScreenRecording, "Screen Recording"),
            missing(PermissionKind::Accessibility, "Accessibility"),
        ];
        let kinds = |m: Vec<MissingPermission>| m.into_iter().map(|m| m.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(screen_recording_by_capture(both.clone(), Some(true))),
            [PermissionKind::Accessibility]
        );
        assert_eq!(
            kinds(screen_recording_by_capture(both.clone(), Some(false))).len(),
            2
        );
        assert_eq!(kinds(screen_recording_by_capture(both, None)).len(), 2);
    }

    #[test]
    fn fake_deciders_are_refused_for_live_runs_only() {
        for spec in ["fake", "fake:x", "structured:fake:x", " FAKE "] {
            assert!(check_live_decider(true, spec).is_err(), "{spec}");
            assert!(check_live_decider(false, spec).is_ok(), "{spec}");
        }
        assert!(check_live_decider(true, "local").is_ok());
        assert!(check_live_decider(true, "structured:anthropic:m").is_ok());
    }

    #[test]
    fn the_receiver_is_the_target_in_background_and_nothing_in_dry_drive_runs() {
        let target = AppInfo {
            pid: 42,
            name: "Notes".into(),
            bundle_id: Some("com.apple.Notes".into()),
        };
        let bg = plan_session(Mode::Background, false, PlanOptions::default()).expect("plan");
        let r = receiver(&bg, Some(&target)).expect("background receiver");
        assert_eq!(r().map(|a| a.pid), Some(42));
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert!(receiver(&dry, None).is_none());
        let guide = plan_session(Mode::Guide, false, PlanOptions::default()).expect("plan");
        assert!(receiver(&guide, None).is_none());
        let live = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        assert!(receiver(&live, None).is_some());
    }

    #[test]
    fn the_focus_hook_exists_only_for_live_drive_runs() {
        let source = Arc::new(DriveElementSource::new(Arc::new(|| Some(1))));
        assert!(focus_hook(SinkKind::Hid, &source).is_some());
        assert!(focus_hook(SinkKind::Plan, &source).is_none());
        assert!(focus_hook(SinkKind::App, &source).is_none());
        let live = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        assert_eq!(live.sink, SinkKind::Hid);
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert_ne!(dry.sink, SinkKind::Hid);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_focus_hook_reads_nothing_off_macos() {
        let source = Arc::new(DriveElementSource::new(Arc::new(|| Some(1))));
        let hook = focus_hook(SinkKind::Hid, &source).expect("hook");
        assert!(hook().is_none());
    }

    #[test]
    fn capture_without_frames_off_macos_is_a_clear_error() {
        if cfg!(target_os = "macos") {
            return;
        }
        let Err(err) = grabber(&[], CaptureKind::Sck, &[]) else {
            panic!("no capture off macOS");
        };
        assert!(
            err.contains("needs macOS") && err.contains("--frames"),
            "{err}"
        );
    }

    #[test]
    fn invalidator_slot_reaches_the_grabber_handle() {
        let slot = InvalidatorSlot::default();
        let cb = slot.callback();
        cb(); // まだ何も設定されていない: 何も起きない
        slot.set(Some(FilterInvalidator::default()));
        cb();
    }

    #[tokio::test]
    async fn dry_sinks_post_nothing_and_background_needs_a_target() {
        let stop = StopFlag::new();
        let interrupt = InterruptFlag::new();
        let input = SharedInput::new();
        let deps = || SinkDeps {
            target: None,
            clock: SessionClock::new(),
            stop: &stop,
            interrupt: &interrupt,
            input: &input,
            front: None,
        };
        for mode in [Mode::Drive, Mode::Guide] {
            let plan = plan_session(mode, false, PlanOptions::default()).expect("plan");
            let Ok(parts) = sink(&plan, deps()) else {
                panic!("dry sink");
            };
            assert!(parts.elements.is_none());
            assert!(parts.focus.is_none());
        }
        let plan = plan_session(Mode::Background, false, PlanOptions::default()).expect("plan");
        assert!(sink(&plan, deps()).is_err());
        // kill switch が release するものは、何もインストールされていなかった。
        assert_eq!(input.release_all(Duration::ZERO), 0);
    }
}
