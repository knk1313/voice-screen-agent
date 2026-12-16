//! キー名から macOS の仮想キーコードへの対応、修飾キーのフラグ、そして、アクティブな
//! キーボードレイアウトの文字テーブルを作る処理のうち、純粋な部分。
//!
//! 名前のあるキーと修飾キーのコードは固定で、レイアウトによって動かない。文字キーは
//! 固定のテーブルを決して使わない。仮想キーコードは文字ではなく位置であり(AZERTY では
//! コード 0 が "q" を入力する)、文字は [`build_layout_table`] を使って、アクティブな
//! レイアウトを通して解決するため。

use std::collections::HashMap;

#[cfg(test)]
use vsa_types::key::Key;
use vsa_types::key::Modifiers;

/// Escape の仮想キーコード(キルスイッチのキー)。
pub const ESCAPE_KEY_CODE: u16 = 53;

/// 修飾キーの `CGEventFlags` のビット。
pub mod cg_flag {
    pub const SHIFT: u64 = 0x0002_0000;
    pub const CONTROL: u64 = 0x0004_0000;
    pub const OPTION: u64 = 0x0008_0000;
    pub const CMD: u64 = 0x0010_0000;
    pub const FN: u64 = 0x0080_0000;
}

/// 名前のあるすべてのキーと修飾キーの固定コード(Carbon の `Events.h` の `kVK_*`)。
pub(crate) const NAMED_CODES: &[(&str, u16)] = &[
    ("return", 36),
    ("tab", 48),
    ("space", 49),
    ("delete", 51),
    ("escape", ESCAPE_KEY_CODE),
    ("forwarddelete", 117),
    ("home", 115),
    ("end", 119),
    ("pageup", 116),
    ("pagedown", 121),
    ("left", 123),
    ("right", 124),
    ("down", 125),
    ("up", 126),
    ("f1", 122),
    ("f2", 120),
    ("f3", 99),
    ("f4", 118),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f8", 100),
    ("f9", 101),
    ("f10", 109),
    ("f11", 103),
    ("f12", 111),
    ("cmd", 55),
    ("shift", 56),
    ("option", 58),
    ("control", 59),
    ("fn", 63),
    ("rightcmd", 54),
    ("rightshift", 60),
    ("rightoption", 61),
    ("rightcontrol", 62),
];

/// 名前のあるキーまたは修飾キーの固定の仮想キーコード。文字キー(レイアウトを通して
/// 解決する)と未知の名前は `None`。
pub fn named_key_code(name: &str) -> Option<u16> {
    NAMED_CODES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
}

/// `key` が、レイアウトに依存する文字キーで入力されるなら true。
#[cfg(test)]
pub fn is_character_key(key: &Key) -> bool {
    named_key_code(key.name()).is_none() && key.character().is_some()
}

/// `Modifiers` から `CGEventFlags` のビットへ。
pub fn cg_flags(m: Modifiers) -> u64 {
    let mut f = 0;
    if m.contains(Modifiers::CMD) {
        f |= cg_flag::CMD;
    }
    if m.contains(Modifiers::SHIFT) {
        f |= cg_flag::SHIFT;
    }
    if m.contains(Modifiers::OPTION) {
        f |= cg_flag::OPTION;
    }
    if m.contains(Modifiers::CONTROL) {
        f |= cg_flag::CONTROL;
    }
    if m.contains(Modifiers::FN) {
        f |= cg_flag::FN;
    }
    f
}

/// `Unicode`(入力したテキスト)イベント用のフラグ。cmd、control、option は決して
/// 含めない。それらのフラグ付きで post したテキストはショートカットとして届く
/// (`hold cmd` の後の `type "q"` はアプリを終了させる)ので、プランに何と書いてあっても
/// 落とす。shift と fn は無害なので残す。
pub fn text_flags(m: Modifiers) -> u64 {
    cg_flags(m - (Modifiers::CMD | Modifiers::CONTROL | Modifiers::OPTION))
}

/// `CGEventFlags` のビットから `Modifiers` へ(それ以外のビットは無視する)。
#[cfg(test)]
pub fn modifiers_from_cg(f: u64) -> Modifiers {
    let mut m = Modifiers::empty();
    for (bit, flag) in [
        (cg_flag::CMD, Modifiers::CMD),
        (cg_flag::SHIFT, Modifiers::SHIFT),
        (cg_flag::OPTION, Modifiers::OPTION),
        (cg_flag::CONTROL, Modifiers::CONTROL),
        (cg_flag::FN, Modifiers::FN),
    ] {
        if f & bit != 0 {
            m |= flag;
        }
    }
    m
}

/// キーコードと、それで文字を入力するのに必要なレイヤーの修飾キー(たとえば、一部の
/// ISO レイアウトで "=" を入力する Shift+0)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub code: u16,
    /// イベント自身のフラグに加える `CGEventFlags` のビット。
    pub flags: u64,
}

/// `UCKeyTranslate` の修飾キーの状態の値(`(EventModifiers >> 8) & 0xff`)。
pub const UC_SHIFT: u32 = 0x02;
pub const UC_OPTION: u32 = 0x08;

/// レイアウトのプローブの結果は、そのキーがデッドキーでないときだけ残す。
///
/// `text` は、デッドキーを抑制した状態でそのキーが入力するもの(デッドキーなら
/// アクセント記号そのもので、たとえば `´`)。`dead_state` は、同じキーをデッドキーを
/// 有効にして翻訳し直した後に残るデッドキーの状態。0 でなければ、対象アプリでは
/// そのキーはデッドキーのシーケンスを始めるだけで、post しても `text` は入力されない。
/// その場合、その文字はテーブルから除外する(代わりにテキストとして入力する)。
pub fn unless_dead_key(text: Option<String>, dead_state: u32) -> Option<String> {
    if dead_state != 0 { None } else { text }
}

/// 1つのレイアウトについて、文字からキー入力へのテーブルを作る。
///
/// `probe(code, uc_modifiers)` は、その修飾キーでキーが入力するもの(または `None`)を
/// 返す。メインキーボードのキーは、キーパッドと拡張コードより先に、通常、Shift、
/// Option、Shift+Option のレイヤーにわたって走査する。そのため、キーパッドのキーが
/// shift した記号を隠すことはない。最初に見つかったものが優先される。文字は小文字で
/// 保存し、制御文字は飛ばす。
pub fn build_layout_table(
    mut probe: impl FnMut(u16, u32) -> Option<String>,
) -> HashMap<char, Stroke> {
    let layers: [(u32, u64); 4] = [
        (0, 0),
        (UC_SHIFT, cg_flag::SHIFT),
        (UC_OPTION, cg_flag::OPTION),
        (UC_SHIFT | UC_OPTION, cg_flag::SHIFT | cg_flag::OPTION),
    ];
    let main_codes: Vec<u16> = (0u16..=50).chain([93, 94]).collect();
    let aux_codes: Vec<u16> = (65u16..128).collect();
    let mut out = HashMap::new();
    for codes in [&main_codes, &aux_codes] {
        for (uc_mod, cg) in layers {
            for &code in codes {
                let Some(s) = probe(code, uc_mod) else {
                    continue;
                };
                let lower = s.to_lowercase();
                let mut it = lower.chars();
                let (Some(c), None) = (it.next(), it.next()) else {
                    continue;
                };
                if c.is_control() || u32::from(c) < 0x20 {
                    continue;
                }
                out.entry(c).or_insert(Stroke { code, flags: cg });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::key::{MODIFIER_KEYS, NAMED_KEYS};

    #[test]
    fn text_never_carries_shortcut_modifiers() {
        let all = Modifiers::CMD | Modifiers::SHIFT | Modifiers::OPTION | Modifiers::CONTROL;
        assert_eq!(text_flags(all), cg_flag::SHIFT);
        assert_eq!(text_flags(Modifiers::CMD), 0);
        assert_eq!(text_flags(Modifiers::FN), cg_flag::FN);
    }

    #[test]
    fn dead_keys_are_left_out_of_the_table() {
        assert_eq!(unless_dead_key(Some("´".into()), 3), None);
        assert_eq!(unless_dead_key(Some("a".into()), 0), Some("a".into()));
        assert_eq!(unless_dead_key(None, 0), None);
        // option+e がデッドキーのレイアウト。アクセント記号は対応づけない。
        let table = build_layout_table(|code, m| match (code, m) {
            (14, 0) => Some("e".into()),
            (14, UC_OPTION) => unless_dead_key(Some("´".into()), 1),
            _ => None,
        });
        assert!(table.contains_key(&'e'));
        assert!(!table.contains_key(&'´'));
    }

    #[test]
    fn every_named_key_and_modifier_has_a_code() {
        for name in NAMED_KEYS {
            assert!(named_key_code(name).is_some(), "missing code for {name}");
        }
        for (name, _) in MODIFIER_KEYS {
            assert!(named_key_code(name).is_some(), "missing code for {name}");
        }
    }

    #[test]
    fn codes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (name, code) in NAMED_CODES {
            assert!(seen.insert(*code), "duplicate code for {name}");
        }
    }

    #[test]
    fn known_codes() {
        assert_eq!(named_key_code("escape"), Some(53));
        assert_eq!(named_key_code("return"), Some(36));
        assert_eq!(named_key_code("delete"), Some(51));
        assert_eq!(named_key_code("forwarddelete"), Some(117));
        assert_eq!(named_key_code("cmd"), Some(55));
        assert_eq!(named_key_code("rightcmd"), Some(54));
        assert_eq!(named_key_code("a"), None);
    }

    #[test]
    fn character_keys_are_not_named() {
        assert!(is_character_key(&Key::canonical("a").unwrap()));
        assert!(is_character_key(&Key::canonical("=").unwrap()));
        assert!(!is_character_key(&Key::canonical("return").unwrap()));
        assert!(!is_character_key(&Key::canonical("cmd").unwrap()));
    }

    #[test]
    fn flags_round_trip() {
        for (_, m) in MODIFIER_KEYS {
            assert_eq!(modifiers_from_cg(cg_flags(*m)), *m);
        }
        let all = Modifiers::all();
        assert_eq!(modifiers_from_cg(cg_flags(all)), all);
        assert_eq!(cg_flags(Modifiers::CMD | Modifiers::SHIFT), 0x0012_0000);
        assert_eq!(
            modifiers_from_cg(0x100 | cg_flag::OPTION),
            Modifiers::OPTION
        );
    }

    /// 小さな偽のレイアウト。コード 0 が "q" を入力し(AZERTY 風)、コード 29 は通常
    /// "à"、Shift で "0" を入力し、コード 24 は通常 "=" を、キーパッドの 81 は "=" を入力する。
    fn fake(code: u16, m: u32) -> Option<String> {
        match (code, m) {
            (0, 0) => Some("q".into()),
            (0, UC_SHIFT) => Some("Q".into()),
            (29, 0) => Some("à".into()),
            (29, UC_SHIFT) => Some("0".into()),
            (24, UC_SHIFT) => Some("+".into()),
            (81, 0) => Some("=".into()),
            (27, UC_OPTION) => Some("=".into()),
            (36, 0) => Some("\r".into()),
            (1, 0) => Some("ab".into()),
            _ => None,
        }
    }

    #[test]
    fn layout_table_prefers_main_keys_and_plain_layer() {
        let t = build_layout_table(fake);
        assert_eq!(t.get(&'q'), Some(&Stroke { code: 0, flags: 0 }));
        assert_eq!(
            t.get(&'0'),
            Some(&Stroke {
                code: 29,
                flags: cg_flag::SHIFT
            })
        );
        // メインキーの Option レイヤーは、キーパッドの通常レイヤーに勝つ。
        assert_eq!(
            t.get(&'='),
            Some(&Stroke {
                code: 27,
                flags: cg_flag::OPTION
            })
        );
        assert_eq!(t.get(&'à'), Some(&Stroke { code: 29, flags: 0 }));
        assert!(!t.contains_key(&'\r'));
        assert!(!t.contains_key(&'a'));
    }
}
