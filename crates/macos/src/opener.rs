//! `open "name"`: 話されたアプリ名やフォルダ名をこの Mac 上のものに解決し、
//! `/usr/bin/open` で開く。シェルは決して通さない。

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use vsa_types::apps::Known;
use vsa_types::exec::AppOpener;

use vsa_types::text::is_hidden_or_control;

/// 名前が解決された先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    /// アプリケーション bundle(`.app`)。
    App(PathBuf),
    /// 普通のフォルダ。Finder で表示する。
    Folder(PathBuf),
    /// http または https の URL([`vsa_types::url::check_web_url`])。既定のブラウザで
    /// 開く。
    Url(String),
}

/// 話されたフォルダ名から、ホームフォルダ配下のパス("" はホームそのもの)、
/// または絶対パスへの対応。
const FOLDERS: &[(&str, &str)] = &[
    ("home", ""),
    ("home folder", ""),
    ("desktop", "Desktop"),
    ("documents", "Documents"),
    ("downloads", "Downloads"),
    ("pictures", "Pictures"),
    ("music", "Music"),
    ("movies", "Movies"),
    ("public", "Public"),
    ("applications", "/Applications"),
];

/// 解決を試みる名前の最大長。
const MAX_NAME_CHARS: usize = 200;

/// インストール済みのアプリを探す場所。順番に探す。
pub fn app_directories(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Utilities"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        home.join("Applications"),
    ]
}

/// ファイルシステムに触れずに `.` と `..` の要素を取り除く。
pub fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `name` を、よく知られたフォルダ、絶対パスまたは `~` のパス(普通のフォルダだけ)、
/// インストール済みのアプリに対して解決する。
///
/// - `is_folder(path)`: 既存の普通のフォルダ(パッケージではない)。
/// - `list(dir)`: ディレクトリのエントリ名(読めないときは空)。
pub fn resolve(
    name: &str,
    home: &Path,
    is_folder: &dyn Fn(&Path) -> bool,
    list: &dyn Fn(&Path) -> Vec<String>,
) -> Option<OpenTarget> {
    if vsa_types::url::looks_like_url(name) {
        // 書かれたとおりに扱う。前後に空白がある URL は拒否される。
        return (vsa_types::url::check_web_url(name).is_ok() && !name.starts_with('-'))
            .then(|| OpenTarget::Url(name.to_owned()));
    }
    let n = name.trim();
    if n.is_empty()
        || n.chars().count() > MAX_NAME_CHARS
        || n.chars().any(is_hidden_or_control)
        || n.starts_with('-')
    {
        return None;
    }
    if n.starts_with('/') || n == "~" || n.starts_with("~/") {
        let raw = match n.strip_prefix('~') {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(n),
        };
        let path = normalize_path(&raw);
        return is_folder(&path).then_some(OpenTarget::Folder(path));
    }
    let low = n.to_lowercase();
    if let Some((_, sub)) = FOLDERS.iter().find(|(k, _)| *k == low) {
        let path = if sub.starts_with('/') {
            PathBuf::from(sub)
        } else if sub.is_empty() {
            home.to_path_buf()
        } else {
            home.join(sub)
        };
        if is_folder(&path) {
            return Some(OpenTarget::Folder(path));
        }
    }
    if n.contains('/') {
        return None;
    }
    if let Some(app) = installed(&low, home, list) {
        return Some(app);
    }
    // 書かれた名前のアプリがなければ、別名（「Chrome」「クローム」）として引く。
    match vsa_types::apps::known(n)? {
        Known::App(real) => installed(&real.to_lowercase(), home, list),
        Known::Folder(real) if real.to_lowercase() != low => resolve(real, home, is_folder, list),
        Known::Folder(_) => None,
        Known::Site(url) => Some(OpenTarget::Url(url.to_owned())),
    }
}

/// 小文字の名前 `low` のアプリ。
fn installed(low: &str, home: &Path, list: &dyn Fn(&Path) -> Vec<String>) -> Option<OpenTarget> {
    let want = if low.ends_with(".app") {
        low.to_owned()
    } else {
        format!("{low}.app")
    };
    app_directories(home).into_iter().find_map(|dir| {
        let hit = list(&dir).into_iter().find(|e| e.to_lowercase() == want)?;
        Some(OpenTarget::App(dir.join(hit)))
    })
}

/// `/usr/bin/open` への引数。`-g` は最前面のアプリを最前面に保つ。
/// フォルダは常に Finder で開き、そのフォルダの既定のハンドラでは開かない。
pub fn open_args(target: &OpenTarget, activate: bool) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    if !activate {
        args.push("-g".into());
    }
    match target {
        OpenTarget::App(path) => {
            args.push("-a".into());
            args.push(path.as_os_str().to_owned());
        }
        OpenTarget::Folder(path) => {
            args.push("-a".into());
            args.push("Finder".into());
            args.push(path.as_os_str().to_owned());
        }
        // 引数は1つで、シェルは通さない。"http" で始まるので、`open` がオプションと
        // 読むことはない。
        OpenTarget::Url(url) => args.push(url.into()),
    }
    args
}

const OPEN_BIN: &str = "/usr/bin/open";
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// `/usr/bin/open` による [`AppOpener`]。名前は、インストール済みのアプリとホーム
/// フォルダ、次に実行中のアプリ(名前または bundle id)の順に解決する。
#[derive(Clone, Debug, Default)]
pub struct MacOpener;

impl MacOpener {
    pub fn new() -> Self {
        Self
    }

    /// 何も開かずに解決する。
    pub(crate) fn resolve(&self, name: &str) -> Option<OpenTarget> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let is_folder = |p: &Path| p.is_dir() && !is_package(p);
        let list = |d: &Path| -> Vec<String> {
            std::fs::read_dir(d)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter_map(|e| e.file_name().into_string().ok())
                        .collect()
                })
                .unwrap_or_default()
        };
        resolve(name, &home, &is_folder, &list).or_else(|| {
            if vsa_types::url::looks_like_url(name) {
                return None;
            }
            let n = name.trim();
            if n.is_empty()
                || n.contains('/')
                || n.starts_with('~')
                || n.starts_with('-')
                || n.chars().any(is_hidden_or_control)
            {
                return None;
            }
            crate::running_app_bundle(n).map(OpenTarget::App)
        })
    }
}

/// Finder が1つの項目として表示するフォルダ(アプリ、bundle)は、フォルダではない。
fn is_package(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "app" | "bundle" | "framework" | "plugin" | "kext" | "pkg" | "photoslibrary"
            )
        })
        .unwrap_or(false)
}

impl AppOpener for MacOpener {
    fn open(&self, name: &str, activate: bool, check_only: bool) -> Result<(), String> {
        let target = self
            .resolve(name)
            .ok_or_else(|| "open_not_found".to_owned())?;
        if check_only {
            return Ok(());
        }
        run_open(&open_args(&target, activate))
    }
}

fn run_open(args: &[OsString]) -> Result<(), String> {
    let mut child = Command::new(OPEN_BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "open_failed".to_owned())?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err("open_failed".to_owned()),
            Ok(None) if start.elapsed() >= OPEN_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("open_timeout".to_owned());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err("open_failed".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_fs() -> (
        PathBuf,
        impl Fn(&Path) -> bool,
        impl Fn(&Path) -> Vec<String>,
    ) {
        let home = PathBuf::from("/Users/u");
        let is_folder = |p: &Path| {
            [
                "/Users/u",
                "/Users/u/Desktop",
                "/Users/u/Downloads",
                "/Applications",
                "/tmp/x",
            ]
            .iter()
            .any(|f| Path::new(f) == p)
        };
        let list = |d: &Path| -> Vec<String> {
            match d.to_str() {
                Some("/Applications") => vec!["Safari.app".into(), "Visual Studio Code.app".into()],
                Some("/System/Applications") => vec!["Notes.app".into(), "Safari.app".into()],
                Some("/System/Applications/Utilities") => vec!["Terminal.app".into()],
                Some("/Users/u/Applications") => vec!["Mine.app".into()],
                _ => vec![],
            }
        };
        (home, is_folder, list)
    }

    #[test]
    fn resolves_apps_case_insensitively_in_order() {
        let (home, f, l) = fake_fs();
        let r = |n: &str| resolve(n, &home, &f, &l);
        assert_eq!(
            r("safari"),
            Some(OpenTarget::App("/Applications/Safari.app".into()))
        );
        assert_eq!(
            r("Notes"),
            Some(OpenTarget::App("/System/Applications/Notes.app".into()))
        );
        assert_eq!(
            r("terminal.app"),
            Some(OpenTarget::App(
                "/System/Applications/Utilities/Terminal.app".into()
            ))
        );
        assert_eq!(
            r("  visual studio code "),
            Some(OpenTarget::App(
                "/Applications/Visual Studio Code.app".into()
            ))
        );
        assert_eq!(
            r("mine"),
            Some(OpenTarget::App("/Users/u/Applications/Mine.app".into()))
        );
        assert_eq!(r("nope"), None);
    }

    #[test]
    fn resolves_spoken_aliases_after_the_name_as_written() {
        let home = PathBuf::from("/Users/u");
        let is_folder = |p: &Path| p == Path::new("/Users/u/Downloads");
        let list = |d: &Path| -> Vec<String> {
            match d.to_str() {
                Some("/Applications") => vec!["Google Chrome.app".into(), "Cursor.app".into()],
                Some("/System/Applications") => vec!["System Settings.app".into()],
                _ => vec![],
            }
        };
        let r = |n: &str| resolve(n, &home, &is_folder, &list);
        let app = |p: &str| Some(OpenTarget::App(PathBuf::from(p)));
        assert_eq!(r("Chrome"), app("/Applications/Google Chrome.app"));
        assert_eq!(r("クローム"), app("/Applications/Google Chrome.app"));
        assert_eq!(r("設定"), app("/System/Applications/System Settings.app"));
        assert_eq!(
            r("ダウンロード"),
            Some(OpenTarget::Folder("/Users/u/Downloads".into()))
        );
        assert_eq!(
            r("YouTube"),
            Some(OpenTarget::Url("https://www.youtube.com/".into()))
        );
        // 表にあっても、入っていないアプリは見つからない。
        assert_eq!(r("Slack"), None);
        assert_eq!(r("書類"), None);
        // 書かれた名前どおりのアプリを、別名より先に使う。
        let own = |d: &Path| -> Vec<String> {
            match d.to_str() {
                Some("/Applications") => vec!["Google Chrome.app".into(), "Chrome.app".into()],
                _ => vec![],
            }
        };
        assert_eq!(
            resolve("Chrome", &home, &is_folder, &own),
            app("/Applications/Chrome.app")
        );
    }

    #[test]
    fn resolves_folders() {
        let (home, f, l) = fake_fs();
        let r = |n: &str| resolve(n, &home, &f, &l);
        assert_eq!(
            r("Downloads"),
            Some(OpenTarget::Folder("/Users/u/Downloads".into()))
        );
        assert_eq!(r("home"), Some(OpenTarget::Folder("/Users/u".into())));
        assert_eq!(r("~"), Some(OpenTarget::Folder("/Users/u".into())));
        assert_eq!(
            r("~/Desktop/"),
            Some(OpenTarget::Folder("/Users/u/Desktop".into()))
        );
        assert_eq!(
            r("applications"),
            Some(OpenTarget::Folder("/Applications".into()))
        );
        assert_eq!(
            r("/tmp/./y/../x"),
            Some(OpenTarget::Folder("/tmp/x".into()))
        );
        // よく知られたフォルダが存在しない。他のものへのフォールバックはしない。
        assert_eq!(r("music"), None);
        // 絶対パスは、フォルダでなければならない。
        assert_eq!(r("/Applications/Safari.app"), None);
    }

    #[test]
    fn refuses_odd_names() {
        let (home, f, l) = fake_fs();
        let r = |n: &str| resolve(n, &home, &f, &l);
        assert_eq!(r(""), None);
        assert_eq!(r("   "), None);
        assert_eq!(r("Safari\0"), None);
        assert_eq!(r("Saf\nari"), None);
        assert_eq!(r("foo/Safari"), None);
        assert_eq!(r(&"a".repeat(201)), None);
    }

    #[test]
    fn hidden_characters_and_options_never_resolve() {
        let (home, f, l) = fake_fs();
        let r = |n: &str| resolve(n, &home, &f, &l);
        assert_eq!(r("Saf\u{202E}ari"), None);
        assert_eq!(r("Safari\u{200B}"), None);
        assert_eq!(r("\u{1b}[2JSafari"), None);
        assert_eq!(r("-a"), None);
        assert_eq!(r("--help"), None);
    }

    #[test]
    fn builds_open_arguments_without_a_shell() {
        let app = OpenTarget::App("/Applications/Safari.app".into());
        assert_eq!(
            open_args(&app, true),
            vec![OsString::from("-a"), "/Applications/Safari.app".into()]
        );
        assert_eq!(
            open_args(&app, false),
            vec![
                OsString::from("-g"),
                "-a".into(),
                "/Applications/Safari.app".into()
            ]
        );
        let dir = OpenTarget::Folder("/Users/u/My Stuff; rm -rf".into());
        assert_eq!(
            open_args(&dir, false),
            vec![
                OsString::from("-g"),
                "-a".into(),
                "Finder".into(),
                "/Users/u/My Stuff; rm -rf".into()
            ]
        );
    }

    #[test]
    fn web_urls_open_as_one_argument_and_other_schemes_never() {
        let (home, is_folder, list) = fake_fs();
        let url = "https://calendar.google.com/calendar/render?action=TEMPLATE&text=Lunch";
        let target = resolve(url, &home, &is_folder, &list);
        assert_eq!(target, Some(OpenTarget::Url(url.to_owned())));
        let Some(target) = target else {
            panic!("url");
        };
        assert_eq!(open_args(&target, true), vec![OsString::from(url)]);
        assert_eq!(
            open_args(&target, false),
            vec![OsString::from("-g"), OsString::from(url)]
        );
        for bad in [
            "file:///Applications/Calculator.app",
            "javascript:alert(1)",
            "x-apple.systempreferences:com.apple.preference.security",
            "https://exa mple.com",
            " https://example.com",
            "https://example.com/\u{1b}",
            "-https://example.com",
        ] {
            assert_eq!(resolve(bad, &home, &is_folder, &list), None, "{bad}");
        }
        // 本物の opener は、プロセスを起動する前に、これらを拒否する。確認だけを行う
        // 場合(dry run)でも同じ。
        assert!(MacOpener::new().open("file:///tmp", true, true).is_err());
        assert!(MacOpener::new().open(url, true, true).is_ok());
    }

    #[test]
    fn packages_are_not_folders() {
        assert!(is_package(Path::new("/Applications/Safari.app")));
        assert!(!is_package(Path::new("/Users/u/Desktop")));
    }

    #[test]
    fn normalizes_lexically() {
        assert_eq!(
            normalize_path(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(normalize_path(Path::new("/../a")), PathBuf::from("/a"));
    }
}
