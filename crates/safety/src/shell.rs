//! typed テキストをシェルとして読む。コマンド位置にある危険なコマンドは hard deny、
//! 「言及」にすぎないものは確認だけにする。照合の前に、よくある難読化を元に戻す
//! 正規化も行う。
//!
//! これはリストであり、リストには漏れがある。構造的な防御は、ゲートの端末ルール
//! (端末に届く入力は確認または拒否する)であり、このモジュールはそれ以外の場所で
//! 明らかなケースを捕まえる。

use std::sync::LazyLock;

use regex::bytes::Regex;
use vsa_types::Assessment;

use crate::rules::backend;

/// シェルのコマンド語が始まりうる位置: テキストまたは行の先頭、`;`、`&`、`|`、`(`、
/// `{`、`!` の後。次の語をコマンドとして実行するラッパー(`sudo`、`env`、`exec`、
/// `then` など)や `NAME=value` の代入が前にあってもよい。危険な語は、ここにあるとき
/// だけ hard deny とする。そのため、コマンドに言及しただけの文章("what does rm -rf
/// do?")は、deny ではなく確認の対象になる。バッククォートは対象にしない。文章中では
/// コードを示すためである(``use `dd if=` ``)。
const CMD_POS: &str = r"(?:^|[;&|(){!\n])\s*(?:(?:sudo|doas|env|exec|nohup|time|command|builtin|nice|then|do|else|xargs)\s+(?:-[^\s;&|]*\s+)*)*(?:[A-Za-z_][A-Za-z0-9_]*=[^\s;&|]*\s+)*";

/// コマンド位置にあるとき deny する、危険なコマンド。
const ANCHORED: &[&str] = &[
    // 再帰フラグの付いた rm(自分のファイルなら -f は不要)。
    r"\brm\s+(?:[^\s;&|]+\s+)*?(?:-[A-Za-z]*[rR][A-Za-z]*|--recursive|--no-preserve-root)(?:\s|$|[;&|])",
    r"\b(?:sudo|doas)\b",
    r"\bmkfs(?:\.\w+)?\s+[^\s;&|]",
    r"\bdd\s+(?:[^\s;&|]+\s+)*?(?:if|of)=",
    // フォークボム。
    r":\(\)\s*\{",
    // ダウンロードしたものを、パイプを何段か経由してインタプリタに渡す。
    r"\b(?:curl|wget)\b[^\n;&]*\|\s*(?:[^\s;&|]*/)?(?:env\s+(?:-[^\s;&|]*\s+)*)?(?:sudo\s+)?(?:(?:ba|z|da|k|c|tc|fi)?sh|python[0-9.]*|perl|ruby|node|osascript)\b",
    r"\beval\b[^\n;]*\b(?:curl|wget)\b",
    r"\bnewfs_\w*",
    r"\bdiskutil\s+(?:[^\s;&|]+\s+)*?[^\s;&|]*(?:[eE]rase|[dD]elete|[rR]eformat|[pP]artition)",
    r"\bcsrutil\s+(?:[^\s;&|]+\s+)*?disable\b",
    r"\bspctl\s+(?:[^\s;&|]+\s+)*?--(?:master|global)-disable\b",
    // ホームフォルダまたはルートへの再帰的な権限変更、またはモード 0 への変更。
    r"\bch(?:mod|own|grp)\s+(?:[^\s;&|]+\s+)*?-[A-Za-z]*R[A-Za-z]*\s+(?:[^\s;&|]+\s+)*?(?:~/?|/|\$HOME/?|0+)(?:\s|$)",
    r"\bmv\s+(?:[^\s;&|]+\s+)*?(?:~/?|/|\$HOME/?)(?:\s|$)",
    r"\bmv\s+[^\n;&|]*\s/dev/null\b",
    r"\bsecurity\s+(?:[^\s;&|]+\s+)*?(?:dump-keychain|find-generic-password|find-internet-password|export)\b",
];

/// どこにあっても危険なシェルの構造。
const ANYWHERE: &[&str] = &[
    r#"\b(?:ba|z|da|k)?sh\s+(?:-[A-Za-z]+\s+)*["']?\$\(\s*(?:curl|wget)\b"#,
    r"<\(\s*(?:curl|wget)\b",
    r"\bdd\b[^\n;&|]*\bof=/dev/",
    r">\s*/dev/r?disk",
    // ホームフォルダのドットファイルを切り詰める(`> ~/.zshrc`)。`>>` は対象外。
    r"(?:^|[^>])>\s*(?:~|\$HOME)/\.[A-Za-z]",
    r"\|\s*(?:[^\s;&|]*/)?(?:nc|ncat|netcat|socat)\b",
    r"/dev/tcp/",
];

/// どこに現れても確認だけする(deny はしない)語。上のすべてのパターンを、大文字小文字を
/// 区別せず、アンカーなしで適用したものに加える。
const MENTION_ONLY: &[&str] = &[r"\bmkfs\b", r"\bdd\s+(?:if|of)="];

/// パターンはすべて ASCII で、Unicode なしのバイトモード(`-u`)でコンパイルする。
/// そのため、crate は regex の Unicode テーブルを必要としない。
static DENY: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    let anchored = ANCHORED
        .iter()
        .map(|b| format!("{CMD_POS}(?:{b})"))
        .chain(ANYWHERE.iter().map(|b| format!("(?:{b})")))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!("(?-u){anchored}"))
});

static MENTION: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    let all = ANCHORED
        .iter()
        .chain(ANYWHERE)
        .chain(MENTION_ONLY)
        .map(|b| format!("(?:{b})"))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!("(?i-u){all}"))
});

/// `$'...'` と `$"..."` は `$` を落とす。`${...}`、`$@`、`$*`(新しいシェルでは
/// 空になる)は取り除く。
fn drop_expansions(s: &str) -> String {
    let s = s.replace("$'", "'").replace("$\"", "\"");
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '$' {
            match it.peek() {
                Some('{') => {
                    for d in it.by_ref() {
                        if d == '}' {
                            break;
                        }
                    }
                    continue;
                }
                Some('@' | '*') => {
                    it.next();
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

/// `$(echo X)` と `` `echo X` `` は、シェルが置換するとおり `X` になる。
fn unwrap_echo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let dollar = rest.find("$(");
        let tick = rest.find('`');
        let (open, close) = match (dollar, tick) {
            (Some(d), Some(t)) if t < d => ("`", "`"),
            (Some(_), _) => ("$(", ")"),
            (None, Some(_)) => ("`", "`"),
            (None, None) => break,
        };
        let Some((before, after)) = rest.split_once(open) else {
            break;
        };
        out.push_str(before);
        match after.split_once(close) {
            Some((inner, tail)) => {
                let echoed = inner
                    .trim_start()
                    .strip_prefix("echo")
                    .filter(|r| r.starts_with(char::is_whitespace) && !r.contains('('));
                match echoed {
                    Some(word) => out.push_str(word.trim()),
                    None => {
                        out.push_str(open);
                        out.push_str(inner);
                        out.push_str(close);
                    }
                }
                rest = tail;
            }
            None => {
                out.push_str(open);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// バックスラッシュは次の文字をクォートする(`s\udo` は `sudo` として動く)。
/// 改行の前のバックスラッシュは、行を連結する。
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('\n') => {}
            Some(d) => out.push(d),
            None => out.push('\\'),
        }
    }
    out
}

/// スペースのないブレースリストは語に展開される: `{rm,-rf,/}` は `rm -rf /` として動く。
fn expand_braces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        match after.split_once('}') {
            Some((inner, tail))
                if inner.contains(',')
                    && !inner.contains(char::is_whitespace)
                    && !inner.contains('{') =>
            {
                out.push_str(&inner.replace(',', " "));
                rest = tail;
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// すべて大文字の語は小文字にする(大文字小文字を区別しないファイルシステムでは
/// `SUDO ls` が sudo として動く)。先頭だけ大文字の語("Sudo Room")はそのままにする。
/// コマンド名で始まる文章を deny せず、確認の対象にするためである。
fn lower_shouted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if word.len() >= 2 && word.chars().all(|c| c.is_ascii_uppercase()) {
            out.push_str(&word.to_ascii_lowercase());
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in s.chars() {
        if c.is_ascii_alphabetic() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// 検査のためだけに、シェルの難読化を元に戻す(typed テキスト自体は変更しない)。
/// `strip_quotes` を指定すると、クォート文字も取り除く(`su"do"`、`r''m`)。
fn normalise(text: &str, strip_quotes: bool) -> String {
    let s = text.replace("${IFS}", " ").replace("$IFS", " ");
    let s = unescape(&unwrap_echo(&drop_expansions(&s)));
    let s = if strip_quotes {
        s.chars().filter(|c| !matches!(c, '"' | '\'')).collect()
    } else {
        s
    };
    lower_shouted(&expand_braces(&s))
}

/// typed テキストがシェルとしてどう読めるか。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ShellText {
    Plain,
    /// 危険なコマンドに言及しているが、シェルが実行する位置ではない。
    Mentions,
    Dangerous,
}

/// typed テキストを分類する。パターンをコンパイルできなかったときは、安全側に倒して
/// (fail closed)`Dangerous` にする。
pub(crate) fn shell_text(text: &str) -> ShellText {
    let (Ok(deny), Ok(mention)) = (&*DENY, &*MENTION) else {
        return ShellText::Dangerous;
    };
    let kept = normalise(text, false);
    let unquoted = normalise(text, true);
    if deny.is_match(kept.as_bytes()) || deny.is_match(unquoted.as_bytes()) {
        return ShellText::Dangerous;
    }
    if mention.is_match(text.as_bytes()) || mention.is_match(unquoted.as_bytes()) {
        return ShellText::Mentions;
    }
    ShellText::Plain
}

/// [`ShellText`] の分類が持つ判定。ある場合のみ返す。
pub(crate) fn shell_assessment(class: ShellText) -> Option<Assessment> {
    match class {
        ShellText::Plain => None,
        ShellText::Mentions => Some(backend(Assessment::confirm(
            "text mentions dangerous shell commands",
        ))),
        ShellText::Dangerous => Some(backend(Assessment::deny("dangerous shell text"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_compile() {
        assert!(DENY.is_ok());
        assert!(MENTION.is_ok());
    }

    #[test]
    fn normalise_undoes_each_trick() {
        assert_eq!(normalise("{rm,-rf,/}", false), "rm -rf /");
        assert_eq!(normalise("su$@do", false), "sudo");
        assert_eq!(normalise("s${x}udo", false), "sudo");
        assert_eq!(normalise("$(echo su)do", false), "sudo");
        assert_eq!(normalise("`echo su`do", false), "sudo");
        assert_eq!(normalise("rm -r$'f'", true), "rm -rf");
        assert_eq!(normalise("a\\\nb", false), "ab");
        assert_eq!(normalise("SUDO Ls", false), "sudo Ls");
        assert_eq!(normalise("$(date) `ls`", false), "$(date) `ls`");
        assert_eq!(
            normalise("unclosed $( and ` and {a,b", false),
            "unclosed $( and ` and {a,b"
        );
        assert_eq!(normalise("trailing \\", false), "trailing \\");
    }
}
