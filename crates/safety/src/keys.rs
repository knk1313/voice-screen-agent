//! キーのルール: リスク検査を省略するキーと combo、常に確認する combo、そして
//! コマンドをエージェントが押さえているもの(修飾キーとマウスボタン)と合わせて
//! 判定するルール。

use vsa_types::{
    Assessment, Command, HeldState, HoldTarget, Key, Modifiers, ReleaseTarget, SAFE_COMBOS,
};

use crate::rules::backend;

/// ファイルを削除する combo(ゴミ箱に入れる、ゴミ箱を空にする、すぐに削除する)。
/// 押さえているキーも含めてキーがこれらをすべて含む press は、確認する。
const CONFIRM_COMBOS: &[&[&str]] = &[
    &["cmd", "delete"],
    &["cmd", "shift", "delete"],
    &["cmd", "option", "delete"],
];

/// macOS のセッションそのものを操作する combo(画面のロック、ログアウト、強制終了)。どの
/// アプリにも届かず、エージェントの実行も断ち切るので、決して送らない。Freefallの対応箇所：
/// `brain/loop.py` の `SESSION_COMBOS_MACOS`。
const SESSION_COMBOS: &[&[&str]] = &[
    &["control", "cmd", "q"],
    &["cmd", "shift", "q"],
    &["cmd", "option", "escape"],
];

/// `keys`(押さえているキーも含む)がセッションの combo を含めば、拒否する。
pub(crate) fn session_combo(keys: &[Key]) -> Option<Assessment> {
    SESSION_COMBOS.iter().any(|c| is_subset(c, keys)).then(|| {
        backend(Assessment::deny(format!(
            "{} locks the screen, logs out or force quits: the user must do this",
            join_names(keys)
        )))
    })
}

/// キーや typed テキストをショートカットに変える、押さえている修飾キー。
const CHORD: Modifiers = Modifiers::CMD
    .union(Modifiers::CONTROL)
    .union(Modifiers::OPTION);

fn is_subset(combo: &[&str], keys: &[Key]) -> bool {
    combo
        .iter()
        .all(|c| keys.iter().any(|k| k.base_name() == *c))
}

/// `keys` が [`vsa_types::SAFE_COMBOS`] のどれかとちょうど一致するかどうか。
pub(crate) fn is_safe_combo(keys: &[Key]) -> bool {
    let press = Command::Press {
        keys: keys.to_vec(),
    };
    SAFE_COMBOS.iter().any(|c| press.is_combo(c))
}

fn join_names(keys: &[Key]) -> String {
    keys.iter().map(Key::name).collect::<Vec<_>>().join("+")
}

pub(crate) fn confirm_combo(keys: &[Key]) -> Option<Assessment> {
    CONFIRM_COMBOS.iter().any(|c| is_subset(c, keys)).then(|| {
        backend(Assessment::confirm(format!(
            "deletes: {}",
            join_names(keys)
        )))
    })
}

/// typed の文字が生むキー。大文字には `shift` が加わる。
fn char_keys(c: char) -> Option<Vec<Key>> {
    let name = match c {
        ' ' => "space".to_owned(),
        '\n' | '\r' => "return".to_owned(),
        '\t' => "tab".to_owned(),
        c => c.to_lowercase().collect(),
    };
    let key = Key::canonical(&name)?;
    let mut keys = Vec::with_capacity(2);
    if c.is_uppercase() {
        keys.push(Key::canonical("shift")?);
    }
    keys.push(key);
    Some(keys)
}

/// コマンドを、エージェントが押さえているものと合わせて判定するルール:
///
/// - chord の修飾キー(cmd、control、option)を押さえたままの `press` と `type`、
///   または自身のキーが押さえているキーに修飾キーを加える `press` は、組み合わさった
///   ショートカットになる。既知の safe combo でなければ確認する。
/// - chord の修飾キーを押さえたままのポインタ押下(`click`、`double`、`drag`、
///   `hold mouse`、`press #N`)は、修飾キー付きクリックなので確認する。
/// - マウスボタンを押さえている間の `move` と `scroll` はドラッグで、`release` は
///   ドロップになる。ドラッグの終点をルールもモデルも見ていないので、確認する。
pub(crate) fn held_check(cmd: &Command, held: &HeldState) -> Option<Assessment> {
    if !held.keys.is_empty() {
        let with_held = |keys: &[Key]| session_combo(&[held.keys.as_slice(), keys].concat());
        let denied = match cmd {
            Command::Press { keys } => with_held(keys),
            _ => cmd
                .typed_text()
                .and_then(|t| t.chars().filter_map(char_keys).find_map(|k| with_held(&k))),
        };
        if denied.is_some() {
            return denied;
        }
    }
    if let Some(a) = button_check(cmd, held) {
        return Some(a);
    }
    if held.keys.is_empty() {
        return None;
    }
    let held_chord = held.flags().intersects(CHORD);
    let combined = |extra: &[Key]| -> Vec<Key> {
        let mut keys = held.keys.clone();
        keys.extend(extra.iter().cloned());
        keys
    };
    match cmd {
        Command::Press { keys } => {
            let all = combined(keys);
            if let Some(a) = confirm_combo(&all) {
                return Some(a);
            }
            // 押さえているキーと押すキーを合わせて見る。`hold shift` + `press cmd+z` は
            // cmd+shift+z で、safe combo ではない。
            let chord = flags(&all).intersects(CHORD);
            // 修飾キーだけではショートカットは起動しない。
            if !chord || all.iter().all(Key::is_modifier) || is_safe_combo(&all) {
                return None;
            }
            Some(backend(Assessment::confirm(format!(
                "with held keys this is the shortcut {}",
                join_names(&all)
            ))))
        }
        Command::Type { text } | Command::TypeElement { text, .. } if held_chord => {
            for c in text.chars() {
                let safe = char_keys(c).is_some_and(|keys| is_safe_combo(&combined(&keys)));
                if !safe {
                    return Some(backend(Assessment::confirm(format!(
                        "typing with {} held sends shortcuts",
                        held.describe()
                    ))));
                }
            }
            None
        }
        Command::Click { .. }
        | Command::Double { .. }
        | Command::Drag { .. }
        | Command::Hold(HoldTarget::Mouse(_))
        | Command::PressElement { .. }
            if held_chord =>
        {
            let chord_keys: Vec<Key> = held
                .keys
                .iter()
                .filter(|k| k.modifier().is_some_and(|m| m.intersects(CHORD)))
                .cloned()
                .collect();
            Some(backend(Assessment::confirm(format!(
                "{} with {} held",
                pointer_verb(cmd),
                join_names(&chord_keys)
            ))))
        }
        _ => None,
    }
}

/// マウスボタンを押さえている間に、ドラッグを続行または終了するコマンド。
fn button_check(cmd: &Command, held: &HeldState) -> Option<Assessment> {
    let button = held.button?;
    let reason = match cmd {
        Command::Move { at } => format!("drag in progress: drops at {} {}", at.x, at.y),
        Command::Scroll { at, .. } => {
            format!(
                "scroll with the {button} button held drags to {} {}",
                at.x, at.y
            )
        }
        Command::Release(ReleaseTarget::Mouse | ReleaseTarget::All) => {
            format!("release drops what the {button} button holds at the pointer")
        }
        _ => return None,
    };
    Some(backend(Assessment::confirm(reason)))
}

fn pointer_verb(cmd: &Command) -> &'static str {
    match cmd {
        Command::Double { .. } => "double click",
        Command::Drag { .. } => "drag",
        Command::Hold(_) => "mouse press",
        Command::PressElement { .. } => "element press",
        _ => "click",
    }
}

fn flags(keys: &[Key]) -> Modifiers {
    keys.iter()
        .filter_map(Key::modifier)
        .fold(Modifiers::empty(), |a, m| a | m)
}
