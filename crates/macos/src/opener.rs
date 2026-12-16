//! `open "name"`: resolve a spoken app or folder name to something on this
//! Mac and open it with `/usr/bin/open`, never through a shell.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use vsa_types::exec::AppOpener;

use vsa_types::text::is_hidden_or_control;

/// What a name resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    /// An application bundle (`.app`).
    App(PathBuf),
    /// A plain folder, shown in Finder.
    Folder(PathBuf),
    /// An http or https URL ([`vsa_types::url::check_web_url`]), opened in
    /// the default browser.
    Url(String),
}

/// Spoken folder names -> path under the home folder ("" = home itself), or
/// an absolute path.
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

/// Longest name we try to resolve.
const MAX_NAME_CHARS: usize = 200;

/// Where installed apps are searched, in order.
pub fn app_directories(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Utilities"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        home.join("Applications"),
    ]
}

/// Remove `.` and `..` components without touching the file system.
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

/// Resolve `name` against well-known folders, absolute or `~` paths (plain
/// folders only) and installed apps.
///
/// - `is_folder(path)`: an existing plain folder (not a package).
/// - `list(dir)`: entry names of a directory (empty when unreadable).
pub fn resolve(
    name: &str,
    home: &Path,
    is_folder: &dyn Fn(&Path) -> bool,
    list: &dyn Fn(&Path) -> Vec<String>,
) -> Option<OpenTarget> {
    if vsa_types::url::looks_like_url(name) {
        // Exactly as written: a URL with surrounding spaces is refused.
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
    let want = if low.ends_with(".app") {
        low
    } else {
        format!("{low}.app")
    };
    for dir in app_directories(home) {
        if let Some(hit) = list(&dir).into_iter().find(|e| e.to_lowercase() == want) {
            return Some(OpenTarget::App(dir.join(hit)));
        }
    }
    None
}

/// Arguments for `/usr/bin/open`. `-g` keeps the frontmost app in front.
/// Folders always open in Finder, never in the folder's default handler.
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
        // One argument, never through a shell; it starts with "http", so
        // `open` cannot read it as an option.
        OpenTarget::Url(url) => args.push(url.into()),
    }
    args
}

const OPEN_BIN: &str = "/usr/bin/open";
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// [`AppOpener`] over `/usr/bin/open`. Names resolve against installed apps
/// and home folders, then running apps (by name or bundle id).
#[derive(Clone, Debug, Default)]
pub struct MacOpener;

impl MacOpener {
    pub fn new() -> Self {
        Self
    }

    /// Resolve without opening anything.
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

/// Folders that Finder shows as one item (apps, bundles) are not folders.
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
        // Missing well-known folder: no fallback to anything else.
        assert_eq!(r("music"), None);
        // Absolute paths must be folders.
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
        // The real opener refuses them before any process starts, also
        // when it only checks (a dry run).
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
