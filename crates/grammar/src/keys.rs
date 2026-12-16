//! キー名の正規化。モデルが書いたもの -> 正規の [`Key`]。

use vsa_types::Key;

/// モデルが使う綴りと、対応する正規名。
const ALIASES: &[(&str, &str)] = &[
    ("command", "cmd"),
    ("meta", "cmd"),
    ("super", "cmd"),
    ("win", "cmd"),
    ("windows", "cmd"),
    ("\u{2318}", "cmd"),
    ("leftcmd", "cmd"),
    ("leftcommand", "cmd"),
    ("rightcommand", "rightcmd"),
    ("rightmeta", "rightcmd"),
    ("rightwin", "rightcmd"),
    ("alt", "option"),
    ("opt", "option"),
    ("\u{2325}", "option"),
    ("leftalt", "option"),
    ("leftoption", "option"),
    ("rightalt", "rightoption"),
    ("rightopt", "rightoption"),
    ("ctrl", "control"),
    ("ctl", "control"),
    ("\u{2303}", "control"),
    ("leftctrl", "control"),
    ("leftcontrol", "control"),
    ("rightctrl", "rightcontrol"),
    ("\u{21E7}", "shift"),
    ("leftshift", "shift"),
    ("function", "fn"),
    ("enter", "return"),
    ("ret", "return"),
    ("\u{21A9}", "return"),
    ("esc", "escape"),
    ("backspace", "delete"),
    ("bksp", "delete"),
    ("del", "forwarddelete"),
    ("pgup", "pageup"),
    ("pgdn", "pagedown"),
    ("page_up", "pageup"),
    ("page_down", "pagedown"),
    ("arrowleft", "left"),
    ("arrowright", "right"),
    ("arrowup", "up"),
    ("arrowdown", "down"),
    ("spacebar", "space"),
    ("minus", "-"),
    ("equal", "="),
    ("equals", "="),
    ("comma", ","),
    ("period", "."),
    ("slash", "/"),
    ("backslash", "\\"),
    ("semicolon", ";"),
    ("quote", "'"),
    ("backtick", "`"),
    ("grave", "`"),
    ("plus", "+"),
];

/// それだけでキーになる文字（ANSI 配列、shift の状態は考えない）。
fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "=+-][';\\,/.`".contains(c)
}

/// 名前に対応する正規のキー。押せないキーなら `None`。
/// 大文字小文字と、前後の空白は問わない。
pub fn normalize_key(name: &str) -> Option<Key> {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let resolved = ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map_or(lower.as_str(), |(_, canon)| *canon);
    let mut chars = resolved.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && !is_key_char(c)
    {
        return None;
    }
    Key::canonical(resolved)
}

/// `"cmd+shift+t"` -> 修飾キーが先（書いた順）、そのあとにほかのキー。
/// どこか 1 つでも不明か空なら `None`。`"cmd++"` は cmd と plus キー。
/// `"+"` だけなら plus キー。
pub fn parse_combo(text: &str) -> Option<Vec<Key>> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return None;
    }
    let mut keys = Vec::new();
    let head = if compact == "+" {
        keys.push(normalize_key("+")?);
        ""
    } else if let Some(head) = compact.strip_suffix("++") {
        if head.is_empty() {
            return None;
        }
        head
    } else {
        compact.as_str()
    };
    if !head.is_empty() {
        for part in head.split('+') {
            keys.push(normalize_key(part)?);
        }
        if compact.ends_with("++") {
            keys.push(normalize_key("+")?);
        }
    }
    let (mods, rest): (Vec<Key>, Vec<Key>) = keys.into_iter().partition(Key::is_modifier);
    let ordered: Vec<Key> = mods.into_iter().chain(rest).collect();
    (!ordered.is_empty()).then_some(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(keys: &[Key]) -> Vec<&str> {
        keys.iter().map(Key::name).collect()
    }

    #[test]
    fn aliases_normalise() {
        let cases = [
            ("Enter", "return"),
            ("ENTER", "return"),
            ("return", "return"),
            ("esc", "escape"),
            ("Escape", "escape"),
            ("command", "cmd"),
            ("\u{2318}", "cmd"),
            ("ctrl", "control"),
            ("\u{2303}", "control"),
            ("alt", "option"),
            ("opt", "option"),
            ("\u{2325}", "option"),
            ("\u{21E7}", "shift"),
            ("backspace", "delete"),
            ("del", "forwarddelete"),
            ("pgup", "pageup"),
            ("ArrowLeft", "left"),
            ("spacebar", "space"),
            ("minus", "-"),
            ("plus", "+"),
            ("rightctrl", "rightcontrol"),
            ("F5", "f5"),
            ("A", "a"),
            ("  tab  ", "tab"),
            ("7", "7"),
            ("=", "="),
        ];
        for (input, want) in cases {
            assert_eq!(
                normalize_key(input).as_ref().map(Key::name),
                Some(want),
                "{input}"
            );
        }
    }

    #[test]
    fn unknown_names_are_none() {
        for bad in [
            "",
            " ",
            "foo",
            "f13",
            "\u{e9}",
            "enterkey",
            "cmd+t",
            "\u{1F600}",
            "capslock",
        ] {
            assert!(normalize_key(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn combos_put_modifiers_first_in_written_order() {
        assert_eq!(
            names(&parse_combo("cmd+shift+t").unwrap()),
            ["cmd", "shift", "t"]
        );
        assert_eq!(
            names(&parse_combo("t+shift+cmd").unwrap()),
            ["shift", "cmd", "t"]
        );
        assert_eq!(
            names(&parse_combo("Ctrl + Alt + Delete").unwrap()),
            ["control", "option", "delete"]
        );
        assert_eq!(names(&parse_combo("enter").unwrap()), ["return"]);
        assert_eq!(names(&parse_combo("cmd+a+b").unwrap()), ["cmd", "a", "b"]);
    }

    #[test]
    fn plus_key_forms() {
        assert_eq!(names(&parse_combo("cmd++").unwrap()), ["cmd", "+"]);
        assert_eq!(names(&parse_combo("+").unwrap()), ["+"]);
        assert_eq!(names(&parse_combo("cmd+plus").unwrap()), ["cmd", "+"]);
        assert_eq!(names(&parse_combo("cmd+=").unwrap()), ["cmd", "="]);
    }

    #[test]
    fn bad_combos_are_none() {
        for bad in [
            "", "   ", "++", "cmd+", "+cmd", "cmd+nope", "cmd++x", "a++b",
        ] {
            assert!(parse_combo(bad).is_none(), "{bad:?}");
        }
    }
}
