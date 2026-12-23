//! 画面の要素を名前で押す指示（「保存をクリックして」「click the Save button」）。
//!
//! ここでは、押す要素の名前の候補だけを取り出す。画面に同じ名前の押せる要素が1つだけ
//! あるかは、要素の表を見る側が決め、なければモデルに任せる。そのため、候補は広めに返す。

use super::ja;

/// 候補の名前の最大長。長いものは、名前ではなく説明のことが多い。
const MAX_NAME_CHARS: usize = 40;

/// 押す要素の名前の候補。言われたとおりの名前を先に、「ボタン」などを除いた名前を次に返す。
/// 押す指示でなければ空。
pub fn named_press(text: &str) -> Vec<String> {
    let polite = super::tidy(text);
    let name = if text.is_ascii() {
        english(&polite)
    } else {
        japanese(ja::tidy(text))
    };
    let Some(name) = name else {
        return Vec::new();
    };
    let mut names = vec![name];
    for kind in ["ボタン", "リンク", " button", " link"] {
        let short = name
            .len()
            .checked_sub(kind.len())
            .filter(|at| {
                name.get(*at..)
                    .is_some_and(|k| k.eq_ignore_ascii_case(kind))
            })
            .and_then(|at| name.get(..at))
            .map(|s| s.strip_suffix('の').unwrap_or(s).trim());
        names.extend(short);
    }
    names
        .into_iter()
        .map(unquote)
        .filter(|n| !n.is_empty() && n.chars().count() <= MAX_NAME_CHARS)
        .map(str::to_owned)
        .collect()
}

fn unquote(name: &str) -> &str {
    [('「', '」'), ('『', '』'), ('"', '"')]
        .iter()
        .find_map(|(a, b)| name.strip_prefix(*a)?.strip_suffix(*b))
        .unwrap_or(name)
        .trim()
}

fn japanese(s: &str) -> Option<&str> {
    let name = ["クリックして", "クリック", "タップして", "押して", "おして"]
        .iter()
        .find_map(|v| s.strip_suffix(v))?
        .trim_end();
    let name = name.strip_suffix('を').unwrap_or(name).trim();
    let other_click = ["ダブル", "右"].iter().any(|w| {
        name.strip_suffix(w)
            .is_some_and(|n| n.is_empty() || n.ends_with('を'))
    });
    (!name.contains(['、', '。']) && !other_click).then_some(name)
}

fn english(s: &str) -> Option<&str> {
    let (verb, rest) = s.split_once(' ')?;
    let rest = rest.trim();
    let is_button = rest.to_ascii_lowercase().ends_with(" button");
    let name = match verb.to_ascii_lowercase().as_str() {
        "click" => rest.strip_prefix("on ").unwrap_or(rest).trim(),
        // "press enter" はキー。ボタンと言ったときだけ受ける。
        "press" if is_button => rest,
        _ => return None,
    };
    Some(name.strip_prefix("the ").unwrap_or(name))
}

#[cfg(test)]
mod tests {
    use super::named_press;

    #[test]
    fn the_name_is_taken_as_said_and_without_the_word_button() {
        for (t, want) in [
            ("保存をクリックして", vec!["保存"]),
            ("えっと、「次へ」を押してください。", vec!["次へ"]),
            ("送信ボタンを押して", vec!["送信ボタン", "送信"]),
            (
                "キャンセルのボタンをタップして",
                vec!["キャンセルのボタン", "キャンセル"],
            ),
            ("ファイルをクリックして", vec!["ファイル"]),
            ("click Save", vec!["Save"]),
            ("please click on the Save As… button", vec![]),
            (
                "Click the Sign In button",
                vec!["Sign In button", "Sign In"],
            ),
            ("press the OK button", vec!["OK button", "OK"]),
        ] {
            assert_eq!(named_press(t), want, "{t}");
        }
    }

    #[test]
    fn other_requests_name_nothing() {
        for t in [
            "",
            "保存して",
            "ダブルクリックして",
            "右クリックして",
            "保存を右クリックして",
            "クリックして",
            "メールを送って、保存をクリックして",
            "press enter",
            "scroll down",
            "click",
        ] {
            assert_eq!(named_press(t), Vec::<String>::new(), "{t}");
        }
    }
}
