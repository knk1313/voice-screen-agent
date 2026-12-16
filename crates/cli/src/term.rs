//! 端末: ユーザーが読むものすべてのための1つの printer、モデル・アプリ・文字起こし・
//! コマンドから来るテキストのための共有のサニタイザー、そしてすべてのプロンプトが
//! 共有する stdin のリーダー1つ。
//!
//! 信頼できないテキストは、そのまま端末に出ない。制御文字(つまりすべてのエスケープ
//! シーケンス)と、不可視のフォーマット文字(bidi の上書き、ゼロ幅)は、ワークスペース
//! で唯一のサニタイザー `vsa_types::text::escape_hidden` によって `\u{..}` として
//! 表示される。モデルは、画面を消去したり、タイトルを設定したり、クリップボードに
//! 書き込んだり、プロンプトの見た目を変えたりできない。
//!
//! 端末がなくなった(SIGHUP)とき、または stdout が閉じたパイプのときでも、ここで
//! panic するものはない。すべての書き込みは、そのエラーを無視する([`outln!`]、
//! [`errln!`])。

use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

use tokio::sync::{Mutex, mpsc};
use vsa_types::SessionClock;
use vsa_types::text::escape_hidden;

/// `println!` と同じだが、stdout が閉じていても panic せず、無視する。
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

/// `eprintln!` と同じだが、stderr が閉じていても panic せず、無視する。
macro_rules! errln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

pub(crate) use {errln, outln};

/// プロンプトを表示してから行を受け付け始めるまでの待ち時間: その間に端末に届いた
/// もの(プロンプトの直前に送ったキーで、まだ届く途中のもの)は捨てる。これより
/// 速く答えられる人はいない。
pub const ASK_SETTLE: Duration = Duration::from_millis(300);
/// プロンプトが開いていない間に溜める行の数。それを超えた分は捨てる。
const QUEUED_LINES: usize = 4;

/// 信頼できないテキストを、端末の1行として安全にしたもの: すべての制御文字(改行を
/// 含む)と、すべての不可視のフォーマット文字は、見える `\u{..}` のエスケープに
/// なる。
pub fn shown(text: &str) -> String {
    escape_hidden(text)
}

/// セッションの秒数を前に付けて行を出力する。すべての行は、出力の直前にもう一度
/// サニタイズする。そのため、[`shown`] を通し損ねた値でも、エスケープシーケンスを
/// 持ち込めない(行と行の間の改行だけは、こちらのもの)。
#[derive(Clone, Copy, Debug)]
pub struct Printer {
    clock: SessionClock,
}

impl Printer {
    pub fn new(clock: SessionClock) -> Self {
        Self { clock }
    }

    /// stdout に1行(または複数行。それぞれにスタンプを付ける)。
    pub fn line(&self, text: &str) {
        let t = self.clock.now();
        let mut out = std::io::stdout().lock();
        for l in text.split('\n') {
            // 閉じた stdout で、エージェントを落としてはならない。
            let _ = writeln!(out, "{}", stamp(t, &shown(l)));
        }
        let _ = out.flush();
    }

    /// スタンプなしの行(表)。同じようにサニタイズする。
    pub fn block(&self, text: &str) {
        let mut out = std::io::stdout().lock();
        for l in text.split('\n') {
            let _ = writeln!(out, "{}", shown(l));
        }
        let _ = out.flush();
    }

    /// 改行なしの質問。すぐに表示されるよう flush する。
    pub fn prompt(&self, text: &str) {
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{}", stamp(self.clock.now(), &shown(text)));
        let _ = out.flush();
    }
}

/// `[  1.234] text`
pub fn stamp(t: f64, text: &str) -> String {
    format!("[{t:>7.3}] {text}")
}

/// 標準入力が端末のとき true(パイプやファイルではない)。
pub fn stdin_is_terminal() -> bool {
    std::io::stdin().is_terminal()
}

/// 標準出力が端末のとき true。
pub fn stdout_is_terminal() -> bool {
    std::io::stdout().is_terminal()
}

/// `TCIFLUSH`: 受信したが読んでいないデータを捨てる。
#[cfg(target_os = "linux")]
const TCIFLUSH: std::ffi::c_int = 0;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const TCIFLUSH: std::ffi::c_int = 1;

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
unsafe extern "C" {
    fn tcflush(fd: std::ffi::c_int, action: std::ffi::c_int) -> std::ffi::c_int;
}

/// 端末に入力されて、まだ読まれていないものをすべて捨てる。これにより、プロンプトに
/// 答えられるのは、プロンプトが現れたあとに入力されたものだけになる(紛れ込んだ
/// `y` や、エージェントがこの端末に入力した `y` は消える)。
pub fn discard_pending_input() {
    if !stdin_is_terminal() {
        return;
    }
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // SAFETY: tcflush は2つの整数の引数を読むだけである。fd 0 は stdin で、上で
        // 端末であることを確認済み。TCIFLUSH はこのプラットフォームの定数である。失敗は
        // 戻り値で報告されるが、無視する(何も捨てられなかっただけのため)。
        let _ = unsafe { tcflush(0, TCIFLUSH) };
    }
}

/// 標準入力のリーダーは、これ1つだけ。スレッドが行を読んでキューに入れ、プロンプト
/// は毎回、先にそれ以前のキューを捨ててから、次の行を待つ。タイムアウトしたプロンプト
/// が、次のプロンプトへの回答を食べてしまう読み取りを残すことはない。
pub struct StdinLines {
    rx: Mutex<mpsc::Receiver<String>>,
}

impl StdinLines {
    /// リーダーのスレッドを起動する。入力の終端で終わる。スレッドは detach されている
    /// ので、待ち続けている読み取りが、終了を遅らせることはない。
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel(QUEUED_LINES);
        let spawned = std::thread::Builder::new()
            .name("vsa-stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut lock = stdin.lock();
                loop {
                    let mut line = String::new();
                    match lock.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        // プロンプトが開いていない間に入力された行は、数行しか保持しない。
                        // どのプロンプトもどのみち捨てるため。
                        Ok(_) => match tx.try_send(line) {
                            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                        },
                    }
                }
            });
        // スレッドがなければ、どのプロンプトもタイムアウトし、それは「no」として扱われる。
        drop(spawned);
        Self { rx: Mutex::new(rx) }
    }

    /// stdin の代わりに、返された sender から行を受け取るリーダー(テスト用)。
    #[cfg(test)]
    pub fn from_channel() -> (mpsc::Sender<String>, Self) {
        let (tx, rx) = mpsc::channel(QUEUED_LINES);
        (tx, Self { rx: Mutex::new(rx) })
    }

    /// 保留中の入力を捨て、`prompt` を表示し、[`ASK_SETTLE`] 待ち、もう一度捨てて、
    /// `timeout` 以内に入力された次の行を返す(`None`: 回答なし、または入力が閉じた)。
    pub async fn ask(&self, printer: &Printer, prompt: &str, timeout: Duration) -> Option<String> {
        let mut rx = self.rx.lock().await;
        drain(&mut rx);
        printer.prompt(prompt);
        // プロンプトの直前に送ったキーは、数ミリ秒あとに tty に届く。それを回答として
        // 数えてはならない。
        tokio::time::sleep(ASK_SETTLE).await;
        drain(&mut rx);
        let answer = tokio::time::timeout(timeout, rx.recv())
            .await
            .ok()
            .flatten();
        if answer.is_none() {
            // プロンプトの行を終える。
            printer.block("");
        }
        answer
    }
}

/// 読まれていない端末の入力と、キューにあるすべての行を捨てる。
fn drain(rx: &mut mpsc::Receiver<String>) {
    discard_pending_input();
    while rx.try_recv().is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_format_characters_are_shown_escaped() {
        assert_eq!(
            shown("a\u{1b}]0;owned\u{7}\u{1b}[2Jb"),
            "a\\u{1b}]0;owned\\u{7}\\u{1b}[2Jb"
        );
        assert_eq!(shown("x\u{9b}31m"), "x\\u{9b}31m");
        assert_eq!(
            shown("Send\u{202e}exe\u{200b}"),
            "Send\\u{202e}exe\\u{200b}"
        );
        assert_eq!(shown("two\nlines\r"), "two\\u{a}lines\\u{d}");
        assert_eq!(shown("café 日本 \"q\" \\n"), "café 日本 \"q\" \\n");
        for s in ["\u{1b}c", "\u{7f}", "\u{85}", "\u{2028}"] {
            assert!(!shown(s).chars().any(vsa_types::text::is_hidden_or_control));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_ignores_lines_that_arrive_before_or_just_after_it() {
        let (tx, lines) = StdinLines::from_channel();
        let printer = Printer::new(SessionClock::new());
        let _ = tx.send("y\n".to_owned()).await;
        let late = tx.clone();
        tokio::spawn(async move {
            // プロンプトを表示した時点で、まだ届く途中にある。
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = late.send("y\n".to_owned()).await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = late.send("n\n".to_owned()).await;
        });
        let answer = lines.ask(&printer, "ok? ", Duration::from_secs(5)).await;
        assert_eq!(answer.as_deref(), Some("n\n"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_is_none_after_the_timeout() {
        let (_tx, lines) = StdinLines::from_channel();
        let printer = Printer::new(SessionClock::new());
        assert_eq!(
            lines.ask(&printer, "? ", Duration::from_secs(1)).await,
            None
        );
    }

    #[test]
    fn stamps() {
        assert_eq!(stamp(1.5, "x"), "[  1.500] x");
    }

    #[test]
    fn tty_helpers_do_not_fail_without_a_terminal() {
        // テストランナーのもとでは、stdin は通常、端末ではない: flush するものはなく、
        // エラーにもならない。
        let _ = stdin_is_terminal();
        discard_pending_input();
    }
}
