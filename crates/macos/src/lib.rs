//! vsa-macos: macOS のプラットフォーム層(docs/design/macos.md を参照)。
//!
//! ディスプレイとカーソル、画面の grab(ScreenCaptureKit のワンショットスクリーンショット。
//! フォールバックは `/usr/sbin/screencapture`)、`CGEvent` による入力の post(システム全体、
//! または1つのプロセス宛て)、listen-only の入力 tap、マイク、アプリを開くこと、
//! `/usr/bin/say` による音声合成、権限チェックを扱う。
//!
//! このクレートはどの OS でもビルドできる。他の OS ではコンストラクタがエラーを返し、
//! クエリは何も返さない。プラットフォーム非依存の部分(キーコード、イベントの分類、
//! ピクセル変換、`open` の解決、音声のリサンプリングと再起動のルール、ホストターミナルの
//! 検出、オーバーレイの除外ルール、入力ソースの切り替えルール)は非公開モジュールに
//! あり、すべての OS でテストされる。
//!
//! アプリは pid と bundle identifier で識別する([`AppInfo::same_app`])。表示名は
//! 翻訳されるので、決して識別には使わない。
//!
//! 要件とスレッドの扱い:
//!
//! - macOS 14 以降。ScreenCaptureKit は通常どおりリンクするので、バイナリは
//!   macOS 12.3 より前では起動せず、[`ScreenshotGrabber`] には `SCScreenshotManager`
//!   (14)が必要になる。weak リンクはバイナリ側の仕事になる
//!   (`-Wl,-weak_framework,ScreenCaptureKit`)。
//! - エージェントが他のスレッドで動いている間、メインスレッドは [`run_main_queue`]
//!   (またはオーバーレイのループ)を実行していなければならない。キーボードレイアウトと
//!   入力ソースの呼び出しは、そこで実行されるため。
//! - プライバシーのプロンプトは「責任を持つ」アプリに出る。ターミナルから実行した
//!   場合はターミナル。別の方法(launchd や一部のエディタ)で起動した場合、素の
//!   バイナリには `NSMicrophoneUsageDescription` がなく、macOS は最初にマイクを使った
//!   時点でそのバイナリを kill する。その場合、バイナリに Info.plist を埋め込む必要がある。

// プラットフォーム非依存のヘルパー。非公開で、その場でテストする。ほとんどは
// macOS の実装からしか使わないので、それ以外では未使用に見える。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod classify;
mod cli_grab;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod dsp;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod exclusion;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod handoff;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ime;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod keycodes;
mod opener;
mod permits;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod pixels;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod restart;
mod speech;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod terminal;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod windows;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

#[cfg(target_os = "macos")]
use imp as platform;
#[cfg(not(target_os = "macos"))]
use stub as platform;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vsa_types::frame::DisplayGeometry;
use vsa_types::geometry::{GlobalPoint, Rect};

pub use cli_grab::CliGrabber;
pub use ime::take_restore_failure;
pub use opener::MacOpener;
pub use permits::{MissingPermission, PermissionKind, PermissionNeeds, missing_permissions};
pub use platform::{CgEventBackend, InputTap, MicSource, ScreenshotGrabber};
pub use speech::SpeechPresenter;

/// 投稿するすべてのものの `kCGEventSourceUserData` に書き込む。listen-only の tap が、
/// エージェントの入力とユーザーの入力を区別できるようにするため。
pub const AGENT_TAG: i64 = 0x05C7_D1FE;

/// 実行中のアプリケーション。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppInfo {
    pub pid: i32,
    /// 表示名(`localizedName`)。翻訳されるので、メッセージ用にだけ使う。
    pub name: String,
    /// `com.apple.Terminal` など。bundle を持たないプロセスでは `None`。
    pub bundle_id: Option<String>,
}

impl AppInfo {
    /// 同じアプリか。同じプロセス、または同じ bundle identifier(大文字小文字は
    /// 区別しない)。表示名は翻訳されるので、決して比べない。
    pub fn same_app(&self, other: &AppInfo) -> bool {
        self.pid == other.pid
            || terminal::same_bundle(self.bundle_id.as_deref(), other.bundle_id.as_deref())
    }
}

impl From<AppInfo> for vsa_types::AppRef {
    fn from(a: AppInfo) -> Self {
        vsa_types::AppRef {
            pid: a.pid,
            name: a.name,
            bundle_id: a.bundle_id,
        }
    }
}

/// [`ScreenshotGrabber`] に、次の grab の前に content filter を作り直させるハンドル。
/// clone が軽く、grabber がキャプチャスレッドに移った後も、どのスレッドからでも使える。
/// grabber は、自分たちの画面上のウィンドウ数が変わったときには、すでに作り直している。
/// ウィンドウを作成したり並べ替えたりして、その数に現れない変化があったときに、これを
/// 呼ぶ。
#[derive(Clone, Debug, Default)]
pub struct FilterInvalidator(Arc<AtomicBool>);

impl FilterInvalidator {
    pub fn invalidate(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// [`FilterInvalidator::invalidate`] のたびに、1回だけ true になる。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

/// [`ScreenshotGrabber`] と [`CliGrabber`] に、次の grab から別のディスプレイを撮らせる
/// ハンドル。clone が軽く、grabber がキャプチャスレッドに移った後も使える。
#[derive(Clone, Debug, Default)]
pub struct DisplaySwitch(Arc<Mutex<Option<DisplayGeometry>>>);

impl DisplaySwitch {
    pub fn set(&self, display: DisplayGeometry) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(display);
    }

    /// 頼まれたディスプレイ。1回だけ返す。
    pub(crate) fn take(&self) -> Option<DisplayGeometry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// [`ScreenshotGrabber`] が画像から除外するもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrabOptions {
    /// このプロセスのすべてのウィンドウ(オーバーレイ)を除外する。既定は true。
    pub exclude_own_process: bool,
    /// これらのアプリ(bundle identifier)も除外する。
    pub exclude_bundle_ids: Vec<String>,
    /// これらのプロセスのウィンドウも除外する(`vsa serve --protect-pid` のメニューバーのアプリ。
    /// エージェントの状態を出すそのアプリの表示を、モデルが読んで押そうとしないように)。
    pub exclude_pids: Vec<i32>,
    /// ポインタを画像に描く。既定は true。
    pub shows_cursor: bool,
}

impl Default for GrabOptions {
    fn default() -> Self {
        Self {
            exclude_own_process: true,
            exclude_bundle_ids: Vec::new(),
            exclude_pids: Vec::new(),
            shows_cursor: true,
        }
    }
}

/// このプロセスが持つプライバシー権限。`None` は、プロンプトを出さずには
/// システムが答えられない(またはチェックが使えない)ことを表す。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub screen_recording: bool,
    pub accessibility: bool,
    pub input_monitoring: Option<bool>,
    pub microphone: Option<bool>,
}

/// アクティブなディスプレイ(グローバルポイント)。メインディスプレイが先頭。
pub fn displays() -> Vec<DisplayGeometry> {
    platform::displays()
}

/// ポインタがあるディスプレイ。
pub fn display_under_cursor() -> Option<DisplayGeometry> {
    let p = cursor_position()?;
    let all = displays();
    windows::display_at(&all, p).cloned()
}

/// 操作するウィンドウがあるディスプレイ([`windows::working_display`])。ウィンドウの一覧を
/// 1回読むだけである。
pub fn working_display(pid: Option<i32>, skip_pids: &[i32]) -> Option<DisplayGeometry> {
    let all = displays();
    windows::working_display(&platform::on_screen_windows(), &all, pid, skip_pids).cloned()
}

/// 見えている、macOS の認証か Gatekeeper の画面([`windows::auth_prompt`])。
pub fn auth_prompt() -> Option<AppInfo> {
    windows::auth_prompt(&platform::on_screen_windows()).map(|(pid, name, bundle)| AppInfo {
        pid,
        name: name.to_owned(),
        bundle_id: Some(bundle.to_owned()),
    })
}

/// `display` を `width`x`height` に写した画像の中での、操作中のアプリのウィンドウと、その上に
/// 浮いているほかのアプリの小さなウィンドウ([`windows::working_area`])。
pub fn working_area(
    display: &DisplayGeometry,
    width: u32,
    height: u32,
    skip_pids: &[i32],
) -> Option<(Vec<Rect>, Vec<Rect>)> {
    let pid = frontmost_app_excluding(skip_pids)?.pid;
    let (app, floating) =
        windows::working_area(&platform::on_screen_windows(), display, pid, skip_pids)?;
    let (sx, sy) = (
        f64::from(width) / display.width_pt,
        f64::from(height) / display.height_pt,
    );
    let to_px = |(x, y, w, h): windows::Area| {
        let (x, y) = ((x - display.origin_x) * sx, (y - display.origin_y) * sy);
        Rect::new(
            x.floor() as i32,
            y.floor() as i32,
            (w * sx).ceil() as i32,
            (h * sy).ceil() as i32,
        )
    };
    Some((
        app.into_iter().map(to_px).collect(),
        floating.into_iter().map(to_px).collect(),
    ))
}

/// ポインタの位置(グローバルポイント)。
pub fn cursor_position() -> Option<GlobalPoint> {
    platform::cursor_position()
}

/// 最前面のアプリ。システムの答え(`NSWorkspace`)、なければ最前面の可視の通常
/// ウィンドウの所有者(完全に透明なウィンドウは数えない)。このプロセスは決して
/// 返さない。これは入力を誰が受け取るかについての事実なので、vsa を動かしている
/// ターミナルであることもある。ターミナルが最前面かどうかのチェックには、それが必要
/// である。既定の対象には [`default_target_app`] を使う。
pub fn frontmost_app() -> Option<AppInfo> {
    platform::frontmost_app()
}

/// 最前面のアプリの、モデルに見せる名前。表示名は翻訳される（日本語のシステムでは
/// Calendar が `カレンダー`）が、モデルは `open "Calendar"` のように英語の名前で開く。
/// そのため、bundle のファイル名が表示名と違えば `Calendar (カレンダー)` の形で両方を返し、
/// どちらの名前で開いても一致するようにする。
pub fn frontmost_app_label() -> Option<String> {
    platform::frontmost_app_label()
}

/// [`frontmost_app_label`] の組み立て。`file_stem` は bundle のファイル名から `.app` を
/// 除いたもの。表示名と（大文字小文字を除いて）同じか、空なら表示名だけにする。
pub fn app_label(name: &str, file_stem: Option<&str>) -> String {
    match file_stem.map(str::trim).filter(|s| !s.is_empty()) {
        Some(stem) if !stem.eq_ignore_ascii_case(name.trim()) => format!("{stem} ({name})"),
        _ => name.to_owned(),
    }
}

/// [`frontmost_app`]。ただし、これらの pid のアプリは飛ばす。飛ばされなければ
/// システムの最前面のアプリ、そうでなければ、飛ばされない最前面の可視の通常ウィンドウの
/// 所有者。
pub fn frontmost_app_excluding(skip_pids: &[i32]) -> Option<AppInfo> {
    platform::frontmost_app_excluding(skip_pids)
}

/// 対象が指定されなかったときに、Background モードが対象にすべきアプリ。vsa を
/// 動かしているターミナル([`host_terminal`])ではない、最前面のアプリ。そのため、
/// ターミナルで `vsa run --mode background ...` と入力しても、そのターミナルが対象に
/// なることはない。他に可視のウィンドウを持つアプリがなければ `None`。ホストターミナルが
/// 不明な場合(不明なターミナル、tmux、ssh)は [`frontmost_app`] と同じで、それが
/// ターミナルであることもある。その場合、呼び出し側はホストターミナルが対象になること
/// を拒否するか、`--target-app` を要求すべきである。
pub fn default_target_app() -> Option<AppInfo> {
    let skip: Vec<i32> = host_terminal().map(|t| t.pid).into_iter().collect();
    frontmost_app_excluding(&skip)
}

/// このプロセスを動かしているターミナルアプリ(bundle identifier で表す)。親プロセスの
/// うち最初の通常アプリ(「責任を持つ」アプリ)。なければ `__CFBundleIdentifier` が指す
/// 実行中のアプリ(LaunchServices が起動するすべてのアプリに設定し、シェルが継承する)。
/// それもなければ `TERM_PROGRAM` に対応する実行中のアプリ(`Apple_Terminal` ->
/// `com.apple.Terminal` など)。ssh 越し(`SSH_CONNECTION` が設定されている)では、
/// 親プロセスのチェーンだけを見る。どれも実行中のアプリを見つけられなかった場合
/// (別の場所で起動された tmux、不明なターミナル)は `None`。呼び出し側はこれを
/// 「判別できない」として扱い、決して「ターミナルではない」としてはならない。
pub fn host_terminal() -> Option<AppInfo> {
    platform::host_terminal()
}

/// この pid のアプリを最前面に出す。たとえば、確認プロンプトでターミナルに移る前に
/// ユーザーがいたアプリ。アプリに activate を依頼する。macOS 14 以降は、アクティブな
/// アプリでないプロセスからの依頼は無視されることがあるので、400 ms たっても効果が
/// なければ、`/usr/bin/open` を通じて LaunchServices に頼む。アプリが最前面に来たら
/// true を返す(最大約3秒ブロックするので、`spawn_blocking` から呼ぶこと)。
/// pid が存在しない、アプリがない、または前面に来なかった場合は false。
pub fn activate_app(pid: i32) -> bool {
    platform::activate_app(pid)
}

/// bundle identifier、次にローカライズされた名前、次に実行ファイル名の順で探した、
/// 実行中のアプリ(すべて大文字小文字は区別しない)。
pub fn find_app(name_or_bundle: &str) -> Option<AppInfo> {
    platform::find_app(name_or_bundle)
}

/// [`find_app`] と同じ方法で見つけた、実行中のアプリの bundle パス。
pub(crate) fn running_app_bundle(name_or_bundle: &str) -> Option<PathBuf> {
    platform::running_app_bundle(name_or_bundle)
}

/// 現在の権限の状態。問い合わせだけで、プロンプトは出さない。
pub fn permissions() -> Permissions {
    platform::permissions()
}

/// Screen Recording を要求する。すでに許可されていれば true。そうでなければ、システムは
/// このアプリ(またはそれが動いているターミナル)をシステム設定に一覧表示し、
/// プロンプトを1回出すことがある。許可は再起動後に有効になる。すぐに戻る。
pub fn request_screen_recording() -> bool {
    platform::request_screen_recording()
}

/// Accessibility を要求する(入力の post と、他のアプリの UI の読み取り)。すでに信頼
/// されていれば true。そうでなければ、システムがプロンプトを出し、アプリをシステム設定に
/// 一覧表示する。すぐに戻る。
pub fn request_accessibility() -> bool {
    platform::request_accessibility()
}

/// Input Monitoring を要求する(キルスイッチの裏にある listen-only の tap)。
/// すでに許可されていれば true。すぐに戻る。
pub fn request_input_monitoring() -> bool {
    platform::request_input_monitoring()
}

/// `needs` のうち不足している許可をすべて要求し(Screen Recording、Accessibility、
/// Input Monitoring。それぞれプロンプトを出すか、アプリをシステム設定に一覧表示する)、
/// まだ不足しているものをすべて返す。これにより、最初の live 実行で、1つずつ失敗せずに
/// まとめて名指しできる。拒否されたマイクは含めるが、未決定のものは含めない
/// (音声入力がそれを要求して、答えを待つため)。すぐに戻る。
pub fn request_missing(needs: &PermissionNeeds) -> Vec<MissingPermission> {
    let have = permissions();
    let missing = missing_permissions(&have, needs);
    for m in &missing {
        let _ = match m.kind {
            PermissionKind::ScreenRecording => request_screen_recording(),
            PermissionKind::Accessibility => request_accessibility(),
            PermissionKind::InputMonitoring => request_input_monitoring(),
            PermissionKind::Microphone => false,
        };
    }
    missing
}

/// マイクを要求する。答えが分かっている(すでに決定済み、またはユーザーが `wait` の
/// 間にプロンプトに答えた)場合は `Some(true)` / `Some(false)`。`wait` の後もプロンプトが
/// 開いたままの場合(`Duration::ZERO` を渡すと、表示するだけになる)、またはチェックが
/// 使えない場合は `None`。
pub fn request_microphone(wait: Duration) -> Option<bool> {
    platform::request_microphone(wait)
}

/// Secure Event Input がオンの間は true(パスワードフィールドやターミナルの Secure
/// Keyboard Entry がフォーカスを持っている)。この間、event tap はキーイベントを受け取れ
/// ず、Esc を2回押してもエージェントを止められないので、操作するモードは一時停止するか
/// 警告するべきである。
pub fn secure_input_active() -> bool {
    platform::secure_input_active()
}

/// `until()` が true を返すまでメインスレッドを動かし続ける。メインの run loop
/// (メインの dispatch queue を drain する)を短い時間ずつ回し、その合間に `until` を
/// 確認する。オーバーレイのループがメインスレッドで動いていないときは、非同期の処理を
/// ワーカースレッドに置いて、常にこれをメインスレッドで呼ぶ。
///
/// キーボードレイアウトのテーブルはここでメインスレッド上に作られ、ユーザーが
/// レイアウトを切り替えたときに作り直される。実行中のアプリの一覧も最新に保たれる。
/// これがないと、文字キーの入力は、古いレイアウトを使うのではなく、分かりやすい
/// エラーで失敗する。メインスレッド以外から呼ぶと、`until` を待つだけである。
pub fn run_main_queue(until: impl Fn() -> bool) {
    platform::run_main_queue(until);
}

/// 現在のキーボードレイアウトの文字テーブルを今すぐ作り、レイアウトの切り替えの監視を
/// 始める。起動時にメインスレッドから1回呼ぶ(レイアウト API はそこで実行しなければ
/// ならない。[`CgEventBackend`] を参照)。切り替え後の作り直しには、メインスレッドが
/// ループを回し続けている必要がある([`run_main_queue`] またはオーバーレイ)。メイン
/// スレッド以外では何もしない。
pub fn warm_keyboard_layout() {
    platform::warm_keyboard_layout();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_label_adds_the_bundle_name_only_when_it_differs() {
        assert_eq!(
            app_label("カレンダー", Some("Calendar")),
            "Calendar (カレンダー)"
        );
        assert_eq!(app_label("Safari", Some("Safari")), "Safari");
        assert_eq!(app_label("Finder", Some("finder")), "Finder");
        assert_eq!(app_label("メモ", None), "メモ");
        assert_eq!(app_label("メモ", Some("  ")), "メモ");
    }

    #[test]
    fn filter_invalidator_fires_once_per_invalidate() {
        let inv = FilterInvalidator::default();
        let shared = inv.clone();
        assert!(!inv.take());
        shared.invalidate();
        assert!(inv.take());
        assert!(!inv.take());
    }
}
