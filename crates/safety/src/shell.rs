//! Typed text read as shell: hard denies for dangerous commands at a
//! command position, "mentions" that only ask, and the normalisation that
//! undoes common obfuscation before matching.
//!
//! This is a list, and lists have holes. The structural protection is the
//! terminal rule in the gate (input that would reach a terminal asks or is
//! refused); this module catches the obvious cases everywhere else.

use std::sync::LazyLock;

use regex::bytes::Regex;
use vsa_types::Assessment;

use crate::rules::backend;

/// Where a shell command word can start: the start of the text or of a line,
/// after `;`, `&`, `|`, `(`, `{`, `!`, optionally behind wrappers that run
/// the next word as a command (`sudo`, `env`, `exec`, `then`, ...) and
/// `NAME=value` assignments. A dangerous word only hard-denies here, so prose
/// that mentions a command ("what does rm -rf do?") is asked about instead.
/// A backtick does not count: in prose it marks code (``use `dd if=` ``).
const CMD_POS: &str = r"(?:^|[;&|(){!\n])\s*(?:(?:sudo|doas|env|exec|nohup|time|command|builtin|nice|then|do|else|xargs)\s+(?:-[^\s;&|]*\s+)*)*(?:[A-Za-z_][A-Za-z0-9_]*=[^\s;&|]*\s+)*";

/// Dangerous commands, denied when they stand at a command position.
const ANCHORED: &[&str] = &[
    // rm with any recursive flag (no -f is needed for one's own files).
    r"\brm\s+(?:[^\s;&|]+\s+)*?(?:-[A-Za-z]*[rR][A-Za-z]*|--recursive|--no-preserve-root)(?:\s|$|[;&|])",
    r"\b(?:sudo|doas)\b",
    r"\bmkfs(?:\.\w+)?\s+[^\s;&|]",
    r"\bdd\s+(?:[^\s;&|]+\s+)*?(?:if|of)=",
    // Fork bomb.
    r":\(\)\s*\{",
    // Download piped into an interpreter, through any number of pipes.
    r"\b(?:curl|wget)\b[^\n;&]*\|\s*(?:[^\s;&|]*/)?(?:env\s+(?:-[^\s;&|]*\s+)*)?(?:sudo\s+)?(?:(?:ba|z|da|k|c|tc|fi)?sh|python[0-9.]*|perl|ruby|node|osascript)\b",
    r"\beval\b[^\n;]*\b(?:curl|wget)\b",
    r"\bnewfs_\w*",
    r"\bdiskutil\s+(?:[^\s;&|]+\s+)*?[^\s;&|]*(?:[eE]rase|[dD]elete|[rR]eformat|[pP]artition)",
    r"\bcsrutil\s+(?:[^\s;&|]+\s+)*?disable\b",
    r"\bspctl\s+(?:[^\s;&|]+\s+)*?--(?:master|global)-disable\b",
    // Recursive permission changes on the home folder or root, or to mode 0.
    r"\bch(?:mod|own|grp)\s+(?:[^\s;&|]+\s+)*?-[A-Za-z]*R[A-Za-z]*\s+(?:[^\s;&|]+\s+)*?(?:~/?|/|\$HOME/?|0+)(?:\s|$)",
    r"\bmv\s+(?:[^\s;&|]+\s+)*?(?:~/?|/|\$HOME/?)(?:\s|$)",
    r"\bmv\s+[^\n;&|]*\s/dev/null\b",
    r"\bsecurity\s+(?:[^\s;&|]+\s+)*?(?:dump-keychain|find-generic-password|find-internet-password|export)\b",
];

/// Shell structures that are dangerous wherever they appear.
const ANYWHERE: &[&str] = &[
    r#"\b(?:ba|z|da|k)?sh\s+(?:-[A-Za-z]+\s+)*["']?\$\(\s*(?:curl|wget)\b"#,
    r"<\(\s*(?:curl|wget)\b",
    r"\bdd\b[^\n;&|]*\bof=/dev/",
    r">\s*/dev/r?disk",
    // Truncating a dotfile in the home folder (`> ~/.zshrc`), not `>>`.
    r"(?:^|[^>])>\s*(?:~|\$HOME)/\.[A-Za-z]",
    r"\|\s*(?:[^\s;&|]*/)?(?:nc|ncat|netcat|socat)\b",
    r"/dev/tcp/",
];

/// Words that only ask (never deny) when they appear anywhere, in addition to
/// every pattern above taken case-insensitively and without the anchor.
const MENTION_ONLY: &[&str] = &[r"\bmkfs\b", r"\bdd\s+(?:if|of)="];

/// All patterns are ASCII and compiled in byte mode without Unicode (`-u`),
/// so the crate does not need the regex Unicode tables.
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

/// `$'...'`/`$"..."` lose the `$`; `${...}`, `$@` and `$*` (empty in a fresh
/// shell) are dropped.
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

/// `$(echo X)` and `` `echo X` `` become `X`, as the shell substitutes them.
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

/// A backslash quotes the next character (`s\udo` runs `sudo`); a backslash
/// before a line break joins the lines.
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

/// Brace lists without spaces expand to words: `{rm,-rf,/}` runs `rm -rf /`.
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

/// All-caps words become lower case (`SUDO ls` runs sudo on a
/// case-insensitive file system). Capitalised words ("Sudo Room") stay, so a
/// sentence that starts with a command name is asked about, not denied.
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

/// Undo shell obfuscation for the checks only (the typed text itself is
/// never changed). With `strip_quotes`, quote characters are removed too
/// (`su"do"`, `r''m`).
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

/// How typed text reads as shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ShellText {
    Plain,
    /// Mentions a dangerous command, but not where a shell would run it.
    Mentions,
    Dangerous,
}

/// Classify typed text. Fails closed (`Dangerous`) if a pattern could not
/// be compiled.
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

/// The verdict a [`ShellText`] class carries, if any.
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
