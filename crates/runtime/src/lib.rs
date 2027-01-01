//! vsa-runtime: フロントエンドが共有する、エージェントのセッション1つ分(`vsa` の
//! コマンドラインとメニューバーアプリ)。
//!
//! [`Runtime::start`] は、セッションと同じ寿命のものを作る。モデル、画面キャプチャ、
//! 停止キーの背後にある入力 tap、入力の arbiter、そして live のセッションなら入力
//! バックエンド。[`Runtime::run`] は、新しい停止フラグ、新しいログファイル、sink、
//! ゲート、brain を用意して、タスク1つ(即時コマンドまたは planner のタスク)を実行
//! する。次のタスクのために、もう一度呼べる。[`Runtime::stop`] は、実行中のタスクを
//! どのスレッドからでも止める。[`Runtime::shutdown`] は、押さえている入力を離し、
//! キャプチャと tap を止める。
//!
//! フロントエンドが上に加えるもの: 表示のしかた([`vsa_types::Presenter`])、
//! 確認のしかた([`vsa_types::Confirmer`]。[`Autonomy::Auto`] では取り消せない操作だけに使う)、
//! そして独自の開始時のルール(CLI で "yes" を入力させる処理とカウントダウン)。

pub mod input;
pub mod killswitch;
pub mod wiring;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use vsa_brain::{Brain, BrainDeps, Inbox, JsonlLog, LastScroll, LoopCheck};
use vsa_capture::{CaptureStats, Capturer, FrameRing};
use vsa_macos::{AppInfo, DisplaySwitch, InputTap, MissingPermission, PermissionNeeds};
use vsa_macos_ax::DriveElementSource;
use vsa_safety::InputArbiter;
use vsa_types::{
    Activity, AudioStream, Confirmer, Decider, Effort, ElementSource, EventLog, FrameFeed,
    InputBackend, InterruptFlag, Presenter, Provider, SessionClock, StopFlag, Stt,
};
use vsa_voice::{MuteGate, VoiceConfig, VoicePipeline};

pub use input::SharedInput;
pub use vsa_brain::{Earlier, EarlierEnd, RunResult, RunStatus, VoiceNotice, timing_table};
pub use vsa_types::{Autonomy, CoordinateSpace, Mode, StopKey};
pub use wiring::{CaptureKind, InvalidatorSlot, KeyLookup, ModelChoice};

/// runtime から人に向けた1行(何を選んだか、何がオンでオフか)。
pub type Notice = Arc<dyn Fn(&str) + Send + Sync>;

/// セッションを開始できなかった理由。テキストは人が読むためのもの。
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// モデルが API キーを必要としているが、設定されていない。
    #[error("the API key {env} is not set: add it, or choose another model")]
    MissingKey { env: String },
    /// macOS の権限が足りない: 何が足りないか、どこでオンにするか。
    #[error("{what} is not allowed yet. {fix}")]
    Permission { what: String, fix: String },
    /// このシステムではできない(macOS 以外での画面キャプチャなど)。
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

/// タスクごとの planner のターン数のデフォルト。
pub const DEFAULT_MAX_TURNS: u32 = 30;
/// タスクごとの秒数のデフォルト。
pub const DEFAULT_MAX_SECONDS: f64 = 300.0;
/// `Autonomy::Auto` で、固定ルールなら確認するコマンドの前に置く、デフォルトの
/// 一時停止。
pub const DEFAULT_AUTO_PAUSE: Duration = Duration::from_secs(3);

/// セッションを作るためのすべての設定。
#[derive(Clone)]
pub struct RuntimeOptions {
    /// planner の spec(`vendor:model`)。
    pub provider: String,
    /// decider の spec。`None` なら provider に合わせたデフォルト。
    pub decider: Option<String>,
    /// speech-to-text の spec。[`Runtime::run_voice`] だけが使う。
    pub stt: Option<String>,
    pub mode: Mode,
    /// 入力を OS に届ける。指定しないとタスクはドライランになる。
    pub live: bool,
    pub autonomy: Autonomy,
    pub stop_key: StopKey,
    /// background モード: 操作するアプリ(名前または bundle id)。
    pub target_app: Option<String>,
    pub max_turns: u32,
    pub max_seconds: f64,
    /// `Autonomy::Auto`: 固定ルールなら確認するコマンド(cmd+delete 系、Return を
    /// 押すテキスト)の前に置く一時停止。ゼロなら置かない。
    pub auto_pause: Duration,
    /// プランナーが返信の前に考える量。`None` ならモデルの既定。
    pub effort: Option<Effort>,
    /// 文字入力がうまくいった直後のターンだけ、考えさせない。
    pub quick_turns: bool,
    /// 同じ画面に戻るループの扱い。
    pub loop_check: LoopCheck,
    /// 環境変数名 -> 値。`None` ならプロセスの環境。
    pub key_lookup: Option<KeyLookup>,
    /// ベンダーのキーを別の変数から読む: `(vendor, ENV)`。
    pub key_envs: Vec<(String, String)>,
    /// ベンダーのリクエストを別の場所に送る: `(vendor, URL)`。
    pub base_urls: Vec<(String, String)>,
    /// 実行ログを置くフォルダ。`None` なら [`default_log_dir`]。
    pub log_dir: Option<PathBuf>,
    /// 確認する相手。動作するセッションで、`Autonomy::Ask` ではリスクのあるコマンド、
    /// `Autonomy::Auto` では取り消せない操作に使う。`None` なら、そのコマンドは拒否される。
    pub confirmer: Option<Arc<dyn Confirmer>>,
    /// エージェント自身の UI をホストするプロセス(アプリ)。そこへの入力は拒否し、
    /// そのコントロールは読まない。
    pub host_app_pid: Option<i32>,
    /// スクリーンショットに写さないウィンドウの持ち主(`vsa serve --protect-pid` のメニューバーの
    /// アプリ)。`host_app_pid` も写さない。自分自身のウィンドウは、これによらず写さない。
    pub capture_hidden_pids: Vec<i32>,
    /// planner が座標をどう書くか。`None` ならモデルの慣習に従う。
    pub coords: Option<CoordinateSpace>,
    /// 画面をキャプチャする代わりに、これらの画像を再生する(ドライランのみ)。
    pub frames: Vec<PathBuf>,
    pub capture: CaptureKind,
    /// `fake:` planner への返信(テスト用)。
    pub fake_replies: Vec<String>,
    /// live のセッションで、台本どおりに動く(`fake:`)planner を使えるようにする。
    pub allow_fake_live: bool,
    /// セッションがマイクで音声を聞く(開始時に許可を求める)。
    pub microphone: bool,
    /// 開始時と実行中に、人に向けて出す行。
    pub notice: Option<Notice>,
    /// overlay が、キャプチャのフィルター invalidator を見つける場所。
    pub invalidator: Option<InvalidatorSlot>,
    /// テスト用: planner と decider を、spec から作らずこれにする。`provider` は `fake:` の
    /// spec でなければならない(live のセッションは、ほかの代役と同じく断る)。
    pub models: Option<TestModels>,
}

/// テストが渡す planner と decider([`RuntimeOptions::models`])。
#[derive(Clone)]
pub struct TestModels {
    pub planner: Arc<dyn Provider>,
    pub decider: Arc<dyn Decider>,
}

/// 1つのタスクを動かすときの、セッションの外から来る文脈([`Runtime::run_with`])。
#[derive(Clone, Default)]
pub struct RunContext {
    /// 同じ利用者が直前に頼んだ指示と、その終わり方。プランナーのコンテキストに入る。
    pub earlier: Vec<Earlier>,
    /// 利用者がいつも守ってほしい決まりごと。プランナーのシステムプロンプトに入る。
    pub rules: Vec<String>,
    /// 区切りフラグ。立つと、まだ始めていないコマンドを始めず、実行中のコマンドと
    /// `done` の確認を終えてから止まる。タスクごとに呼び出し側が作る(次のタスクに
    /// 届かないよう、ランタイムには置かない)。
    pub wrap_up: InterruptFlag,
    /// このタスクの停止フラグ。呼び出し側が作って渡すと、停止キー([`StopHandle`] と
    /// 入力の監視)はこのフラグを立てるので、呼び出し側は、どのタスクが止められたかを
    /// 取り違えずに知れる。`None` ならランタイムが用意する。
    pub stop: Option<StopFlag>,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            provider: vsa_models::DEFAULT_PROVIDER.to_owned(),
            decider: None,
            stt: None,
            mode: Mode::Drive,
            live: false,
            autonomy: Autonomy::Auto,
            stop_key: StopKey::EscTwice,
            target_app: None,
            max_turns: DEFAULT_MAX_TURNS,
            max_seconds: DEFAULT_MAX_SECONDS,
            auto_pause: DEFAULT_AUTO_PAUSE,
            effort: vsa_brain::BrainConfig::default().effort,
            quick_turns: false,
            loop_check: vsa_brain::BrainConfig::default().loop_check,
            key_lookup: None,
            key_envs: Vec::new(),
            base_urls: Vec::new(),
            log_dir: None,
            confirmer: None,
            host_app_pid: None,
            capture_hidden_pids: Vec::new(),
            coords: None,
            frames: Vec::new(),
            capture: CaptureKind::Sck,
            fake_replies: Vec::new(),
            allow_fake_live: false,
            microphone: false,
            notice: None,
            invalidator: None,
            models: None,
        }
    }
}

/// 実行中のどのタスクも止める(自由に clone してよい。どのスレッドからでも使える)。
#[derive(Clone, Default)]
pub struct StopHandle(Arc<Mutex<StopFlag>>);

impl StopHandle {
    fn lock(&self) -> MutexGuard<'_, StopFlag> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 実行中のタスクを止める(タスクの合間は何もしない。次のタスクは新しいフラグで
    /// 始まる)。最初の理由が優先される。
    pub fn stop(&self, reason: &str) {
        self.lock().trigger(reason);
    }

    /// 実行中のタスクのフラグ。アイドル中は、次のタスクのもの。
    pub fn flag(&self) -> StopFlag {
        self.lock().clone()
    }

    /// 今から始めるタスクのフラグを、呼び出し側が作ったものにする。
    fn install(&self, flag: StopFlag) -> StopFlag {
        *self.lock() = flag.clone();
        flag
    }

    /// 今から始めるタスクのフラグ。何も止めていなければ現在のもの、止めていれば新しい
    /// もの。
    fn begin_task(&self) -> StopFlag {
        let mut slot = self.lock();
        if slot.is_stopped() {
            *slot = StopFlag::new();
        }
        slot.clone()
    }
}

/// セッションのモデル。
struct Models {
    provider: Arc<dyn Provider>,
    decider: Arc<dyn Decider>,
    stt: Option<Arc<dyn Stt>>,
}

/// 開始済みのセッション。crate のドキュメントを参照。
pub struct Runtime {
    opts: RuntimeOptions,
    plan: wiring::SessionPlan,
    clock: SessionClock,
    models: Models,
    ring: Arc<FrameRing>,
    capturer: Capturer,
    /// 撮るディスプレイを変えるハンドルと、今のディスプレイ([`Runtime::follow_window`])。
    switch: Option<DisplaySwitch>,
    display_id: Mutex<u32>,
    tap: Option<Arc<InputTap>>,
    arbiter: Arc<InputArbiter>,
    interrupt: InterruptFlag,
    input: SharedInput,
    presenter: Arc<dyn Presenter>,
    stop: StopHandle,
    running: AtomicBool,
    run_lock: tokio::sync::Mutex<()>,
    tasks_run: AtomicU32,
    protected: Arc<Mutex<Vec<i32>>>,
    /// 最前面のアプリの表の元(要素つきの Drive)と、その使われ方([`Runtime::keep_tree`])。
    elements: Option<Arc<DriveElementSource>>,
    tree_use: Arc<Mutex<TreeUse>>,
    target: Mutex<Option<AppInfo>>,
    confirmer: Mutex<Option<Arc<dyn Confirmer>>>,
    last_log: Mutex<Option<PathBuf>>,
    /// 実行中のタスクの inbox(追加の指示)。タスクの合間は `None`。
    inbox: Mutex<Option<Inbox>>,
    /// 最後に画面を変える入力を送ったセッション時刻。次のタスクの brain に渡し、最初の
    /// ターンがその入力の結果を写す画面で計画するようにする。
    last_input: Mutex<Option<f64>>,
    /// 最後に実行したスクロール。次のタスクの "again" と「もっと」が繰り返す。
    last_scroll: Mutex<Option<LastScroll>>,
    log_dir: PathBuf,
    background: Vec<JoinHandle<()>>,
    notice: Notice,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// shutdown での release が、バックエンドを待つ最大の時間。
const RELEASE_WAIT: Duration = Duration::from_millis(500);

/// スクリーンショットに写さないプロセス: エージェントの UI をホストするアプリと、
/// `capture_hidden_pids`(重複を除く)。
pub fn hidden_pids(options: &RuntimeOptions) -> Vec<i32> {
    let mut out: Vec<i32> = options.host_app_pid.into_iter().collect();
    for p in &options.capture_hidden_pids {
        if !out.contains(p) {
            out.push(*p);
        }
    }
    out
}

/// live のセッションに必要な権限を、まとめて返す。
pub fn permission_needs(microphone: bool) -> PermissionNeeds {
    PermissionNeeds {
        screen_recording: true,
        accessibility: true,
        input_monitoring: true,
        microphone,
    }
}

/// 足りない権限を [`RuntimeError::Permission`] にする。
pub fn permission_error(missing: &[MissingPermission]) -> RuntimeError {
    let what = missing
        .iter()
        .map(|m| m.name)
        .collect::<Vec<_>>()
        .join(", ");
    let mut fix = missing
        .iter()
        .map(|m| format!("{}: {}", m.name, m.settings_pane))
        .collect::<Vec<_>>()
        .join("; ");
    if missing.iter().any(|m| m.needs_restart) {
        fix.push_str(". Then quit and reopen the app that runs the agent.");
    } else {
        fix.push('.');
    }
    RuntimeError::Permission {
        what,
        fix: format!("Turn it on in System Settings > Privacy & Security > {fix}"),
    }
}

/// デフォルトの実行ログのフォルダ: macOS では `~/Library/Logs/vsa`、それ以外では
/// `$XDG_STATE_HOME/vsa`(絶対パスの場合)または `~/.local/state/vsa`。ホーム
/// フォルダがないときだけ `./runs`。カレントフォルダは使わない。git リポジトリや
/// 同期されるフォルダであることが多く、ログには typed テキストが入るためである。
pub fn default_log_dir(macos: bool, home: Option<&Path>, xdg_state: Option<&Path>) -> PathBuf {
    let home = home.filter(|h| h.is_absolute());
    if macos {
        return home.map_or_else(
            || PathBuf::from("runs"),
            |h| h.join("Library").join("Logs").join("vsa"),
        );
    }
    if let Some(state) = xdg_state.filter(|p| p.is_absolute()) {
        return state.join("vsa");
    }
    home.map_or_else(
        || PathBuf::from("runs"),
        |h| h.join(".local").join("state").join("vsa"),
    )
}

/// `given` があればそれ、なければこのプロセスの [`default_log_dir`]。
pub fn log_dir(given: Option<&Path>) -> PathBuf {
    if let Some(dir) = given {
        return dir.to_path_buf();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    default_log_dir(cfg!(target_os = "macos"), home.as_deref(), xdg.as_deref())
}

impl Runtime {
    /// セッションを作る。tokio ランタイムの中のスレッドから呼ぶこと(kill switch の
    /// ヘルスウォッチを spawn する)。macOS ではメインスレッドから呼ばない(そのスレッド
    /// は、メインキューの処理を続けなければならない)。
    pub fn start(
        options: RuntimeOptions,
        presenter: Arc<dyn Presenter>,
    ) -> Result<Runtime, RuntimeError> {
        let notice: Notice = options
            .notice
            .clone()
            .unwrap_or_else(|| Arc::new(|_: &str| {}));
        let say = |s: &str| notice(s);
        let mode = options.mode;
        let plan = wiring::plan_session(
            mode,
            options.live,
            wiring::PlanOptions {
                autonomy: options.autonomy,
                coords: options.coords,
                max_turns: options.max_turns,
                max_seconds: options.max_seconds,
                auto_pause: options.auto_pause,
                effort: options.effort,
                quick_turns: options.quick_turns,
                loop_check: options.loop_check,
                drive_elements: options.frames.is_empty(),
            },
        )
        .map_err(RuntimeError::Other)?;
        if plan.acts() && !options.frames.is_empty() {
            return Err(RuntimeError::Other(
                "replayed frames must never drive real input: a session with frames is a dry \
                 run"
                .to_owned(),
            ));
        }
        if plan.acts() && !options.allow_fake_live && vsa_models::is_fake_spec(&options.provider) {
            return Err(RuntimeError::Other(format!(
                "the planner {} is a test double: a live session would post its scripted \
                 commands",
                vsa_types::text::escape_hidden(options.provider.trim())
            )));
        }
        let models = build_models(&options, &plan, &say)?;
        let hidden = hidden_pids(&options);
        if plan.acts() && cfg!(target_os = "macos") {
            // Screen Recording を決めるのは、preflight ではなく ScreenCaptureKit である。
            let sck = (options.capture == CaptureKind::Sck)
                .then(|| wiring::grabber(&options.frames, options.capture, &hidden).is_ok());
            let missing = wiring::screen_recording_by_capture(
                vsa_macos::request_missing(&permission_needs(options.microphone)),
                sck,
            );
            if !missing.is_empty() {
                return Err(permission_error(&missing));
            }
        }

        let clock = SessionClock::new();
        let stop = StopHandle::default();
        let interrupt = InterruptFlag::new();
        let arbiter = Arc::new(
            InputArbiter::new(stop.flag(), interrupt.clone(), plan.takeover)
                .with_stop_key(options.stop_key),
        );
        let tap = start_kill_switch(&plan, &arbiter, &stop, options.stop_key, &say)?;

        let input = SharedInput::new().with_fallback(Arc::new(|| {
            vsa_macos::CgEventBackend::new()
                .ok()
                .map(|b| Box::new(b) as Box<dyn InputBackend>)
        }));
        if plan.acts() {
            let backend = vsa_macos::CgEventBackend::new()
                .map_err(|e| RuntimeError::Other(format!("cannot post input: {e}")))?;
            drop(input.install(Box::new(backend)));
        }

        let grab = wiring::grabber(&options.frames, options.capture, &hidden).map_err(|e| {
            if cfg!(target_os = "macos") {
                RuntimeError::Other(e)
            } else {
                RuntimeError::Unsupported(e)
            }
        })?;
        if let Some(slot) = &options.invalidator {
            slot.set(grab.invalidator);
        }
        let switch = grab.switch;
        let display = grab.grabber.display();
        let grabber_name = grab.grabber.name().to_owned();
        let focus = wiring::focus_area(&plan, hidden.clone());
        let (ring, capturer) = wiring::start_capture(grab.grabber, clock, focus);
        say(&format!(
            "capture: {grabber_name}, {:.0}x{:.0} pt @{}x",
            display.width_pt, display.height_pt, display.scale
        ));

        let protected: Vec<i32> = options.host_app_pid.into_iter().collect();
        let target = match (mode, options.target_app.as_deref()) {
            (Mode::Background, Some(name)) => {
                Some(wiring::target_app(Some(name), &protected).map_err(RuntimeError::Other)?)
            }
            (Mode::Background, None) if !plan.acts() => {
                Some(wiring::target_app(None, &protected).map_err(RuntimeError::Other)?)
            }
            _ => None,
        };
        if let Some(t) = &target {
            say(&format!(
                "target app: {} (pid {})",
                vsa_types::text::escape_hidden(&t.name),
                t.pid
            ));
        }
        if mode == Mode::Background && !vsa_macos_ax::is_trusted(!plan.acts()) {
            say(
                "Accessibility is off: the agent cannot read or press the app's controls. Turn \
                 it on in System Settings > Privacy & Security > Accessibility.",
            );
        }

        let mut background = Vec::new();
        if let (true, Some(tap)) = (plan.acts(), &tap) {
            background.push(killswitch::watch_health(
                Arc::clone(tap),
                stop.clone(),
                Arc::clone(&notice),
            ));
        }
        let protected = Arc::new(Mutex::new(protected));
        let elements = plan.drive_elements.then(|| {
            let skip = Arc::clone(&protected);
            Arc::new(DriveElementSource::new(Arc::new(move || {
                vsa_macos::frontmost_app()
                    .map(|a| a.pid)
                    .filter(|p| !lock(&skip).contains(p))
            })))
        });
        let log_dir = log_dir(options.log_dir.as_deref());
        let confirmer = options.confirmer.clone();
        Ok(Runtime {
            plan,
            clock,
            models,
            ring,
            capturer,
            switch,
            display_id: Mutex::new(display.display_id),
            tap,
            arbiter,
            interrupt,
            input,
            presenter,
            stop,
            running: AtomicBool::new(false),
            run_lock: tokio::sync::Mutex::new(()),
            tasks_run: AtomicU32::new(0),
            protected,
            elements,
            tree_use: Arc::default(),
            target: Mutex::new(target),
            confirmer: Mutex::new(confirmer),
            last_log: Mutex::new(None),
            inbox: Mutex::new(None),
            last_input: Mutex::new(None),
            last_scroll: Mutex::new(None),
            log_dir,
            background,
            notice,
            opts: options,
        })
    }

    /// タスクを1つ実行する。モデルを使わない即時コマンド("scroll down")か、planner の
    /// タスク。タスクごとに新しい停止フラグ(アイドル中の stop は持ち越さない)、専用の
    /// ログファイル、新しい brain を使う。同時に動くタスクは1つで、2回目の呼び出しは
    /// 最初のものが終わるまで待つ。
    pub async fn run(&self, text: &str) -> RunResult {
        self.run_with(text, RunContext::default()).await
    }

    /// [`Runtime::run`] に、前の指示と区切りフラグを渡す。
    pub async fn run_with(&self, text: &str, ctx: RunContext) -> RunResult {
        let _one = self.run_lock.lock().await;
        let stop = match ctx.stop {
            Some(flag) => self.stop.install(flag),
            None => self.stop.begin_task(),
        };
        self.arbiter.set_stop(stop.clone());
        self.running.store(true, Ordering::SeqCst);
        lock(&self.tree_use).begin();
        let result = match self.brain(&stop, ctx.wrap_up) {
            Ok((mut brain, target)) => {
                brain.set_earlier(ctx.earlier);
                brain.set_rules(ctx.rules);
                *lock(&self.inbox) = Some(brain.inbox());
                self.follow_window(target);
                self.capturer.set_active(true);
                let r = brain.run_request(text).await;
                *lock(&self.last_input) = brain.last_input_t();
                *lock(&self.last_scroll) = brain.last_scroll();
                self.capturer.set_active(false);
                *lock(&self.inbox) = None;
                r
            }
            Err(e) => RunResult::failed(e),
        };
        self.running.store(false, Ordering::SeqCst);
        lock(&self.tree_use).busy = false;
        self.keep_tree();
        result
    }

    /// Electron などのアプリに頼んだフルツリーを、[`TREE_KEEP`] の間は残す。指示のたびに頼み直すと、
    /// アプリがツリーを作る間、最初のターンの表が遅く、欠ける。そのあと使わなければ元に戻す。
    fn keep_tree(&self) {
        let Some(source) = self.elements.clone() else {
            return;
        };
        let tree_use = Arc::clone(&self.tree_use);
        let Some(mine) = lock(&tree_use).touch() else {
            return;
        };
        tokio::spawn(async move {
            tokio::time::sleep(TREE_KEEP).await;
            let _ = tokio::task::spawn_blocking(move || {
                // ロックを持ったまま戻す。その間に始まる指示は、戻し終わるのを待って頼み直す。
                let tree_use = lock(&tree_use);
                if tree_use.is_last(mine) {
                    source.release();
                }
            })
            .await;
        });
    }

    /// 指示の始めに、操作するウィンドウがある画面を撮るようにする。`target` は、その指示が
    /// 操作するアプリ(Background)で、なければ最前面のアプリで決める。画面が同じなら何も
    /// 変えないので、足されるのはウィンドウの一覧を1回読む時間だけである。変わったときは、
    /// 前の画面のフレームを捨てる(brain は、新しい画面の最初のフレームを待つ)。
    fn follow_window(&self, target: Option<i32>) {
        let Some(switch) = &self.switch else {
            return;
        };
        // 守るアプリ(CLI を動かすターミナルなど)は操作しないので、その画面は選ばない。
        let mut skip = hidden_pids(&self.opts);
        skip.extend(lock(&self.protected).iter().copied());
        let pid = target.or_else(|| vsa_macos::frontmost_app_excluding(&skip).map(|a| a.pid));
        let mut current = lock(&self.display_id);
        let Some(display) = wiring::display_to_capture(pid, &skip, *current) else {
            return;
        };
        if display.display_id == *current {
            return;
        }
        *current = display.display_id;
        self.notice(&format!(
            "capture: moved to another display, {:.0}x{:.0} pt @{}x",
            display.width_pt, display.height_pt, display.scale
        ));
        self.ring.expect_display(display.display_id);
        switch.set(display);
        self.capturer.wake();
    }

    /// `text` を、ユーザーからの追加の指示として、実行中のタスクに渡す(planner には
    /// 次のターンで届く)。タスクが動いていないか、inbox が満杯なら false。
    pub fn steer(&self, text: &str) -> bool {
        lock(&self.inbox)
            .as_ref()
            .is_some_and(|inbox| inbox.push(text))
    }

    /// `audio` を聞き、エージェント宛てのものを実行する。音声が終わるか、セッションが
    /// 止められるまで続く。`on` は、聞こえた内容と、各タスクの開始と終了を受け取る。
    /// [`RuntimeOptions::stt`] が必要。
    pub async fn run_voice(
        &self,
        audio: AudioStream,
        mute: MuteGate,
        mut on: impl FnMut(VoiceNotice<'_>),
    ) -> Result<Option<RunStatus>, RuntimeError> {
        let stt = self.models.stt.clone().ok_or_else(|| {
            RuntimeError::Other("voice input needs a speech-to-text model".to_owned())
        })?;
        let _one = self.run_lock.lock().await;
        let stop = self.stop.begin_task();
        self.arbiter.set_stop(stop.clone());
        let (mut brain, target) = self
            .brain(&stop, InterruptFlag::new())
            .map_err(RuntimeError::Other)?;
        self.running.store(true, Ordering::SeqCst);
        lock(&self.tree_use).begin();
        let (tx, rx) = mpsc::channel(32);
        let pipeline = VoicePipeline::new(
            Arc::clone(&stt),
            Some(Arc::clone(&self.models.decider)),
            VoiceConfig::default(),
        )
        .with_mute(mute);
        let task = tokio::spawn(pipeline.run(audio, tx));
        let capturer = &self.capturer;
        let last = vsa_brain::run_voice(&mut brain, rx, |n| {
            match &n {
                VoiceNotice::Started { .. } => {
                    self.follow_window(target);
                    capturer.set_active(true);
                }
                VoiceNotice::Finished(_) => capturer.set_active(false),
                VoiceNotice::Heard(_) => {}
            }
            on(n);
        })
        .await;
        *lock(&self.last_input) = brain.last_input_t();
        *lock(&self.last_scroll) = brain.last_scroll();
        task.abort();
        self.running.store(false, Ordering::SeqCst);
        lock(&self.tree_use).busy = false;
        self.keep_tree();
        Ok(last)
    }

    /// 実行中のタスクがあれば止める。どのスレッドからでも安全。
    pub fn stop(&self) {
        if self.is_running() {
            self.stop.stop("stopped");
        }
    }

    /// 実行中のタスクを止めるハンドル(シグナルハンドラや別のスレッド用)。
    pub fn stop_handle(&self) -> StopHandle {
        self.stop.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 押さえている入力を離し、キャプチャと tap を止める(runtime を drop しても同じ)。
    pub fn shutdown(self) {
        self.stop.stop("shut down");
        drop(self);
    }

    /// 入力を決して届けず、コントロールも決して読まない pid: ホストアプリ(常に)と、
    /// ここで渡すもの(CLI の場合は、その端末と、起動時の "yes" を入力したアプリ)。
    /// 以前に設定した追加分は置き換える。
    pub fn set_protected_pids(&self, pids: Vec<i32>) {
        let mut all: Vec<i32> = self.opts.host_app_pid.into_iter().collect();
        for p in pids {
            if !all.contains(&p) {
                all.push(p);
            }
        }
        *lock(&self.protected) = all;
    }

    /// background モード: 次のタスクから操作するアプリ。
    pub fn set_target(&self, app: Option<AppInfo>) {
        *lock(&self.target) = app;
    }

    /// 次のタスクから使う confirmer。
    pub fn set_confirmer(&self, confirmer: Option<Arc<dyn Confirmer>>) {
        *lock(&self.confirmer) = confirmer;
    }

    /// ユーザーの入力を見る arbiter(confirmer は確認している間、そのプロンプトガード
    /// を保持する)。
    pub fn arbiter(&self) -> Arc<InputArbiter> {
        Arc::clone(&self.arbiter)
    }

    /// kill switch が、押さえている入力を離すときに使うハンドル。
    pub fn input(&self) -> SharedInput {
        self.input.clone()
    }

    /// planner が見られるフレーム。
    pub fn frames(&self) -> Arc<FrameRing> {
        Arc::clone(&self.ring)
    }

    pub fn capture_stats(&self) -> CaptureStats {
        self.capturer.stats()
    }

    pub fn capture_failure(&self) -> Option<String> {
        self.capturer.last_failure()
    }

    /// 最新のタスクのログファイル。
    pub fn last_log(&self) -> Option<PathBuf> {
        lock(&self.last_log).clone()
    }

    /// セッションの mode、liveness、autonomy。
    pub fn mode(&self) -> Mode {
        self.plan.brain.mode
    }

    /// コマンドが OS に届く(live で、Guide モードではない)。
    pub fn acts(&self) -> bool {
        self.plan.acts()
    }

    pub fn autonomy(&self) -> Autonomy {
        self.plan.brain.autonomy
    }

    /// `text` が即時コマンド(モデルなしで実行する)のとき true。
    pub fn is_instant(&self, text: &str) -> bool {
        let last = *lock(&self.last_scroll);
        vsa_grammar::instant::match_intent(text, last, self.clock.now()).is_some()
    }

    /// つけっぱなしのマイクが拾った `text` を、判定役に尋ねる。`busy` なら、実行中の指示の訂正かも
    /// 尋ねる。[`OVERHEARD_WAIT`] で答えないか、失敗したら `None`。
    pub async fn overheard(&self, text: &str, context: &str, busy: bool) -> Option<Overheard> {
        use vsa_types::decide::{
            ADDRESSED_TO_AGENT, CORRECTS_CURRENT, corrects_current, overheard,
        };
        let mut questions = vec![overheard(context)];
        if busy {
            questions.push(corrects_current());
        }
        let answers = tokio::time::timeout(
            OVERHEARD_WAIT,
            self.models.decider.decide(&questions, text, &[]),
        )
        .await
        .ok()?
        .ok()?;
        let p = |name: &str| {
            answers
                .iter()
                .find(|a| a.name == name)?
                .probability()
                .filter(|p| p.is_finite())
        };
        Some(Overheard {
            addressed: p(ADDRESSED_TO_AGENT)?,
            corrects: if busy { p(CORRECTS_CURRENT)? } else { 0.0 },
        })
    }

    /// 聞こえてきた `text` を、判定役に尋ねずに実行してよいか。害の小さい即時コマンド
    /// (スクロールと、頼む形で言ったアプリの起動)だけを受ける。「コピー」「閉じて」のような
    /// ものは、会話の切れ端でも形が合うので、判定役に尋ねる。検索は、聞こえた言葉が外のサイトに
    /// 送られるので、これも尋ねる。
    pub fn is_harmless_request(&self, text: &str) -> bool {
        use vsa_grammar::instant::{Intent, is_search_url, match_intent};
        let last = *lock(&self.last_scroll);
        match match_intent(text, last, self.clock.now()) {
            Some(Intent::Scroll { .. }) => true,
            Some(Intent::Open { name }) if !is_search_url(&name) => {
                let said = text.trim_end_matches(|c: char| !c.is_alphanumeric());
                said.ends_with('て') || said.ends_with("ください") || said.is_ascii()
            }
            _ => false,
        }
    }

    /// 停止キーで止めた回数。指示の合間も数える。
    pub fn stop_presses(&self) -> u64 {
        self.arbiter.stop_presses()
    }

    /// 次の指示のために、モデルへの接続を先に開き、最前面のアプリに要素のツリーを頼む。
    /// 画面は撮らず、モデルに何も送らない。返すフューチャーは、ランタイムを借りない。
    pub fn warm_up(&self) -> impl Future<Output = ()> + Send + use<> {
        let provider = Arc::clone(&self.models.provider);
        let source = self.elements.clone().filter(|_| !self.is_running());
        if source.is_some() {
            self.keep_tree();
        }
        async move {
            // 最前面のアプリに、フルツリーを先に頼む。読むのは焦点の欄の役割と名前だけで、
            // どこにも送らない。
            let tree = async {
                if let Some(source) = source {
                    let _ = tokio::task::spawn_blocking(move || source.focused_field()).await;
                }
            };
            tokio::join!(provider.warm_up(), tree);
        }
    }

    /// タスク1つ分の brain。専用の停止フラグ、sink、ゲート、ログを持つ。Background では、
    /// 操作する対象のアプリの pid も返す。
    fn brain(
        &self,
        stop: &StopFlag,
        wrap_up: InterruptFlag,
    ) -> Result<(Brain, Option<i32>), String> {
        let plan = &self.plan;
        let protected = lock(&self.protected).clone();
        let target = match (plan.brain.mode, lock(&self.target).clone()) {
            (Mode::Background, None) => Some(wiring::target_app(None, &protected)?),
            (_, t) => t,
        };
        let n = self.tasks_run.fetch_add(1, Ordering::SeqCst);
        let file_log = JsonlLog::in_dir_numbered(&self.log_dir, self.clock, n)
            .map_err(|e| format!("cannot write a log in {}: {e}", self.log_dir.display()))?;
        *lock(&self.last_log) = Some(file_log.path().to_path_buf());
        let log: Arc<dyn EventLog> = Arc::new(file_log);
        let parts = wiring::sink(
            plan,
            wiring::SinkDeps {
                target: target.as_ref(),
                clock: self.clock,
                stop,
                interrupt: &self.interrupt,
                input: &self.input,
                source: self.elements.clone(),
            },
        )?;
        let own = if plan.acts() { protected } else { Vec::new() };
        let keyboard = wiring::keyboard(plan, own.clone());
        let receiver = wiring::receiver(plan, target.as_ref());
        let gate = wiring::gate(
            plan,
            Arc::clone(&self.models.decider),
            lock(&self.confirmer).clone(),
            own,
            receiver.is_some(),
        );
        let feed: Arc<dyn FrameFeed> = Arc::clone(&self.ring) as Arc<dyn FrameFeed>;
        let mut deps = BrainDeps::new(Arc::clone(&self.models.provider), feed, parts.sink, gate);
        deps.decider = Some(Arc::clone(&self.models.decider));
        deps.clock = self.clock;
        deps.stop = stop.clone();
        deps.interrupt = self.interrupt.clone();
        deps.presenter = Arc::clone(&self.presenter);
        deps.log = log;
        deps.elements = parts.elements.map(|e| e as Arc<dyn ElementSource>);
        deps.activity = Some(Arc::clone(&self.arbiter) as Arc<dyn Activity>);
        deps.cursor = Some(Arc::new(vsa_macos::cursor_position));
        deps.frontmost_app = Some(Arc::new(vsa_macos::frontmost_app_label));
        deps.receiver = receiver;
        deps.keyboard = keyboard;
        deps.focus = parts.focus;
        deps.wrap_up = wrap_up;
        if let (true, Some(tap)) = (plan.acts(), &self.tap) {
            deps.can_act = Some(killswitch::can_act_now(Arc::clone(tap)));
        }
        let mut brain = Brain::new(deps, plan.brain.clone());
        brain.set_after_input(*lock(&self.last_input));
        brain.set_last_scroll(*lock(&self.last_scroll));
        Ok((brain, target.map(|t| t.pid)))
    }

    /// セッションの notice コールバックを通して、人に向けた1行を出す。
    pub fn notice(&self, text: &str) {
        (self.notice)(text);
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        for t in &self.background {
            t.abort();
        }
        // アプリに頼んだフルツリーを元に戻す。
        if let Some(source) = &self.elements {
            source.release();
        }
        // キーボードの入力ソースも元に戻す(macOS: メインスレッドは、まだキューを処理して
        // いなければならない。CLI の threads.rs を参照)。
        self.input.shutdown(RELEASE_WAIT);
    }
}

/// [`Runtime::overheard`] の答え(どちらも確率)。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overheard {
    /// エージェントへの指示である。
    pub addressed: f64,
    /// 実行中の指示の訂正である。
    pub corrects: f64,
}

/// 最前面のアプリの表の元の使われ方。
#[derive(Default)]
struct TreeUse {
    /// 使うたびに増える番号。
    last: u64,
    /// 指示を実行中。
    busy: bool,
}

impl TreeUse {
    /// 指示を始める。
    fn begin(&mut self) {
        self.last += 1;
        self.busy = true;
    }

    /// 指示の合間に使った。その番号。実行中なら `None`(終わったときに数え直す)。
    fn touch(&mut self) -> Option<u64> {
        if self.busy {
            return None;
        }
        self.last += 1;
        Some(self.last)
    }

    /// `mine` のあとに、だれも使っていない。
    fn is_last(&self, mine: u64) -> bool {
        !self.busy && self.last == mine
    }
}

/// 指示のあと、アプリに頼んだフルツリーを残しておく時間。
const TREE_KEEP: Duration = Duration::from_secs(120);

/// 聞こえてきた文の判定を待つ時間。
const OVERHEARD_WAIT: Duration = Duration::from_secs(5);

/// planner、decider、speech-to-text と、それらを説明する行。
fn build_models(
    o: &RuntimeOptions,
    plan: &wiring::SessionPlan,
    say: &dyn Fn(&str),
) -> Result<Models, RuntimeError> {
    if let Some(m) = &o.models {
        if !vsa_models::is_fake_spec(&o.provider) {
            return Err(RuntimeError::Other(
                "test models need a fake: provider spec".to_owned(),
            ));
        }
        say(&format!("planner {} | decider test", m.planner.name()));
        return Ok(Models {
            provider: Arc::clone(&m.planner),
            decider: Arc::clone(&m.decider),
            stt: None,
        });
    }
    let cfg = wiring::model_config(&o.key_envs, &o.base_urls, o.key_lookup.as_ref());
    let present = |n: &str| wiring::key_is_set(o.key_lookup.as_ref(), n);
    if let Some(env) = wiring::missing_key_env(&o.provider, &cfg, &present) {
        return Err(RuntimeError::MissingKey { env });
    }
    let provider =
        wiring::planner(&o.provider, &cfg, &o.fake_replies).map_err(RuntimeError::Other)?;
    let choice = ModelChoice {
        provider: o.provider.clone(),
        decider: o.decider.clone(),
        stt: o.stt.clone(),
    };
    let (decider_spec, fell_back) = wiring::decider_choice(&choice, &cfg, &present);
    if let Some(n) = fell_back {
        say(&n);
    }
    wiring::check_live_decider(plan.acts(), &decider_spec).map_err(RuntimeError::Other)?;
    let decider = wiring::decider(&decider_spec, &cfg).map_err(RuntimeError::Other)?;
    let stt = match &o.stt {
        Some(spec) => {
            if let Some(env) = wiring::missing_key_env(spec, &cfg, &present) {
                return Err(RuntimeError::MissingKey { env });
            }
            Some(wiring::stt(spec, &cfg).map_err(RuntimeError::Other)?)
        }
        None => None,
    };
    let shown = vsa_types::text::escape_hidden;
    say(&format!(
        "planner {} | decider {}{}",
        provider.name(),
        shown(&decider_spec),
        o.stt
            .as_deref()
            .map(|s| format!(" | stt {}", shown(s)))
            .unwrap_or_default()
    ));
    if plan.acts() {
        match plan.brain.autonomy {
            Autonomy::Ask if !decider.sees_screen() => {
                say(&wiring::blind_decider_warning(&decider_spec));
            }
            Autonomy::Auto => say(wiring::AUTO_LINE),
            Autonomy::Ask => {}
        }
    }
    Ok(Models {
        provider,
        decider,
        stt,
    })
}

/// 停止キーの背後にある入力 tap。動作するセッションは、これがなければ開始を拒否
/// する。ドライランは、Input Monitoring がすでに許可されているときだけ開始する。
fn start_kill_switch(
    plan: &wiring::SessionPlan,
    arbiter: &Arc<InputArbiter>,
    stop: &StopHandle,
    key: StopKey,
    say: &dyn Fn(&str),
) -> Result<Option<Arc<InputTap>>, RuntimeError> {
    if !killswitch::wants_tap(plan.acts(), vsa_macos::permissions().input_monitoring) {
        let why = if cfg!(target_os = "macos") {
            "Input Monitoring is not granted"
        } else {
            "there is no input tap on this system"
        };
        say(&format!(
            "kill switch off in this dry run ({why}; nothing is posted)"
        ));
        return Ok(None);
    }
    let on_input = {
        let a = Arc::clone(arbiter);
        Box::new(move |i| a.handle(i))
    };
    match killswitch::start_tap(on_input, stop.clone()) {
        Ok(tap) => {
            say(match key {
                StopKey::EscTwice => "kill switch on: Esc twice within 1 s stops everything",
                StopKey::Esc => "kill switch on: Esc stops everything",
            });
            Ok(Some(Arc::new(tap)))
        }
        Err(e) if plan.acts() => Err(RuntimeError::Permission {
            what: "Input Monitoring".to_owned(),
            fix: format!(
                "The kill switch's input tap could not start ({e}), and the agent never acts \
                 without it. Turn it on in System Settings > Privacy & Security > Input \
                 Monitoring."
            ),
        }),
        Err(e) => {
            say(&format!(
                "kill switch off ({e}): the stop key will not stop the agent (nothing is posted)"
            ));
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
