//! 状態のフォルダーと `server.json`。
//!
//! フォルダーは、macOS では `~/Library/Application Support/voice-screen-agent`、ほかでは
//! `$XDG_STATE_HOME/voice-screen-agent`(絶対パスのとき)か `~/.local/state/voice-screen-agent`、
//! または `--state-dir`。所有者だけが開ける(0700)ように作る。中のファイルは所有者だけが
//! 読める(0600)ように、同じフォルダーの一時ファイルに書いてから名前を変える。そのため、
//! 読む側が書きかけを見ることはなく、最初のバイトから権限が正しい。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};

/// 動いているサーバーが自分を書き出すファイル。
pub const SERVER_FILE: &str = "server.json";
/// `server.json` の形式の版。
pub const SERVER_FILE_VERSION: u64 = 1;

/// 既定の状態のフォルダー。使えるホームフォルダーがなければ `None`。
pub fn default_state_dir(
    macos: bool,
    home: Option<&Path>,
    xdg_state: Option<&Path>,
) -> Option<PathBuf> {
    let home = home.filter(|h| h.is_absolute());
    if macos {
        return home.map(|h| {
            h.join("Library")
                .join("Application Support")
                .join("voice-screen-agent")
        });
    }
    if let Some(state) = xdg_state.filter(|p| p.is_absolute()) {
        return Some(state.join("voice-screen-agent"));
    }
    home.map(|h| h.join(".local").join("state").join("voice-screen-agent"))
}

/// `given`、なければこのプロセスの [`default_state_dir`]。
pub fn state_dir(given: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = given {
        return Some(dir.to_path_buf());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    default_state_dir(cfg!(target_os = "macos"), home.as_deref(), xdg.as_deref())
}

/// フォルダー(と親)を作り、そのフォルダー自身を所有者だけが開けるようにする。
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// ほかの書き手と重ならない一時ファイルの名前。
fn temp_name(name: &str) -> String {
    let mut salt = [0u8; 6];
    let salt = match getrandom::fill(&mut salt) {
        Ok(()) => salt.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        Err(_) => format!(
            "{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ),
    };
    format!(".{name}.{}.{salt}.tmp", std::process::id())
}

/// `data` を `dir/name` に、所有者だけが読める形(0600)で、まとめて書く。
/// フォルダーはあること([`ensure_dir`])。
pub fn write_private(dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    let tmp = dir.join(temp_name(name));
    let result = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        // umask は 0600 を広げないが、作成時のモードを狭めうる。念のため設定し直す。
        set_mode(&tmp, 0o600)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, dir.join(name))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// `server.json` の中身。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub port: u16,
    pub pid: u32,
    pub started_at: String,
}

impl ServerInfo {
    pub fn json(&self) -> Value {
        json!({
            "version": SERVER_FILE_VERSION,
            "port": self.port,
            "pid": self.pid,
            "started_at": self.started_at,
        })
    }

    pub fn parse(text: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(text).ok()?;
        Some(Self {
            port: u16::try_from(v.get("port")?.as_u64()?).ok()?,
            pid: u32::try_from(v.get("pid")?.as_u64()?).ok()?,
            started_at: v.get("started_at")?.as_str()?.to_owned(),
        })
    }
}

/// `dir` の `server.json`。なければ、または形が違えば `None`。
pub fn read_server_file(dir: &Path) -> Option<ServerInfo> {
    let text = fs::read_to_string(dir.join(SERVER_FILE)).ok()?;
    ServerInfo::parse(&text)
}

/// 作るときに `server.json` を書き、捨てるときに消す(まだこのプロセスを指していれば)。
#[derive(Debug)]
pub struct ServerFile {
    dir: PathBuf,
    pid: u32,
}

impl ServerFile {
    pub fn write(dir: &Path, info: &ServerInfo) -> io::Result<Self> {
        write_private(dir, SERVER_FILE, info.json().to_string().as_bytes())?;
        Ok(Self {
            dir: dir.to_path_buf(),
            pid: info.pid,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(SERVER_FILE)
    }

    /// いますぐファイルを消す(捨てるときも消す)。
    pub fn remove(&self) {
        if read_server_file(&self.dir).is_none_or(|i| i.pid == self.pid) {
            let _ = fs::remove_file(self.path());
        }
    }
}

impl Drop for ServerFile {
    fn drop(&mut self) {
        self.remove();
    }
}

/// `t` を秒までの UTC の RFC 3339 の時刻にする(`2026-12-16T03:00:00Z`)。
pub fn rfc3339_utc(t: SystemTime) -> String {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let days = i64::try_from(secs / 86_400).unwrap_or_default();
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// いまの時刻を [`rfc3339_utc`] の形で。
pub fn now_rfc3339() -> String {
    rfc3339_utc(SystemTime::now())
}

/// 1970-01-01 からの日数を先発グレゴリオ暦の日付にする(H. Hinnant のアルゴリズム)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use super::*;

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vsa-server-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[cfg(unix)]
    pub(crate) fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn default_dirs_per_system() {
        let home = Path::new("/Users/u");
        assert_eq!(
            default_state_dir(true, Some(home), Some(Path::new("/x"))),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/voice-screen-agent"
            ))
        );
        assert_eq!(
            default_state_dir(false, Some(home), Some(Path::new("/state"))),
            Some(PathBuf::from("/state/voice-screen-agent"))
        );
        assert_eq!(
            default_state_dir(false, Some(home), Some(Path::new("rel"))),
            Some(PathBuf::from("/Users/u/.local/state/voice-screen-agent"))
        );
        assert_eq!(default_state_dir(false, None, None), None);
        assert_eq!(default_state_dir(true, Some(Path::new("rel")), None), None);
        assert_eq!(
            state_dir(Some(Path::new("/given"))),
            Some(PathBuf::from("/given"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_is_owner_only_and_files_are_0600_without_temp_files_left() {
        let dir = temp_dir("private").join("nested");
        ensure_dir(&dir).expect("dir");
        assert_eq!(mode(&dir), 0o700);
        write_private(&dir, "f", b"one").expect("write");
        assert_eq!(mode(&dir.join("f")), 0o600);
        // 置き換えても権限は保たれ、中身は欠けない。
        write_private(&dir, "f", b"two").expect("write");
        assert_eq!(fs::read(dir.join("f")).expect("read"), b"two");
        assert_eq!(mode(&dir.join("f")), 0o600);
        let names: Vec<_> = fs::read_dir(&dir)
            .expect("list")
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "no temp file left: {names:?}");
        let _ = fs::remove_dir_all(temp_dir("private"));
    }

    #[test]
    fn a_failed_write_leaves_no_temp_file() {
        let dir = temp_dir("failed-write");
        ensure_dir(&dir).expect("dir");
        // 書き先がフォルダーなので、名前の変更が失敗する。
        fs::create_dir_all(dir.join("taken").join("inner")).expect("mkdir");
        assert!(write_private(&dir, "taken", b"x").is_err());
        let count = fs::read_dir(&dir).expect("list").count();
        assert_eq!(count, 1, "only the folder that was in the way");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_file_round_trips_and_is_removed_on_drop() {
        let dir = temp_dir("server-file");
        ensure_dir(&dir).expect("dir");
        let info = ServerInfo {
            port: 47821,
            pid: std::process::id(),
            started_at: "2026-12-16T03:00:00Z".into(),
        };
        let file = ServerFile::write(&dir, &info).expect("write");
        #[cfg(unix)]
        assert_eq!(mode(&file.path()), 0o600);
        let text = fs::read_to_string(file.path()).expect("read");
        let v: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(v["version"], 1);
        assert_eq!(v["port"], 47821);
        assert_eq!(read_server_file(&dir), Some(info));
        drop(file);
        assert!(!dir.join(SERVER_FILE).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_server_file_of_another_process_is_left_alone() {
        let dir = temp_dir("other-server-file");
        ensure_dir(&dir).expect("dir");
        let mine = ServerInfo {
            port: 1,
            pid: std::process::id(),
            started_at: String::new(),
        };
        let file = ServerFile::write(&dir, &mine).expect("write");
        let other = ServerInfo {
            pid: mine.pid.wrapping_add(1),
            ..mine
        };
        write_private(&dir, SERVER_FILE, other.json().to_string().as_bytes()).expect("write");
        drop(file);
        assert_eq!(read_server_file(&dir), Some(other));
        assert_eq!(ServerInfo::parse("{\"port\": 70000, \"pid\": 1}"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn times_are_rfc3339_utc() {
        let t = SystemTime::UNIX_EPOCH;
        assert_eq!(rfc3339_utc(t), "1970-01-01T00:00:00Z");
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_390_000);
        assert_eq!(rfc3339_utc(t), "2026-12-16T03:00:00Z");
        let leap = SystemTime::UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(rfc3339_utc(leap), "2000-02-29T00:00:00Z");
    }
}
