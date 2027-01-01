//! コマンドライン: 引数の構造体と、フラグどうしの関係を決めるルール。
//!
//! ここにあるものはすべて純粋で、ルールをユニットテストできる。サブコマンドは、
//! 検証済みの値を読むだけである。実行中のプロセスに関する事実(stdin が端末か、
//! macOS か)は、[`Env`] を通して渡す。

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use vsa_brain::LoopCheck;
use vsa_models::{DEFAULT_PROVIDER, is_fake_spec};
use vsa_runtime::{DEFAULT_AUTO_PAUSE, DEFAULT_MAX_SECONDS, DEFAULT_MAX_TURNS};
use vsa_types::{Autonomy, CoordinateSpace, Effort, Mode, StopKey};

#[derive(Debug, Parser)]
#[command(
    name = "vsa",
    version,
    about = "macOS(14 以降)向けの、音声と画面のエージェント。",
    long_about = "macOS(14 以降)向けの、音声と画面のエージェント。\n\n\
        --live を付けない限り、アプリには何も届かない。付けない場合は、どの mode も\
        ドライランになり、計画と判定を行い、送るはずの入力をそのまま表示する。"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// 画面に対して、タスク1つ(文字入力または音声)を実行する。
    Run(RunArgs),
    /// 権限、ディスプレイ、キー、モデルを確認し、直すべき点を伝える。
    Doctor(DoctorArgs),
    /// stdin のコマンド行をパースして、対応する OS イベントを表示する。
    Parse(ParseArgs),
    /// しばらく画面をキャプチャして、キャプチャの統計を表示する。
    Capture(CaptureArgs),
    /// 実行ごとの時間の内訳の表(合計・平均つき)を表示する。`--detail` でコマンドごとの時計、`--json` で JSON。
    Replay(ReplayArgs),
    /// docs/API.md のローカル HTTP API を、127.0.0.1 で提供する(メニューバーアプリ向けなど)。
    Serve(ServeArgs),
}

/// macOS でのスクリーンショットの撮り方。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum CaptureKind {
    /// ScreenCaptureKit によるワンショットのスクリーンショット。
    #[default]
    Sck,
    /// `/usr/sbin/screencapture`(遅いフォールバック。overlay は隠せない)。
    Cli,
}

/// planner が X と Y をどう書くか(`--coords`)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CoordsArg {
    /// スクリーンショットのピクセル。
    Pixels,
    /// スクリーンショットに重ねた 0-1000 のグリッド。
    Norm1000,
}

impl CaptureKind {
    pub fn runtime(self) -> vsa_runtime::CaptureKind {
        match self {
            Self::Sck => vsa_runtime::CaptureKind::Sck,
            Self::Cli => vsa_runtime::CaptureKind::Cli,
        }
    }
}

impl CoordsArg {
    pub fn space(self) -> CoordinateSpace {
        match self {
            Self::Pixels => CoordinateSpace::Pixels,
            Self::Norm1000 => CoordinateSpace::Norm1000,
        }
    }
}

/// `run` と `doctor` が共有するモデルの選択。
#[derive(Clone, Debug, Args)]
pub struct ModelArgs {
    /// planner のモデル。VENDOR:MODEL 形式の文字列を1つ指定する。
    /// 例: anthropic:claude-haiku-5-5, openai:gpt-5-mini, ollama:qwen3-vl:8b, fake:demo
    #[arg(long, default_value = DEFAULT_PROVIDER)]
    pub provider: String,
    /// リスク、「終わったか」、「自分宛てか」を判定するモデル。
    /// デフォルトは planner のモデル(structured:<provider>)。fake の planner では `local`。
    #[arg(long)]
    pub decider: Option<String>,
    /// speech-to-text のモデル。音声入力のときだけ必要。
    #[arg(long)]
    pub stt: Option<String>,
    /// ベンダーのキーを別の変数から読む: VENDOR=ENV_NAME(複数指定できる)。
    #[arg(long = "key-env", value_name = "VENDOR=ENV")]
    pub key_env: Vec<String>,
    /// ベンダーのリクエストを別のエンドポイントに送る: VENDOR=URL(複数指定できる)。
    /// 例: ollama=http://gpu-box:11434/v1
    #[arg(long = "base-url", value_name = "VENDOR=URL")]
    pub base_url: Vec<String>,
}

#[derive(Clone, Debug, Args)]
pub struct RunArgs {
    /// タスクを文字で指定する。
    #[arg(long)]
    pub text: Option<String>,
    /// マイクで音声を聞く。
    #[arg(long)]
    pub voice: bool,
    /// マイクの代わりに、WAV ファイルから音声を読む。
    #[arg(long, value_name = "WAV")]
    pub voice_file: Option<PathBuf>,
    /// drive、background、guide のいずれか。
    /// drive(デフォルト)は、実際のポインタとキーボードを使う。
    /// background は、1つのアプリの中だけで動き、ポインタには触れない。
    /// guide は、指し示すことと描くことだけを行う。
    #[arg(long, default_value = "drive", value_parser = parse_mode, value_name = "MODE")]
    pub mode: ModeArg,
    /// 入力を OS に届ける。指定しないと、どの mode もドライランになる。
    #[arg(long)]
    pub live: bool,
    #[command(flatten)]
    pub models: ModelArgs,
    /// planner が座標をどう書くか(デフォルト: モデルファミリーの慣習に従う)。
    #[arg(long, value_enum)]
    pub coords: Option<CoordsArg>,
    /// background モード: 操作するアプリを名前または bundle id で指定する。
    /// デフォルトは、カウントダウンのあとに最前面にあるアプリ(この端末は除く)。
    #[arg(long, value_name = "NAME")]
    pub target_app: Option<String>,
    /// 画面をキャプチャする代わりに、これらの画像を再生する(ドライランのみ)。
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// macOS でのスクリーンショットの方式。
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// 画面上の overlay を表示する(macOS)。
    #[arg(long)]
    pub overlay: bool,
    /// `say` の行を声に出して読み上げる(macOS)。
    /// 音声入力と併用すると、エージェントが話している間はマイクをミュートする。
    #[arg(long)]
    pub speak: bool,
    /// auto(デフォルト): 確認せずに動作する。取り消せない操作(送信、削除、支払いなど)だけは、
    /// 尋ねる相手がいないので実行しない。hard deny のルール、この端末には入力しないルール、
    /// kill switch も有効。
    /// ask: リスクのあるコマンドをすべて decider で判定し、先に y/N で確認する。
    #[arg(long, default_value = "auto", value_parser = parse_autonomy, value_name = "auto|ask")]
    pub autonomy: Autonomy,
    /// 実行中のタスクを止める操作。esc-twice(デフォルト)は、1秒以内に Esc を2回押す。
    /// esc は、Esc を1回押す。
    #[arg(long, default_value = "esc-twice", value_parser = parse_stop_key, value_name = "esc|esc-twice")]
    pub stop_key: StopKey,
    /// タスクごとの planner のターン数。
    #[arg(long, default_value_t = DEFAULT_MAX_TURNS, value_parser = clap::value_parser!(u32).range(1..=200), value_name = "N")]
    pub max_turns: u32,
    /// タスクごとの秒数。
    #[arg(long, default_value_t = DEFAULT_MAX_SECONDS, value_parser = parse_seconds, value_name = "SECONDS")]
    pub max_seconds: f64,
    /// --autonomy auto のとき、cmd+delete 系と Return を押すテキストの前に待つ秒数。
    /// 待つ間は表示し、stop か引き継ぎでスキップできる。0 にすると一時停止をなくす。
    #[arg(long, default_value_t = DEFAULT_AUTO_PAUSE.as_secs_f64(), value_parser = parse_pause, value_name = "SECONDS")]
    pub auto_pause: f64,
    /// プランナーが返信の前に考える量。low がいちばん速い。default はモデルの既定
    /// （Haiku 5.5 は medium）。対応しないモデルでは無視する。
    #[arg(long, default_value = "low", value_parser = parse_effort, value_name = "low|medium|high|default")]
    pub effort: EffortArg,
    /// 文字入力がうまくいった直後のターンだけ、プランナーに考えさせない。速くなるが、
    /// 画面の読み違いが増えうる。思考を切れないモデルでは無視する。
    #[arg(long, env = "VSA_QUICK_TURNS", value_parser = clap::builder::FalseyValueParser::new())]
    pub quick_turns: bool,
    /// 同じ画面に戻るループの扱い。off: 調べない。log(既定): ログに書くだけ。feedback: 次のターンに
    /// 伝える。escalate: 伝えたうえで、2 回目からはそのターンだけ考える量を上げる。
    #[arg(long, env = "VSA_LOOP_CHECK", default_value = "log", value_parser = parse_loop_check, value_name = "off|log|feedback|escalate")]
    pub loop_check: LoopCheck,
    /// live の実行が、vsa を動かしている端末に入力を送ることを許す。
    /// エージェントのキー入力が、シェルに入ってしまう。
    #[arg(long)]
    pub allow_terminal_focus: bool,
    /// JSONL の実行ログを置くフォルダ。デフォルトはユーザーごとのフォルダ(vsa doctor を参照)。
    /// ログには、エージェントが入力したものと読んだものが入る。
    #[arg(long, value_name = "DIR")]
    pub log_dir: Option<PathBuf>,
    /// planner が見るフレームをすべて、JPEG ファイル(`frame-NNNNNN.jpg`)で DIR に書き出す。
    /// 所有者のみが読める。モデルに何を見せたかを確認するためのもの。
    #[arg(long, value_name = "DIR")]
    pub save_frames: Option<PathBuf>,
    /// live の実行で、台本どおりに動く(`fake:`)planner や speech-to-text を使えるようにする。
    /// 実機での入力経路のテスト用。
    /// 台本の行は、モデルが出したときと同じように、最前面のアプリに送られる。
    #[arg(long)]
    pub allow_fake_live: bool,
    /// テスト用のフック: `fake:` provider への planner の返信。1ターンにつき1つ。
    #[arg(long, hide = true, value_name = "TEXT")]
    pub fake_reply: Vec<String>,
}

/// `vsa serve`。非対話で、入力する "yes" もカウントダウンもない。
/// `--live` が切り替えスイッチになる。
#[derive(Clone, Debug, Args)]
pub struct ServeArgs {
    /// 127.0.0.1 のポート(待ち受けるアドレスはここだけ)。
    /// 0 なら空いている任意のポート(server.json を参照)。
    #[arg(long, default_value_t = 47821, value_name = "PORT")]
    pub port: u16,
    /// 入力を OS に届ける。指定しないと、どのタスクもドライランになる。
    #[arg(long)]
    pub live: bool,
    /// drive(デフォルト)、background、guide のいずれか。
    #[arg(long, default_value = "drive", value_parser = parse_serve_mode, value_name = "MODE")]
    pub mode: Mode,
    /// auto(デフォルト): 取り消せない操作(送信、削除、支払いなど)の前だけ、API のイベント
    /// `confirm` で確認する。
    /// ask: リスクのあるコマンドをすべて判定し、同じイベントで確認する。答えがなければ実行しない。
    #[arg(long, default_value = "auto", value_parser = parse_autonomy, value_name = "auto|ask")]
    pub autonomy: Autonomy,
    /// 実行中のタスクを止める操作: esc(serve のデフォルト)または esc-twice。
    #[arg(long, default_value = "esc", value_parser = parse_stop_key, value_name = "esc|esc-twice")]
    pub stop_key: StopKey,
    /// planner のモデル。VENDOR:MODEL 形式の文字列を1つ指定する。
    #[arg(long, default_value = DEFAULT_PROVIDER, value_name = "SPEC")]
    pub provider: String,
    /// 判定用のモデル(デフォルト: planner のモデル。fake の planner では `local`)。
    #[arg(long, value_name = "SPEC")]
    pub decider: Option<String>,
    /// ベンダーのキーを別の変数から読む: VENDOR=ENV_NAME(複数指定できる)。
    #[arg(long = "key-env", value_name = "VENDOR=ENV")]
    pub key_env: Vec<String>,
    /// ベンダーのリクエストを別のエンドポイントに送る: VENDOR=URL(複数指定できる)。
    #[arg(long = "base-url", value_name = "VENDOR=URL")]
    pub base_url: Vec<String>,
    /// タスクごとの planner のターン数。
    #[arg(long, default_value_t = DEFAULT_MAX_TURNS, value_parser = clap::value_parser!(u32).range(1..=200), value_name = "N")]
    pub max_turns: u32,
    /// タスクごとの秒数。
    #[arg(long, default_value_t = DEFAULT_MAX_SECONDS, value_parser = parse_seconds, value_name = "SECONDS")]
    pub max_seconds: f64,
    /// cmd+delete 系と Return を押すテキストの前に待つ秒数(0: なし)。
    #[arg(long, default_value_t = DEFAULT_AUTO_PAUSE.as_secs_f64(), value_parser = parse_pause, value_name = "SECONDS")]
    pub auto_pause: f64,
    /// プランナーが返信の前に考える量。low がいちばん速い。default はモデルの既定
    /// （Haiku 5.5 は medium）。対応しないモデルでは無視する。
    #[arg(long, default_value = "low", value_parser = parse_effort, value_name = "low|medium|high|default")]
    pub effort: EffortArg,
    /// 文字入力がうまくいった直後のターンだけ、プランナーに考えさせない。速くなるが、
    /// 画面の読み違いが増えうる。思考を切れないモデルでは無視する。
    #[arg(long, env = "VSA_QUICK_TURNS", value_parser = clap::builder::FalseyValueParser::new())]
    pub quick_turns: bool,
    /// 同じ画面に戻るループの扱い。off: 調べない。log(既定): ログに書くだけ。feedback: 次のターンに
    /// 伝える。escalate: 伝えたうえで、2 回目からはそのターンだけ考える量を上げる。
    #[arg(long, env = "VSA_LOOP_CHECK", default_value = "log", value_parser = parse_loop_check, value_name = "off|log|feedback|escalate")]
    pub loop_check: LoopCheck,
    /// background モード: 操作するアプリ(デフォルト: タスク開始時に最前面にあるアプリ)。
    #[arg(long, value_name = "NAME")]
    pub target_app: Option<String>,
    /// エージェントが入力も読み取りもしてはならないプロセス(複数指定できる)。
    /// メニューバーアプリは自分の pid を渡す。このサーバー自身は、常に保護される。
    #[arg(long = "protect-pid", value_name = "PID")]
    pub protect_pid: Vec<i32>,
    /// 起動時に、API キーを入れた JSON を1行、stdin から読む({"ANTHROPIC_API_KEY":"..."})。
    /// 環境変数より優先して使う。
    /// そのあとも stdin は開いたままにする。
    /// 閉じられたら、サーバーはタスクを止め、入力を離して終了する。
    #[arg(long)]
    pub keys_stdin: bool,
    /// 起動時に、新しい API トークンを作る。
    #[arg(long)]
    pub rotate_token: bool,
    /// api-token と server.json を置くフォルダ。
    /// デフォルトは、macOS では ~/Library/Application Support/voice-screen-agent。
    #[arg(long, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    /// JSONL の実行ログを置くフォルダ(デフォルト: ユーザーごとのフォルダ)。
    #[arg(long, value_name = "DIR")]
    pub log_dir: Option<PathBuf>,
    /// 画面をキャプチャする代わりに、これらの画像を再生する(ドライランのみ)。
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// macOS でのスクリーンショットの方式。
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// live のサーバーで、台本どおりに動く(`fake:`)planner を使えるようにする。
    #[arg(long)]
    pub allow_fake_live: bool,
    /// テスト用のフック: `fake:` provider への planner の返信。1ターンにつき1つ。
    #[arg(long, hide = true, value_name = "TEXT")]
    pub fake_reply: Vec<String>,
}

fn parse_serve_mode(s: &str) -> Result<Mode, String> {
    s.trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|_| format!("unknown mode {s:?}: use drive, background or guide"))
}

/// `serve` のフラグが、組み合わせとして成り立つかを検査する。メッセージは人が
/// 読むためのもの。
pub fn validate_serve(a: &ServeArgs, macos: bool) -> Result<(), String> {
    if a.live && a.mode == Mode::Guide {
        return Err("guide mode never acts (it only points and draws): leave out --live.".into());
    }
    if a.live && !a.frames.is_empty() {
        return Err(
            "--frames replays saved images; they must never drive real input. Leave out --live."
                .into(),
        );
    }
    if a.target_app.is_some() && a.mode != Mode::Background {
        return Err("--target-app only applies to --mode background.".into());
    }
    if a.mode == Mode::Background && !macos {
        return Err(format!(
            "--mode background needs macOS accessibility, which this system ({}) does not have.",
            std::env::consts::OS
        ));
    }
    if !a.fake_reply.is_empty() && !a.provider.trim().starts_with("fake:") {
        return Err("--fake-reply only works with a fake: provider.".into());
    }
    if a.live && !a.allow_fake_live && (is_fake_spec(&a.provider) || !a.fake_reply.is_empty()) {
        return Err(format!(
            "the planner {} is a test double: a live server would post its scripted commands. \
             Pick a real model, or add --allow-fake-live on purpose.",
            crate::term::shown(a.provider.trim())
        ));
    }
    for p in &a.key_env {
        parse_key_env(p)?;
    }
    for p in &a.base_url {
        parse_base_url(p)?;
    }
    Ok(())
}

#[derive(Clone, Debug, Args)]
pub struct DoctorArgs {
    #[command(flatten)]
    pub models: ModelArgs,
    /// 足りない権限ごとに macOS に許可を求め、この端末が System Settings に表示されるようにする。
    /// ダイアログが出るのは一度だけのものもある。
    #[arg(long)]
    pub request: bool,
}

#[derive(Clone, Debug, Args)]
pub struct ParseArgs {
    /// 想定するフレームの幅(ピクセル)。
    #[arg(long, default_value_t = 1280)]
    pub width: u32,
    /// 想定するフレームの高さ(ピクセル)。
    #[arg(long, default_value_t = 800)]
    pub height: u32,
}

#[derive(Clone, Debug, Args)]
pub struct CaptureArgs {
    /// キャプチャする時間。
    #[arg(long, default_value_t = 5.0)]
    pub seconds: f64,
    /// 画面をキャプチャする代わりに、これらの画像を再生する。
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// macOS でのスクリーンショットの方式。
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// change gate が残したすべてのフレームを、JPEG ファイルとして DIR に書き出す。
    /// planner が見るものを確認する、デバッグ用。
    #[arg(long, value_name = "DIR")]
    pub save: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct ReplayArgs {
    /// 実行ログを置くフォルダ(`vsa run` の `--log-dir`)か、ログのファイル 1 つ。
    /// デフォルトは同じユーザーごとのフォルダ。
    pub log_dir: Option<PathBuf>,
    /// 表に出す実行の数(新しいものから)。
    #[arg(long, default_value_t = 10, value_name = "N")]
    pub last: usize,
    /// 表の代わりに JSON を出す(`runs`、`totals`、`averages`)。
    #[arg(long)]
    pub json: bool,
    /// 表の代わりに、いちばん新しい実行の、コマンドごとの時計を出す。
    #[arg(long)]
    pub detail: bool,
}

pub use vsa_runtime::log_dir;

/// 書かれたとおりの `--mode`。`dry-run` は、「--live なしの drive」を表す、非推奨で
/// 隠した書き方である。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeArg {
    pub mode: Mode,
    pub deprecated_dry_run: bool,
}

impl ModeArg {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            deprecated_dry_run: false,
        }
    }
}

fn parse_autonomy(s: &str) -> Result<Autonomy, String> {
    s.parse()
}

fn parse_stop_key(s: &str) -> Result<StopKey, String> {
    s.parse()
}

/// タスクごとの秒数: 0 より大きく、1時間以内。
fn parse_seconds(s: &str) -> Result<f64, String> {
    match s.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 && v <= 3600.0 => Ok(v),
        _ => Err(format!(
            "{s:?} is not a number of seconds between 0 and 3600"
        )),
    }
}

/// auto の一時停止: 0(なし)から 60 秒まで。
fn parse_pause(s: &str) -> Result<f64, String> {
    match s.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && (0.0..=60.0).contains(&v) => Ok(v),
        _ => Err(format!("{s:?} is not a number of seconds between 0 and 60")),
    }
}

/// `--effort` の値。`None` はモデルの既定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffortArg(pub Option<Effort>);

fn parse_loop_check(s: &str) -> Result<LoopCheck, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(LoopCheck::Off),
        "log" => Ok(LoopCheck::Log),
        "feedback" => Ok(LoopCheck::Feedback),
        "escalate" => Ok(LoopCheck::Escalate),
        _ => Err(format!("{s:?} is not off, log, feedback or escalate")),
    }
}

fn parse_effort(s: &str) -> Result<EffortArg, String> {
    if s.trim().eq_ignore_ascii_case("default") {
        return Ok(EffortArg(None));
    }
    s.parse::<Effort>()
        .map(|e| EffortArg(Some(e)))
        .map_err(|_| format!("{s:?} is not low, medium, high or default"))
}

fn parse_mode(s: &str) -> Result<ModeArg, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "dry-run" | "dryrun" | "dry_run" => Ok(ModeArg {
            mode: Mode::Drive,
            deprecated_dry_run: true,
        }),
        other => other
            .parse()
            .map(ModeArg::new)
            .map_err(|_| format!("unknown mode {other:?}: use drive, background or guide")),
    }
}

/// `--mode dry-run` のときに出す1行の通知。
pub const DRY_RUN_NOTICE: &str = "note: --mode dry-run is deprecated: a run is a dry run unless you \
     pass --live (this is --mode drive without --live).";

/// タスクをどこから受け取るか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSource {
    Text(String),
    Microphone,
    WavFile(PathBuf),
}

/// `validate_run` が知る必要がある、プロセスに関する情報。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Env {
    /// 標準入力が端末である(パイプやファイルではない)。
    pub stdin_tty: bool,
    /// 標準出力が端末である(プロンプトはそこに出力する)。
    pub stdout_tty: bool,
    pub macos: bool,
}

impl Env {
    pub fn current() -> Self {
        Self {
            stdin_tty: crate::term::stdin_is_terminal(),
            stdout_tty: crate::term::stdout_is_terminal(),
            macos: cfg!(target_os = "macos"),
        }
    }
}

/// `run` のフラグが、組み合わせとして成り立つかを検査し、タスクの入力元を返す。
/// メッセージは人が読むためのもの。
pub fn validate_run(a: &RunArgs, env: Env) -> Result<InputSource, String> {
    let mode = a.mode.mode;
    if a.live && a.mode.deprecated_dry_run {
        return Err(
            "--mode dry-run with --live contradicts itself: use --mode drive --live, \
             or leave out --live for a dry run."
                .to_owned(),
        );
    }
    if a.live && mode == Mode::Guide {
        return Err("guide mode never acts (it only points and draws): leave out --live.".into());
    }
    if a.live && !a.frames.is_empty() {
        return Err(
            "--frames replays saved images; they must never drive real input. \
             Leave out --live (a dry run), or leave out --frames to use the screen."
                .to_owned(),
        );
    }
    if a.overlay && a.capture == CaptureKind::Cli {
        return Err(
            "--overlay needs --capture sck: the screencapture fallback cannot keep \
             the overlay out of the screenshots, so the model would see it."
                .to_owned(),
        );
    }
    if a.target_app.is_some() && mode != Mode::Background {
        return Err("--target-app only applies to --mode background.".to_owned());
    }
    if mode == Mode::Background && !env.macos {
        return Err(format!(
            "--mode background works inside one app through macOS accessibility, which this \
             system ({}) does not have, not even for a dry run. Use --mode drive (a dry run) \
             with --frames to preview plans here.",
            std::env::consts::OS
        ));
    }
    if !a.fake_reply.is_empty() && !a.models.provider.trim().starts_with("fake:") {
        return Err("--fake-reply only works with a fake: provider.".to_owned());
    }
    if a.live && !a.allow_fake_live {
        let scripted = if is_fake_spec(&a.models.provider) {
            Some(format!("the planner {}", a.models.provider.trim()))
        } else if !a.fake_reply.is_empty() {
            Some("--fake-reply".to_owned())
        } else {
            a.models
                .stt
                .as_deref()
                .filter(|s| is_fake_spec(s))
                .map(|s| format!("the speech-to-text {}", s.trim()))
        };
        if let Some(what) = scripted {
            return Err(format!(
                "{} is a test double: a live run would post its scripted commands to the app \
                 in front. Pick a real model, or add --allow-fake-live if you are testing the \
                 input path on purpose.",
                crate::term::shown(&what)
            ));
        }
    }
    let text = a.text.as_deref().map(str::trim);
    let source = match (text, a.voice, &a.voice_file) {
        (Some(""), _, _) => return Err("--text is empty: say what to do.".to_owned()),
        (Some(t), false, None) => InputSource::Text(t.to_owned()),
        (None, true, None) => InputSource::Microphone,
        (None, false, Some(p)) => InputSource::WavFile(p.clone()),
        (None, false, None) => {
            return Err("nothing to do: pass --text \"...\", --voice or --voice-file x.wav".into());
        }
        _ => return Err("pick one input: --text, --voice or --voice-file".to_owned()),
    };
    if !matches!(source, InputSource::Text(_)) && a.models.stt.is_none() {
        return Err(
            "voice input needs a speech-to-text model: add --stt SPEC, e.g. \
             --stt openai:gpt-4o-mini-transcribe or --stt \"command:whisper-cli -m model.bin -nt -f\""
                .to_owned(),
        );
    }
    if a.live && !env.stdin_tty {
        return Err(
            "--live needs an interactive terminal on stdin: you confirm the start and \
             risky actions by typing, and piped input cannot answer for you."
                .to_owned(),
        );
    }
    if a.live && !env.stdout_tty {
        return Err(
            "--live needs the terminal on stdout too: the start-up question and every \
             confirmation are printed there, and nobody would see them in a file or a pipe."
                .to_owned(),
        );
    }
    Ok(source)
}

/// `VENDOR=VALUE` のペア1つ(`--key-env`、`--base-url`)。vendor は小文字にする。
fn pair<'a>(flag: &str, text: &'a str) -> Result<(String, &'a str), String> {
    let (vendor, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{flag} expects VENDOR=VALUE, got {text:?}"))?;
    let vendor = vendor.trim().to_ascii_lowercase();
    if vendor.is_empty() {
        return Err(format!("{flag} expects VENDOR=VALUE, got {text:?}"));
    }
    Ok((vendor, value.trim()))
}

/// `--key-env VENDOR=ENV` のペア1つ。
pub fn parse_key_env(text: &str) -> Result<(String, String), String> {
    let (vendor, env) = pair("--key-env", text)?;
    let valid_env = !env.is_empty()
        && env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !env.starts_with(|c: char| c.is_ascii_digit());
    if !valid_env {
        return Err(format!(
            "--key-env expects VENDOR=ENV_NAME (an environment variable name), got {text:?}"
        ));
    }
    Ok((vendor, env.to_owned()))
}

/// `--base-url VENDOR=URL` のペア1つ: スペースを含まない http または https の URL。
pub fn parse_base_url(text: &str) -> Result<(String, String), String> {
    let (vendor, url) = pair("--base-url", text)?;
    let lower = url.to_ascii_lowercase();
    let scheme_ok = lower.starts_with("http://") || lower.starts_with("https://");
    let host_ok = url
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.is_empty());
    if !scheme_ok || !host_ok || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "--base-url expects VENDOR=http(s)://host[:port][/path], got {text:?}"
        ));
    }
    Ok((vendor, url.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use vsa_runtime::default_log_dir;

    const TTY_MAC: Env = Env {
        stdin_tty: true,
        stdout_tty: true,
        macos: true,
    };

    fn run_args(extra: &[&str]) -> Result<RunArgs, clap::Error> {
        let mut argv = vec!["vsa", "run"];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv).map(|c| match c.command {
            Cmd::Run(a) => a,
            other => panic!("not run: {other:?}"),
        })
    }

    fn check_in(env: Env, extra: &[&str]) -> Result<InputSource, String> {
        validate_run(&run_args(extra).expect("parses"), env)
    }

    fn check(extra: &[&str]) -> Result<InputSource, String> {
        check_in(TTY_MAC, extra)
    }

    fn serve_args(extra: &[&str]) -> Result<ServeArgs, clap::Error> {
        let mut argv = vec!["vsa", "serve"];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv).map(|c| match c.command {
            Cmd::Serve(a) => a,
            other => panic!("not serve: {other:?}"),
        })
    }

    #[test]
    fn serve_defaults_are_a_drive_dry_run_on_47821_stopped_by_one_esc() {
        let a = serve_args(&[]).expect("parses");
        assert_eq!(a.port, 47821);
        assert!(!a.live && !a.keys_stdin && !a.rotate_token);
        assert_eq!(a.mode, Mode::Drive);
        assert_eq!(a.autonomy, Autonomy::Auto);
        assert_eq!(a.stop_key, StopKey::Esc);
        assert_eq!(a.provider, DEFAULT_PROVIDER);
        assert_eq!((a.max_turns, a.max_seconds, a.auto_pause), (30, 300.0, 3.0));
        assert!(validate_serve(&a, true).is_ok());
        let a = serve_args(&[
            "--port",
            "5000",
            "--live",
            "--mode",
            "background",
            "--autonomy",
            "ask",
            "--stop-key",
            "esc-twice",
            "--protect-pid",
            "10",
            "--protect-pid",
            "11",
            "--keys-stdin",
            "--rotate-token",
            "--state-dir",
            "/s",
            "--key-env",
            "anthropic=MY_KEY",
            "--target-app",
            "Notes",
        ])
        .expect("parses");
        assert_eq!(a.port, 5000);
        assert_eq!(a.protect_pid, [10, 11]);
        assert_eq!(a.stop_key, StopKey::EscTwice);
        assert!(validate_serve(&a, true).is_ok());
        assert!(validate_serve(&a, false).is_err(), "background needs macOS");
    }

    #[test]
    fn serve_refuses_contradictions() {
        for (argv, needle) in [
            (&["--live", "--mode", "guide"][..], "guide mode never acts"),
            (&["--live", "--frames", "a.png"], "--frames"),
            (&["--target-app", "Notes"], "--target-app"),
            (&["--live", "--provider", "fake:demo"], "test double"),
            (&["--fake-reply", "done"], "--fake-reply"),
            (&["--key-env", "anthropic=1BAD"], "--key-env"),
        ] {
            let a = serve_args(argv).expect("parses");
            let e = validate_serve(&a, true).expect_err("refused");
            assert!(e.contains(needle), "{argv:?}: {e}");
        }
        let ok = serve_args(&["--live", "--provider", "fake:demo", "--allow-fake-live"])
            .expect("parses");
        assert!(validate_serve(&ok, true).is_ok());
        assert!(serve_args(&["--mode", "dry-run"]).is_err());
        assert!(serve_args(&["--port", "70000"]).is_err());
    }

    #[test]
    fn defaults_are_a_drive_dry_run_with_the_default_planner() {
        let a = run_args(&["--text", "hi"]).expect("parses");
        assert_eq!(a.mode, ModeArg::new(Mode::Drive));
        assert!(!a.live);
        assert_eq!(a.models.provider, DEFAULT_PROVIDER);
        assert_eq!(a.models.decider, None);
        assert_eq!(a.models.stt, None);
        assert_eq!(a.coords, None);
        assert_eq!(a.capture, CaptureKind::Sck);
        assert_eq!(a.log_dir, None);
        assert!(!a.allow_terminal_focus);
        assert_eq!(a.autonomy, Autonomy::Auto);
        assert_eq!(a.stop_key, StopKey::EscTwice);
        assert_eq!((a.max_turns, a.max_seconds), (30, 300.0));
        assert_eq!(a.auto_pause, 3.0);
        assert_eq!(a.effort, EffortArg(Some(Effort::Low)));
    }

    #[test]
    fn loop_check_takes_one_of_four_levels() {
        assert_eq!(
            run_args(&["--text", "x"]).expect("parses").loop_check,
            LoopCheck::Log
        );
        for (v, want) in [
            ("off", LoopCheck::Off),
            ("ESCALATE", LoopCheck::Escalate),
            ("feedback", LoopCheck::Feedback),
        ] {
            let a = run_args(&["--text", "x", "--loop-check", v]).expect("parses");
            assert_eq!(a.loop_check, want, "{v}");
        }
        assert!(run_args(&["--text", "x", "--loop-check", "on"]).is_err());
        assert_eq!(
            serve_args(&["--loop-check", "log"])
                .expect("parses")
                .loop_check,
            LoopCheck::Log
        );
    }

    #[test]
    fn effort_takes_a_level_or_the_model_default() {
        for (v, want) in [
            ("medium", Some(Effort::Medium)),
            ("HIGH", Some(Effort::High)),
            ("default", None),
        ] {
            let a = run_args(&["--text", "x", "--effort", v]).expect("parses");
            assert_eq!(a.effort, EffortArg(want), "{v}");
        }
        assert!(run_args(&["--text", "x", "--effort", "max"]).is_err());
        let a = serve_args(&["--effort", "high"]).expect("parses");
        assert_eq!(a.effort, EffortArg(Some(Effort::High)));
        assert_eq!(
            serve_args(&[]).expect("parses").effort,
            EffortArg(Some(Effort::Low))
        );
    }

    #[test]
    fn autonomy_stop_key_and_limits() {
        let a = run_args(&[
            "--text",
            "x",
            "--autonomy",
            "ask",
            "--stop-key",
            "esc",
            "--max-turns",
            "50",
            "--max-seconds",
            "600",
            "--auto-pause",
            "0",
        ])
        .expect("parses");
        assert_eq!(a.autonomy, Autonomy::Ask);
        assert_eq!(a.stop_key, StopKey::Esc);
        assert_eq!((a.max_turns, a.max_seconds, a.auto_pause), (50, 600.0, 0.0));
        for bad in [
            &["--autonomy", "yolo"][..],
            &["--stop-key", "space"],
            &["--max-turns", "0"],
            &["--max-seconds", "-1"],
            &["--max-seconds", "nan"],
            &["--auto-pause", "61"],
            &["--no-confirm"],
        ] {
            let mut argv = vec!["--text", "x"];
            argv.extend_from_slice(bad);
            assert!(run_args(&argv).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn frames_take_several_values() {
        let a = run_args(&["--text", "x", "--frames", "a.png", "b.png"]).expect("parses");
        assert_eq!(
            a.frames,
            vec![PathBuf::from("a.png"), PathBuf::from("b.png")]
        );
    }

    #[test]
    fn modes_and_the_hidden_dry_run_alias() {
        for (arg, mode, deprecated) in [
            ("drive", Mode::Drive, false),
            ("Background", Mode::Background, false),
            ("guide", Mode::Guide, false),
            ("dry-run", Mode::Drive, true),
            ("DryRun", Mode::Drive, true),
        ] {
            let a = run_args(&["--text", "x", "--mode", arg]).expect("parses");
            assert_eq!(a.mode.mode, mode, "{arg}");
            assert_eq!(a.mode.deprecated_dry_run, deprecated, "{arg}");
        }
        assert!(run_args(&["--text", "x", "--mode", "turbo"]).is_err());
        assert!(DRY_RUN_NOTICE.contains("--live"));
    }

    #[test]
    fn coords_and_repeatable_model_pairs() {
        let a = run_args(&[
            "--text",
            "x",
            "--coords",
            "norm1000",
            "--base-url",
            "ollama=http://box:11434/v1",
            "--base-url",
            "openai=https://proxy/v1",
            "--key-env",
            "openai=OTHER",
        ])
        .expect("parses");
        assert_eq!(
            a.coords.map(CoordsArg::space),
            Some(CoordinateSpace::Norm1000)
        );
        assert_eq!(a.models.base_url.len(), 2);
        assert_eq!(a.models.key_env, vec!["openai=OTHER".to_owned()]);
        assert_eq!(CoordsArg::Pixels.space(), CoordinateSpace::Pixels);
    }

    #[test]
    fn flag_rules() {
        let table: &[(&[&str], Result<(), &str>)] = &[
            (&["--text", "x"], Ok(())),
            (&["--text", "x", "--mode", "guide"], Ok(())),
            (&["--text", "x", "--live"], Ok(())),
            (&["--text", "x", "--mode", "background"], Ok(())),
            (&["--text", "x", "--mode", "background", "--live"], Ok(())),
            (
                &["--text", "x", "--mode", "guide", "--live"],
                Err("never acts"),
            ),
            (
                &["--text", "x", "--mode", "dry-run", "--live"],
                Err("contradicts"),
            ),
            (
                &["--text", "x", "--live", "--frames", "a.png"],
                Err("must never drive real input"),
            ),
            (&["--text", "x", "--frames", "a.png"], Ok(())),
            (
                &["--text", "x", "--overlay", "--capture", "cli"],
                Err("--capture sck"),
            ),
            (&["--text", "x", "--overlay"], Ok(())),
            (
                &["--text", "x", "--target-app", "Notes"],
                Err("--target-app"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--mode",
                    "background",
                    "--target-app",
                    "Notes",
                ],
                Ok(()),
            ),
            (
                &["--text", "x", "--fake-reply", "done \"x\""],
                Err("fake: provider"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--provider",
                    "fake:t",
                    "--fake-reply",
                    "done \"x\"",
                ],
                Ok(()),
            ),
            (
                &["--text", "x", "--live", "--provider", "fake:demo"],
                Err("--allow-fake-live"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--live",
                    "--provider",
                    "fake:t",
                    "--fake-reply",
                    "click 1 1",
                ],
                Err("the planner fake:t is a test double"),
            ),
            (
                &[
                    "--voice",
                    "--live",
                    "--stt",
                    "fake:open notes",
                    "--provider",
                    "anthropic:m",
                ],
                Err("the speech-to-text fake:open notes is a test double"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--live",
                    "--provider",
                    "fake:demo",
                    "--allow-fake-live",
                ],
                Ok(()),
            ),
            (&["--text", "x", "--provider", "fake:demo"], Ok(())),
        ];
        for (argv, want) in table {
            let got = check(argv);
            match (want, &got) {
                (Ok(()), Ok(_)) => {}
                (Err(needle), Err(msg)) => assert!(msg.contains(needle), "{argv:?}: {msg}"),
                _ => panic!("{argv:?}: got {got:?}, want {want:?}"),
            }
        }
    }

    #[test]
    fn live_needs_a_terminal_and_dry_runs_do_not() {
        let piped = Env {
            stdin_tty: false,
            ..TTY_MAC
        };
        let err = check_in(piped, &["--text", "x", "--live"]).unwrap_err();
        assert!(err.contains("interactive terminal"), "{err}");
        assert!(check_in(piped, &["--text", "x"]).is_ok());
        // --live と --frames の組み合わせは、端末かどうかにかかわらず、そのまま拒否される。
        let err = check_in(piped, &["--text", "x", "--live", "--frames", "a.png"]).unwrap_err();
        assert!(err.contains("--frames"), "{err}");
    }

    #[test]
    fn live_needs_stdout_on_the_terminal_for_its_prompts() {
        let redirected = Env {
            stdout_tty: false,
            ..TTY_MAC
        };
        let err = check_in(redirected, &["--text", "x", "--live"]).unwrap_err();
        assert!(err.contains("stdout"), "{err}");
        assert!(check_in(redirected, &["--text", "x"]).is_ok());
    }

    #[test]
    fn the_default_log_folder_is_per_user_and_never_the_current_folder() {
        let home = Path::new("/Users/me");
        assert_eq!(
            default_log_dir(true, Some(home), None),
            PathBuf::from("/Users/me/Library/Logs/vsa")
        );
        // XDG_STATE_HOME は、macOS 以外のシステムでだけ使う。
        assert_eq!(
            default_log_dir(true, Some(home), Some(Path::new("/x/state"))),
            PathBuf::from("/Users/me/Library/Logs/vsa")
        );
        let home = Path::new("/home/me");
        assert_eq!(
            default_log_dir(false, Some(home), Some(Path::new("/x/state"))),
            PathBuf::from("/x/state/vsa")
        );
        assert_eq!(
            default_log_dir(false, Some(home), None),
            PathBuf::from("/home/me/.local/state/vsa")
        );
        // 相対パスの XDG_STATE_HOME は無効なので、無視する。
        assert_eq!(
            default_log_dir(false, Some(home), Some(Path::new("rel"))),
            PathBuf::from("/home/me/.local/state/vsa")
        );
        assert_eq!(default_log_dir(false, None, None), PathBuf::from("runs"));
        assert_eq!(default_log_dir(true, None, None), PathBuf::from("runs"));
        assert_eq!(
            log_dir(Some(Path::new("mine"))),
            PathBuf::from("mine"),
            "--log-dir wins"
        );
    }

    #[test]
    fn capture_can_save_frames_and_replay_has_an_optional_folder() {
        let c = Cli::try_parse_from(["vsa", "capture", "--save", "out", "--seconds", "2"])
            .expect("parses");
        let Cmd::Capture(c) = c.command else {
            panic!("capture");
        };
        assert_eq!(c.save, Some(PathBuf::from("out")));
        let r = Cli::try_parse_from(["vsa", "replay"]).expect("parses");
        let Cmd::Replay(r) = r.command else {
            panic!("replay");
        };
        assert_eq!(r.log_dir, None);
        assert_eq!((r.last, r.json, r.detail), (10, false, false));
        let r = Cli::try_parse_from(["vsa", "replay", "x.jsonl", "--last", "3", "--json"])
            .expect("parses");
        let Cmd::Replay(r) = r.command else {
            panic!("replay");
        };
        assert_eq!((r.last, r.json), (3, true));
    }

    #[test]
    fn background_off_macos_is_a_clear_error_even_dry() {
        let linux = Env {
            macos: false,
            ..TTY_MAC
        };
        let err = check_in(
            linux,
            &[
                "--text",
                "x",
                "--mode",
                "background",
                "--frames",
                "a.png",
                "--target-app",
                "Notes",
            ],
        )
        .unwrap_err();
        assert!(
            err.contains("accessibility") && err.contains("--frames"),
            "{err}"
        );
        assert!(check_in(linux, &["--text", "x", "--frames", "a.png"]).is_ok());
    }

    #[test]
    fn input_source_rules() {
        assert_eq!(
            check(&["--text", "  open Safari "]),
            Ok(InputSource::Text("open Safari".into()))
        );
        assert!(check(&[]).unwrap_err().contains("nothing to do"));
        assert!(check(&["--text", "  "]).unwrap_err().contains("empty"));
        assert!(
            check(&["--text", "x", "--voice"])
                .unwrap_err()
                .contains("pick one")
        );
        assert!(check(&["--voice"]).unwrap_err().contains("--stt"));
        assert_eq!(
            check(&["--voice", "--stt", "fake:hi"]),
            Ok(InputSource::Microphone)
        );
        assert_eq!(
            check(&["--voice-file", "a.wav", "--stt", "fake:hi"]),
            Ok(InputSource::WavFile("a.wav".into()))
        );
    }

    #[test]
    fn key_env_pairs() {
        assert_eq!(
            parse_key_env("Anthropic=MY_KEY"),
            Ok(("anthropic".into(), "MY_KEY".into()))
        );
        assert_eq!(
            parse_key_env(" openai = OPENAI_2 "),
            Ok(("openai".into(), "OPENAI_2".into()))
        );
        for bad in [
            "anthropic",
            "=X",
            "anthropic=",
            "a=has space",
            "a=1ABC",
            "a=sk-123",
        ] {
            assert!(parse_key_env(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base_url_pairs() {
        assert_eq!(
            parse_base_url("Ollama=http://gpu-box:11434/v1"),
            Ok(("ollama".into(), "http://gpu-box:11434/v1".into()))
        );
        assert!(parse_base_url("openai-compatible=https://x.example/v1").is_ok());
        for bad in [
            "ollama",
            "=http://x",
            "ollama=",
            "ollama=gpu-box:11434",
            "ollama=ftp://x",
            "ollama=http://",
            "ollama=http://a b",
        ] {
            assert!(parse_base_url(bad).is_err(), "{bad}");
        }
    }
}
