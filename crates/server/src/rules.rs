//! 利用者の決まりごと(`rules.txt`)。
//!
//! 状態のフォルダーに置く、1行に1つの文のファイル(「メールは Spark を使う」など)。サーバーは
//! 読むだけで、作らない。指示のたびに読むので、書き換えれば次の指示から効く。

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const RULES_FILE: &str = "rules.txt";
/// 渡す行の数。
pub const MAX_RULES: usize = 30;
/// 1行の文字数。超えた行は渡さない。途中で切ると、文末の「〜しない」が落ちて、逆の意味になる。
pub const MAX_RULE_CHARS: usize = 200;
/// 読む大きさの上限。これより後ろは読まない。
const MAX_BYTES: u64 = 64 * 1024;

/// 読むのを待つ時間。応答しないディスクのために、指示を止めない。
const READ_WAIT: Duration = Duration::from_millis(500);

/// [`load`] を、ほかの処理を止めずに行う。[`READ_WAIT`] で読めなければ、決まりごとなしで進む。
pub async fn read(dir: Option<PathBuf>) -> Vec<String> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let reading = tokio::task::spawn_blocking(move || load(&dir));
    match tokio::time::timeout(READ_WAIT, reading).await {
        Ok(Ok(rules)) => rules,
        _ => Vec::new(),
    }
}

/// `dir` の決まりごと。ふつうのファイルでない、または読めなければ空(指示は止めない)。
fn load(dir: &Path) -> Vec<String> {
    let path = dir.join(RULES_FILE);
    // 名前つきパイプは、開くだけで止まる。
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|f| f.take(MAX_BYTES).read_to_end(&mut bytes));
    match read {
        Ok(_) => parse(&String::from_utf8_lossy(&bytes)),
        Err(_) => Vec::new(),
    }
}

/// 空の行と、`#` で始まる行(メモ)は除く。行頭の `- ` と `・` は外す。
fn parse(text: &str) -> Vec<String> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            l.strip_prefix("- ")
                .or_else(|| l.strip_prefix('・'))
                .unwrap_or(l)
                .trim()
        })
        .filter(|l| !l.is_empty() && l.chars().count() <= MAX_RULE_CHARS)
        .take(MAX_RULES)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::temp_dir;

    #[test]
    fn a_line_is_a_rule_and_memos_and_blank_lines_are_not() {
        assert_eq!(
            parse(
                "\u{feff}# メモ\n\n- メールは Spark を使う\r\n・返事は短く\n  仕事の予定は「dele」に入れる \n"
            ),
            [
                "メールは Spark を使う",
                "返事は短く",
                "仕事の予定は「dele」に入れる"
            ]
        );
    }

    #[test]
    fn rules_are_limited_in_number_and_length() {
        let many = "あ\n".repeat(MAX_RULES + 5);
        assert_eq!(parse(&many).len(), MAX_RULES);
        let long = "あ".repeat(MAX_RULE_CHARS + 1);
        assert_eq!(parse(&format!("{long}\n返事は短く")), ["返事は短く"]);
        assert_eq!(parse(&long[..long.len() - "あ".len()]).len(), 1);
    }

    #[test]
    fn a_missing_file_gives_no_rules_and_an_edit_is_seen_by_the_next_read() {
        let dir = temp_dir("rules");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir).is_empty());
        std::fs::write(dir.join(RULES_FILE), "ブラウザは Arc\n").unwrap();
        assert_eq!(load(&dir), ["ブラウザは Arc"]);
        std::fs::write(dir.join(RULES_FILE), "ブラウザは Chrome\n").unwrap();
        assert_eq!(load(&dir), ["ブラウザは Chrome"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn something_that_is_not_a_file_gives_no_rules_and_does_not_block() {
        let dir = temp_dir("rules-fifo");
        std::fs::create_dir_all(&dir).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(dir.join(RULES_FILE))
            .status()
            .expect("mkfifo");
        assert!(made.success());
        let t = std::time::Instant::now();
        assert!(read(Some(dir.clone())).await.is_empty());
        assert!(t.elapsed() < READ_WAIT, "{:?}", t.elapsed());
        assert!(read(None).await.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
