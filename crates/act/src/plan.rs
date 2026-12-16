//! 純粋な計画。1 つのコマンドを、それが表す OS イベントに変える。

use vsa_types::{
    Command, GlobalPoint, HeldState, HoldTarget, Key, Mapping, Modifiers, MouseButton, OsEvent,
    Point, ReleaseTarget,
};

pub use vsa_types::limits::SCROLL_PX_PER_LINE;
/// `Unicode` イベント 1 つが運べる UTF-16 ユニット数の上限（OS の制限）。
pub(crate) const TYPE_CHUNK_UNITS: usize = 20;

/// ポインタの移動から押下までの間隔。対象がホバーを認識できるようにする。
/// dry-run にも見えるよう、計画の一部にしている。
pub(crate) const HOVER_MS: u32 = 15;
/// `Unicode` チャンク間の間隔。全速力で届くと、テキストを取りこぼしたり
/// 順序を入れ替えたりするアプリがあるため。
pub(crate) const TYPE_PACE_MS: u32 = 4;

const DRAG_STEPS: u32 = 8;
const DRAG_SETTLE_MS: u32 = 50;
const DRAG_STEP_MS: u32 = 12;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("pointer command needs a frame to map screenshot pixels to the screen")]
    NoMapping,
    /// ボタンがすでに押されている。click、drag、2 回目の hold を実行すると、
    /// エージェントの知らないところでそのボタンを押し直したり離したりしてしまう。
    #[error("mouse button {0} is held: release mouse first")]
    ButtonHeld(MouseButton),
}

/// 1 つのコマンドを OS イベントに変換する。`held` を書き換えるのは
/// `hold` / `release` のときだけで、それ以外は読むだけ（押下中の修飾キーは
/// すべてのイベントの flags になる。ただし入力テキストは除く。[`type_events`] を参照）。
///
/// ボタンが押されている間の `click`、`double`、`drag`、`hold mouse` は
/// [`PlanError::ButtonHeld`] で拒否する。これらが自分で行う down/up が、
/// 押されているボタンを離してしまうため。ボタンが押されている間の `move` と
/// `scroll` は drag になる。
///
/// 要素、guide、`open`、入力以外のコマンドは何も計画しない。それらは
/// 別の executor の担当である。
pub fn plan_events(
    cmd: &Command,
    mapping: Option<&Mapping>,
    held: &mut HeldState,
) -> Result<Vec<OsEvent>, PlanError> {
    let flags = held.flags();
    let global = |p: Point| -> Result<GlobalPoint, PlanError> {
        mapping.map(|m| m.to_global(p)).ok_or(PlanError::NoMapping)
    };
    let free_button = || match held.button {
        Some(button) => Err(PlanError::ButtonHeld(button)),
        None => Ok(()),
    };

    match cmd {
        Command::Move { at } => {
            let at = global(*at)?;
            Ok(vec![match held.button {
                Some(button) => OsEvent::MouseDrag { at, button, flags },
                None => OsEvent::MouseMove { at, flags },
            }])
        }
        Command::Click { at, button, count } => {
            let at = global(*at)?;
            free_button()?;
            Ok(click(at, *button, (*count).clamp(1, 3), flags))
        }
        Command::Double { at } => {
            let at = global(*at)?;
            free_button()?;
            Ok(click(at, MouseButton::Left, 2, flags))
        }
        Command::Drag { from, to } => {
            let (from, to) = (global(*from)?, global(*to)?);
            free_button()?;
            Ok(drag(from, to, flags))
        }
        Command::Scroll { at, dx, dy } => {
            let at = global(*at)?;
            Ok(vec![
                match held.button {
                    Some(button) => OsEvent::MouseDrag { at, button, flags },
                    None => OsEvent::MouseMove { at, flags },
                },
                OsEvent::Scroll {
                    at,
                    dx: scroll_lines(*dx),
                    dy: scroll_lines(*dy),
                    flags,
                },
            ])
        }
        Command::Type { text } => Ok(type_events(text, flags)),
        Command::Press { keys } => Ok(press(keys, held)),
        Command::Hold(HoldTarget::Mouse(button)) => {
            free_button()?;
            held.button = Some(*button);
            Ok(vec![OsEvent::MouseDown {
                at: None,
                button: *button,
                click_state: 1,
                flags,
            }])
        }
        Command::Hold(HoldTarget::Key(key)) => {
            if held.keys.contains(key) {
                return Ok(Vec::new());
            }
            held.keys.push(key.clone());
            Ok(vec![OsEvent::KeyDown {
                key: key.clone(),
                flags: held.flags(),
            }])
        }
        Command::Release(ReleaseTarget::Mouse) => Ok(match held.button.take() {
            Some(button) => vec![OsEvent::MouseUp {
                at: None,
                button,
                click_state: 1,
                flags,
            }],
            None => Vec::new(),
        }),
        Command::Release(ReleaseTarget::Key(key)) => {
            let Some(i) = held.keys.iter().position(|k| k == key) else {
                return Ok(Vec::new());
            };
            let key = held.keys.remove(i);
            Ok(vec![OsEvent::KeyUp {
                key,
                flags: held.flags(),
            }])
        }
        Command::Release(ReleaseTarget::All) => Ok(release_all_events(held)),
        Command::Wait { ms } => Ok(vec![OsEvent::Sleep { ms: *ms }]),
        Command::Open { .. }
        | Command::PressElement { .. }
        | Command::TypeElement { .. }
        | Command::FocusElement { .. }
        | Command::Inspect { .. }
        | Command::Say { .. }
        | Command::Note { .. }
        | Command::Task(_)
        | Command::Done { .. }
        | Command::PointAt { .. }
        | Command::PointElement { .. }
        | Command::Circle { .. }
        | Command::Arrow { .. }
        | Command::Highlight { .. }
        | Command::Clear => Ok(Vec::new()),
    }
}

/// 押されているものをすべて離す。先にマウスボタン、次にキーを押した順の
/// 逆で離す。最後に `held` は空になる。
pub fn release_all_events(held: &mut HeldState) -> Vec<OsEvent> {
    let mut events = Vec::new();
    if let Some(button) = held.button.take() {
        events.push(OsEvent::MouseUp {
            at: None,
            button,
            click_state: 1,
            flags: held.flags(),
        });
    }
    while let Some(key) = held.keys.pop() {
        events.push(OsEvent::KeyUp {
            key,
            flags: held.flags(),
        });
    }
    events
}

fn click(at: GlobalPoint, button: MouseButton, count: u8, flags: Modifiers) -> Vec<OsEvent> {
    let mut events = vec![
        OsEvent::MouseMove { at, flags },
        OsEvent::Sleep { ms: HOVER_MS },
    ];
    for n in 1..=count {
        events.push(OsEvent::MouseDown {
            at: Some(at),
            button,
            click_state: n,
            flags,
        });
        events.push(OsEvent::MouseUp {
            at: Some(at),
            button,
            click_state: n,
            flags,
        });
    }
    events
}

fn drag(from: GlobalPoint, to: GlobalPoint, flags: Modifiers) -> Vec<OsEvent> {
    let button = MouseButton::Left;
    let mut events = vec![
        OsEvent::MouseMove { at: from, flags },
        OsEvent::Sleep { ms: HOVER_MS },
        OsEvent::MouseDown {
            at: Some(from),
            button,
            click_state: 1,
            flags,
        },
        OsEvent::Sleep { ms: DRAG_SETTLE_MS },
    ];
    for i in 1..=DRAG_STEPS {
        let t = f64::from(i) / f64::from(DRAG_STEPS);
        // `a*(1-t) + b*t` は t == 1 のとき、ちょうど `b` になる。
        events.push(OsEvent::MouseDrag {
            at: GlobalPoint::new(from.x * (1.0 - t) + to.x * t, from.y * (1.0 - t) + to.y * t),
            button,
            flags,
        });
        events.push(OsEvent::Sleep { ms: DRAG_STEP_MS });
    }
    events.push(OsEvent::MouseUp {
        at: Some(to),
        button,
        click_state: 1,
        flags,
    });
    events
}

/// スクリーンショットのピクセルを OS のスクロール行数に変える。OS は内容が
/// 下へ動く向きを正とするので、「下へスクロール」（正のピクセル）は符号を反転する。
/// 0 でない量は丸めで消えない。最低でも 1 行は動く。
fn scroll_lines(px: i32) -> i32 {
    if px == 0 {
        return 0;
    }
    let lines = -((f64::from(px) / f64::from(SCROLL_PX_PER_LINE)).round() as i32);
    if lines != 0 {
        lines
    } else if px > 0 {
        -1
    } else {
        1
    }
}

/// テキストを、最大 [`TYPE_CHUNK_UNITS`] UTF-16 ユニットの `Unicode` イベントに
/// 分け、チャンクの間に短い間隔を入れる。切れ目は `char` の境界に置くので、
/// サロゲートペアが分断されることはない。
///
/// 改行（`\n`、`\r`、`\r\n`）は本物の Return キー、`\t` は本物の Tab キーとして
/// 送る（[`vsa_types::key_in_text`]）。Unicode の改行は、1 行の入力欄（Web の検索欄など）が
/// 無視するので、送信にならない。プロンプトとゲートも、改行を「Return を押す」と
/// 扱っている。
///
/// 押下中の command、control、option は、入力テキストの flags にしない。
/// テキストは文字として届けるものであり、これらの flags が付くとショートカットとして
/// 届いてしまう（cmd を押したまま `type "q"` すると、アプリが終了する）。
/// テキストの中のキーも同じ flags にする（cmd+return にはしない）。
fn type_events(text: &str, flags: Modifiers) -> Vec<OsEvent> {
    let flags = flags - (Modifiers::CMD | Modifiers::CONTROL | Modifiers::OPTION);
    let mut events = Vec::new();
    // テキストのチャンクかキー 1 つを足す。前に何かあれば、間隔を置く。
    fn push(events: &mut Vec<OsEvent>, unit: Vec<OsEvent>) {
        if !events.is_empty() {
            events.push(OsEvent::Sleep { ms: TYPE_PACE_MS });
        }
        events.extend(unit);
    }
    let mut chunk = String::new();
    let mut units = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(key) = vsa_types::key_in_text(ch) {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if !chunk.is_empty() {
                let text = std::mem::take(&mut chunk);
                push(&mut events, vec![OsEvent::Unicode { text, flags }]);
                units = 0;
            }
            push(
                &mut events,
                vec![
                    OsEvent::KeyDown {
                        key: key.clone(),
                        flags,
                    },
                    OsEvent::KeyUp { key, flags },
                ],
            );
            continue;
        }
        let n = ch.len_utf16();
        if units + n > TYPE_CHUNK_UNITS {
            let text = std::mem::take(&mut chunk);
            push(&mut events, vec![OsEvent::Unicode { text, flags }]);
            units = 0;
        }
        chunk.push(ch);
        units += n;
    }
    if !chunk.is_empty() {
        push(&mut events, vec![OsEvent::Unicode { text: chunk, flags }]);
    }
    events
}

/// 修飾キーを順に押し、メインキーを down/up し、修飾キーを逆順に離す。
/// flags は修飾キーを押すにつれて積み上がり、離すにつれて戻る。
/// すでに押されている修飾キーは、押し直しも離しもしない（ユーザーの押下を
/// 外してしまうため）。その flag は、すべてのイベントにそのまま含まれる。
fn press(keys: &[Key], held: &HeldState) -> Vec<OsEvent> {
    let base = held.flags();
    let mods: Vec<(&Key, Modifiers)> = keys
        .iter()
        .filter_map(|k| k.modifier().map(|m| (k, m)))
        .filter(|(k, _)| !held.keys.contains(k))
        .fold(Vec::new(), |mut acc, (k, m)| {
            // `cmd+cmd+x` は cmd を 1 回だけ押す。
            if !acc.iter().any(|(seen, _)| *seen == k) {
                acc.push((k, m));
            }
            acc
        });
    let all = keys
        .iter()
        .filter_map(Key::modifier)
        .fold(base, |acc, m| acc | m);

    let mut events = Vec::new();
    let mut acc = base;
    for (key, flag) in &mods {
        acc |= *flag;
        events.push(OsEvent::KeyDown {
            key: (*key).clone(),
            flags: acc,
        });
    }
    for key in keys.iter().filter(|k| !k.is_modifier()) {
        events.push(OsEvent::KeyDown {
            key: key.clone(),
            flags: all,
        });
        events.push(OsEvent::KeyUp {
            key: key.clone(),
            flags: all,
        });
    }
    for (key, flag) in mods.iter().rev() {
        acc = (acc - *flag) | (base & *flag);
        events.push(OsEvent::KeyUp {
            key: (*key).clone(),
            flags: acc,
        });
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::{Rect, TaskOp};

    fn m() -> Mapping {
        Mapping {
            shot_w: 1000,
            shot_h: 1000,
            origin_x: 0.0,
            origin_y: 0.0,
            width_pt: 1000.0,
            height_pt: 1000.0,
        }
    }

    /// 1:1 対応のもとで、ピクセル (x, y) の中心のグローバル座標。
    fn g(x: f64, y: f64) -> GlobalPoint {
        GlobalPoint::new(x + 0.5, y + 0.5)
    }

    fn k(name: &str) -> Key {
        Key::canonical(name).expect("canonical key")
    }

    fn plan(cmd: &Command) -> Vec<OsEvent> {
        plan_events(cmd, Some(&m()), &mut HeldState::default()).expect("plan")
    }

    fn plan_held(cmd: &Command, held: &mut HeldState) -> Vec<OsEvent> {
        plan_events(cmd, Some(&m()), held).expect("plan")
    }

    #[test]
    fn move_is_a_single_mouse_move() {
        let ev = plan(&Command::Move {
            at: Point::new(10, 20),
        });
        assert_eq!(
            ev,
            vec![OsEvent::MouseMove {
                at: g(10.0, 20.0),
                flags: Modifiers::empty()
            }]
        );
    }

    #[test]
    fn move_while_button_held_is_a_drag() {
        let mut held = HeldState {
            button: Some(MouseButton::Right),
            ..HeldState::default()
        };
        let ev = plan_held(
            &Command::Move {
                at: Point::new(5, 6),
            },
            &mut held,
        );
        assert_eq!(
            ev,
            vec![OsEvent::MouseDrag {
                at: g(5.0, 6.0),
                button: MouseButton::Right,
                flags: Modifiers::empty()
            }]
        );
    }

    #[test]
    fn click_moves_then_presses_and_releases() {
        let ev = plan(&Command::Click {
            at: Point::new(100, 50),
            button: MouseButton::Right,
            count: 1,
        });
        let at = g(100.0, 50.0);
        let f = Modifiers::empty();
        assert_eq!(
            ev,
            vec![
                OsEvent::MouseMove { at, flags: f },
                OsEvent::Sleep { ms: HOVER_MS },
                OsEvent::MouseDown {
                    at: Some(at),
                    button: MouseButton::Right,
                    click_state: 1,
                    flags: f
                },
                OsEvent::MouseUp {
                    at: Some(at),
                    button: MouseButton::Right,
                    click_state: 1,
                    flags: f
                },
            ]
        );
    }

    #[test]
    fn triple_click_counts_click_state_up() {
        let ev = plan(&Command::Click {
            at: Point::new(1, 1),
            button: MouseButton::Left,
            count: 3,
        });
        assert_eq!(ev.len(), 8);
        let states: Vec<u8> = ev
            .iter()
            .filter_map(|e| match e {
                OsEvent::MouseDown { click_state, .. } => Some(*click_state),
                _ => None,
            })
            .collect();
        assert_eq!(states, vec![1, 2, 3]);
    }

    #[test]
    fn double_is_a_two_press_left_click() {
        let double = plan(&Command::Double {
            at: Point::new(7, 8),
        });
        let click2 = plan(&Command::Click {
            at: Point::new(7, 8),
            button: MouseButton::Left,
            count: 2,
        });
        assert_eq!(double, click2);
        assert_eq!(double.len(), 6);
    }

    #[test]
    fn held_modifiers_become_flags_on_pointer_events() {
        let mut held = HeldState {
            keys: vec![k("shift"), k("cmd")],
            button: None,
        };
        let ev = plan_held(
            &Command::Click {
                at: Point::new(3, 3),
                button: MouseButton::Left,
                count: 1,
            },
            &mut held,
        );
        let want = Modifiers::SHIFT | Modifiers::CMD;
        assert_eq!(ev.len(), 4);
        for e in ev.iter().filter(|e| !e.is_sleep()) {
            let flags = match e {
                OsEvent::MouseMove { flags, .. }
                | OsEvent::MouseDown { flags, .. }
                | OsEvent::MouseUp { flags, .. } => *flags,
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(flags, want);
        }
    }

    #[test]
    fn pointer_commands_need_a_mapping() {
        let at = Point::new(1, 1);
        let cmds = [
            Command::Move { at },
            Command::Click {
                at,
                button: MouseButton::Left,
                count: 1,
            },
            Command::Double { at },
            Command::Drag { from: at, to: at },
            Command::Scroll { at, dx: 0, dy: 10 },
        ];
        for c in cmds {
            assert_eq!(
                plan_events(&c, None, &mut HeldState::default()),
                Err(PlanError::NoMapping),
                "{c:?}"
            );
        }
        // キーボードコマンドは含まない。
        assert!(
            plan_events(
                &Command::Type { text: "x".into() },
                None,
                &mut HeldState::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn drag_interpolates_in_eight_steps_with_pauses() {
        let ev = plan(&Command::Drag {
            from: Point::new(0, 0),
            to: Point::new(80, 160),
        });
        let f = Modifiers::empty();
        let a = g(0.0, 0.0);
        let b = g(80.0, 160.0);
        assert_eq!(ev[0], OsEvent::MouseMove { at: a, flags: f });
        assert_eq!(ev[1], OsEvent::Sleep { ms: HOVER_MS });
        assert_eq!(
            ev[2],
            OsEvent::MouseDown {
                at: Some(a),
                button: MouseButton::Left,
                click_state: 1,
                flags: f
            }
        );
        assert_eq!(ev[3], OsEvent::Sleep { ms: 50 });
        // 準備 4 件 + 8 * (drag, sleep) + up。
        assert_eq!(ev.len(), 4 + 16 + 1);
        for i in 1..=8usize {
            let want = g(10.0 * i as f64, 20.0 * i as f64);
            match &ev[4 + (i - 1) * 2] {
                OsEvent::MouseDrag { at, button, .. } => {
                    assert!((at.x - want.x).abs() < 1e-9, "step {i}: {at:?}");
                    assert!((at.y - want.y).abs() < 1e-9, "step {i}: {at:?}");
                    assert_eq!(*button, MouseButton::Left);
                }
                other => panic!("step {i}: {other:?}"),
            }
            assert_eq!(ev[5 + (i - 1) * 2], OsEvent::Sleep { ms: 12 });
        }
        // 最後の drag は終点にちょうど着地し、そのあとボタンが上がる。
        assert_eq!(
            ev[18],
            OsEvent::MouseDrag {
                at: b,
                button: MouseButton::Left,
                flags: f
            }
        );
        assert_eq!(
            ev[20],
            OsEvent::MouseUp {
                at: Some(b),
                button: MouseButton::Left,
                click_state: 1,
                flags: f
            }
        );
    }

    #[test]
    fn scroll_converts_pixels_to_lines_and_flips_sign() {
        let scroll = |dx, dy| match plan(&Command::Scroll {
            at: Point::new(10, 10),
            dx,
            dy,
        })
        .pop()
        {
            Some(OsEvent::Scroll { dx, dy, .. }) => (dx, dy),
            other => panic!("{other:?}"),
        };
        assert_eq!(scroll(0, 400), (0, -10));
        assert_eq!(scroll(0, -400), (0, 10));
        assert_eq!(scroll(120, 0), (-3, 0));
        assert_eq!(scroll(-80, 0), (2, 0));
        // 小さくても 0 でない量は、1 行は動く。
        assert_eq!(scroll(0, 5), (0, -1));
        assert_eq!(scroll(0, -5), (0, 1));
        assert_eq!(scroll(3, -3), (-1, 1));
        assert_eq!(scroll(0, 0), (0, 0));
        // 丸めは最も近い行へ。半端な値は 0 から遠い側へ丸める。
        assert_eq!(scroll(0, 60), (0, -2));
        assert_eq!(scroll(0, 59), (0, -1));
    }

    #[test]
    fn scroll_moves_the_pointer_first() {
        let ev = plan(&Command::Scroll {
            at: Point::new(10, 20),
            dx: 0,
            dy: 40,
        });
        assert_eq!(ev.len(), 2);
        assert!(matches!(&ev[0], OsEvent::MouseMove { at, .. } if *at == g(10.0, 20.0)));
        assert!(matches!(&ev[1], OsEvent::Scroll { at, .. } if *at == g(10.0, 20.0)));
    }

    fn texts(events: &[OsEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                OsEvent::Unicode { text, .. } => Some(text.clone()),
                OsEvent::Sleep { ms } if *ms == TYPE_PACE_MS => None,
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn short_text_is_one_event() {
        let ev = plan(&Command::Type {
            text: "hello".into(),
        });
        assert_eq!(texts(&ev), vec!["hello"]);
    }

    #[test]
    fn empty_text_plans_nothing() {
        assert!(plan(&Command::Type { text: "".into() }).is_empty());
    }

    #[test]
    fn long_ascii_splits_at_twenty_units() {
        let text = "a".repeat(45);
        let chunks = texts(&plan(&Command::Type { text: text.clone() }));
        assert_eq!(
            chunks.iter().map(|c| c.len()).collect::<Vec<_>>(),
            [20, 20, 5]
        );
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn emoji_never_split_across_chunks() {
        // 19 ユニットのあとに 2 ユニットの絵文字が来る。絵文字は次のチャンクの先頭になる。
        let text = format!("{}😀tail", "a".repeat(19));
        let chunks = texts(&plan(&Command::Type { text: text.clone() }));
        assert_eq!(chunks[0], "a".repeat(19));
        assert!(chunks[1].starts_with('😀'));
        assert_eq!(chunks.concat(), text);
        for c in &chunks {
            assert!(c.encode_utf16().count() <= 20);
        }
    }

    #[test]
    fn emoji_run_fills_chunks_exactly() {
        let text = "😀".repeat(25); // 50 ユニット
        let chunks = texts(&plan(&Command::Type { text: text.clone() }));
        let sizes: Vec<usize> = chunks.iter().map(|c| c.encode_utf16().count()).collect();
        assert_eq!(sizes, [20, 20, 10]);
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn japanese_text_chunks_by_utf16_units() {
        // BMP のかな・漢字は 1 文字 1 ユニット。25 文字 -> 20 + 5。
        let text = "こんにちは世界、今日はいい天気ですね。散歩に行きましょう";
        let n = text.chars().count();
        let chunks = texts(&plan(&Command::Type { text: text.into() }));
        assert_eq!(chunks.concat(), text);
        assert_eq!(chunks[0].chars().count(), 20);
        assert_eq!(chunks.iter().map(|c| c.chars().count()).sum::<usize>(), n);
        // 補助面の漢字（各 2 ユニット）が混ざる場合。
        let mixed = "𠮷野家で𩸽を食べる、𠮟られた。";
        let chunks = texts(&plan(&Command::Type { text: mixed.into() }));
        assert_eq!(chunks.concat(), mixed);
        for c in &chunks {
            assert!(c.encode_utf16().count() <= 20);
        }
    }

    #[test]
    fn type_carries_held_shift_but_not_shortcut_modifiers() {
        let mut held = HeldState {
            keys: vec![k("shift")],
            button: None,
        };
        let ev = plan_held(&Command::Type { text: "A".into() }, &mut held);
        assert_eq!(
            ev,
            vec![OsEvent::Unicode {
                text: "A".into(),
                flags: Modifiers::SHIFT
            }]
        );
    }

    #[test]
    fn newline_in_text_is_a_real_return_key() {
        // Web の検索欄は Unicode の改行を無視する。改行は本物の Return で送る。
        let ev = plan(&Command::Type {
            text: "みどり公園\n".into(),
        });
        let no_flags = Modifiers::empty();
        assert_eq!(
            ev,
            vec![
                OsEvent::Unicode {
                    text: "みどり公園".into(),
                    flags: no_flags
                },
                OsEvent::Sleep { ms: TYPE_PACE_MS },
                down("return", no_flags),
                up("return", no_flags),
            ]
        );
        // 表示は送ったとおりになる（改行の文字は Unicode に残らない）。
        let shown: Vec<String> = ev
            .iter()
            .filter(|e| !e.is_sleep())
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            shown,
            [
                "unicode(\"みどり公園\")",
                "key_down(return)",
                "key_up(return)"
            ]
        );
    }

    #[test]
    fn crlf_cr_and_tab_become_keys_between_text_segments() {
        let ev = plan(&Command::Type {
            text: "a\r\nb\rc\td\n\n".into(),
        });
        let keys: Vec<String> = ev
            .iter()
            .filter_map(|e| match e {
                OsEvent::Unicode { text, .. } => Some(format!("text:{text}")),
                OsEvent::KeyDown { key, .. } => Some(format!("down:{}", key.name())),
                OsEvent::KeyUp { key, .. } => Some(format!("up:{}", key.name())),
                _ => None,
            })
            .collect();
        assert_eq!(
            keys,
            [
                "text:a",
                "down:return",
                "up:return",
                "text:b",
                "down:return",
                "up:return",
                "text:c",
                "down:tab",
                "up:tab",
                "text:d",
                "down:return",
                "up:return",
                "down:return",
                "up:return",
            ]
        );
        // どの 2 つの単位（テキストかキー）の間にも、短い間隔を置く。
        assert!(!ev.first().is_some_and(OsEvent::is_sleep));
        assert!(!ev.last().is_some_and(OsEvent::is_sleep));
    }

    #[test]
    fn return_in_text_keeps_shift_but_never_shortcut_modifiers() {
        let mut held = HeldState {
            keys: vec![k("cmd"), k("shift")],
            button: None,
        };
        let ev = plan_held(&Command::Type { text: "\n".into() }, &mut held);
        assert_eq!(
            ev,
            vec![
                down("return", Modifiers::SHIFT),
                up("return", Modifiers::SHIFT)
            ]
        );
    }

    fn down(key: &str, flags: Modifiers) -> OsEvent {
        OsEvent::KeyDown { key: k(key), flags }
    }
    fn up(key: &str, flags: Modifiers) -> OsEvent {
        OsEvent::KeyUp { key: k(key), flags }
    }

    #[test]
    fn plain_key_press_has_no_flags() {
        let ev = plan(&Command::Press {
            keys: vec![k("return")],
        });
        assert_eq!(
            ev,
            vec![
                down("return", Modifiers::empty()),
                up("return", Modifiers::empty())
            ]
        );
    }

    #[test]
    fn combo_presses_modifiers_in_order_and_releases_in_reverse() {
        let ev = plan(&Command::Press {
            keys: vec![k("cmd"), k("shift"), k("t")],
        });
        let c = Modifiers::CMD;
        let cs = Modifiers::CMD | Modifiers::SHIFT;
        assert_eq!(
            ev,
            vec![
                down("cmd", c),
                down("shift", cs),
                down("t", cs),
                up("t", cs),
                up("shift", c),
                up("cmd", Modifiers::empty()),
            ]
        );
    }

    #[test]
    fn modifier_only_press_taps_the_modifier() {
        let ev = plan(&Command::Press {
            keys: vec![k("shift")],
        });
        assert_eq!(
            ev,
            vec![
                down("shift", Modifiers::SHIFT),
                up("shift", Modifiers::empty())
            ]
        );
    }

    #[test]
    fn press_adds_to_held_modifier_flags_without_retapping_them() {
        let mut held = HeldState {
            keys: vec![k("cmd")],
            button: None,
        };
        let ev = plan_held(
            &Command::Press {
                keys: vec![k("cmd"), k("shift"), k("4")],
            },
            &mut held,
        );
        let cs = Modifiers::CMD | Modifiers::SHIFT;
        assert_eq!(
            ev,
            vec![
                down("shift", cs),
                down("4", cs),
                up("4", cs),
                up("shift", Modifiers::CMD),
            ]
        );
        // 押されているキーは、計画では変わらない。
        assert_eq!(held.keys, vec![k("cmd")]);
    }

    #[test]
    fn press_with_held_shift_flags_plain_key() {
        let mut held = HeldState {
            keys: vec![k("shift")],
            button: None,
        };
        let ev = plan_held(
            &Command::Press {
                keys: vec![k("left")],
            },
            &mut held,
        );
        assert_eq!(
            ev,
            vec![down("left", Modifiers::SHIFT), up("left", Modifiers::SHIFT)]
        );
    }

    #[test]
    fn right_modifier_sets_the_shared_flag() {
        let ev = plan(&Command::Press {
            keys: vec![k("rightcmd"), k("c")],
        });
        assert_eq!(ev[0], down("rightcmd", Modifiers::CMD));
        assert_eq!(ev[1], down("c", Modifiers::CMD));
    }

    #[test]
    fn hold_key_updates_held_and_flags() {
        let mut held = HeldState::default();
        let ev = plan_held(&Command::Hold(HoldTarget::Key(k("shift"))), &mut held);
        assert_eq!(ev, vec![down("shift", Modifiers::SHIFT)]);
        assert_eq!(held.keys, vec![k("shift")]);
        let ev = plan_held(&Command::Hold(HoldTarget::Key(k("cmd"))), &mut held);
        assert_eq!(ev, vec![down("cmd", Modifiers::SHIFT | Modifiers::CMD)]);
        // もう一度 hold しても何も起きない。
        assert!(plan_held(&Command::Hold(HoldTarget::Key(k("cmd"))), &mut held).is_empty());
        assert_eq!(held.keys.len(), 2);
    }

    #[test]
    fn hold_non_modifier_key_has_no_flags() {
        let mut held = HeldState::default();
        let ev = plan_held(&Command::Hold(HoldTarget::Key(k("down"))), &mut held);
        assert_eq!(ev, vec![down("down", Modifiers::empty())]);
    }

    #[test]
    fn release_key_removes_it_and_reports_remaining_flags() {
        let mut held = HeldState {
            keys: vec![k("shift"), k("cmd")],
            button: None,
        };
        let ev = plan_held(&Command::Release(ReleaseTarget::Key(k("cmd"))), &mut held);
        assert_eq!(ev, vec![up("cmd", Modifiers::SHIFT)]);
        assert_eq!(held.keys, vec![k("shift")]);
        // 押されていないものを release しても何も起きない。
        assert!(plan_held(&Command::Release(ReleaseTarget::Key(k("cmd"))), &mut held).is_empty());
    }

    #[test]
    fn hold_and_release_mouse() {
        let mut held = HeldState::default();
        let ev = plan_held(
            &Command::Hold(HoldTarget::Mouse(MouseButton::Middle)),
            &mut held,
        );
        assert_eq!(
            ev,
            vec![OsEvent::MouseDown {
                at: None,
                button: MouseButton::Middle,
                click_state: 1,
                flags: Modifiers::empty()
            }]
        );
        assert_eq!(held.button, Some(MouseButton::Middle));
        // 2 回目の hold は拒否され、何も変わらない。
        assert_eq!(
            plan_events(
                &Command::Hold(HoldTarget::Mouse(MouseButton::Left)),
                Some(&m()),
                &mut held
            ),
            Err(PlanError::ButtonHeld(MouseButton::Middle))
        );
        assert_eq!(held.button, Some(MouseButton::Middle));

        let ev = plan_held(&Command::Release(ReleaseTarget::Mouse), &mut held);
        assert_eq!(
            ev,
            vec![OsEvent::MouseUp {
                at: None,
                button: MouseButton::Middle,
                click_state: 1,
                flags: Modifiers::empty()
            }]
        );
        assert_eq!(held.button, None);
        assert!(plan_held(&Command::Release(ReleaseTarget::Mouse), &mut held).is_empty());
    }

    #[test]
    fn release_all_lifts_button_then_keys_in_reverse() {
        let mut held = HeldState {
            keys: vec![k("shift"), k("cmd")],
            button: Some(MouseButton::Left),
        };
        let ev = plan_held(&Command::Release(ReleaseTarget::All), &mut held);
        assert_eq!(
            ev,
            vec![
                OsEvent::MouseUp {
                    at: None,
                    button: MouseButton::Left,
                    click_state: 1,
                    flags: Modifiers::SHIFT | Modifiers::CMD
                },
                up("cmd", Modifiers::SHIFT),
                up("shift", Modifiers::empty()),
            ]
        );
        assert!(held.is_empty());
        assert!(release_all_events(&mut held).is_empty());
    }

    #[test]
    fn wait_is_a_sleep() {
        assert_eq!(
            plan(&Command::Wait { ms: 750 }),
            vec![OsEvent::Sleep { ms: 750 }]
        );
    }

    #[test]
    fn non_input_commands_plan_to_nothing() {
        let at = Point::new(1, 1);
        let cmds = vec![
            Command::Say { text: "hi".into() },
            Command::Note { text: "n".into() },
            Command::Done {
                summary: "ok".into(),
            },
            Command::Task(TaskOp::Add { text: "t".into() }),
            Command::Task(TaskOp::Done { id: 1 }),
            Command::Inspect {
                rect: Rect::new(0, 0, 10, 10),
            },
            Command::Open {
                name: "Safari".into(),
            },
            Command::PressElement { id: 1 },
            Command::TypeElement {
                id: 1,
                text: "x".into(),
            },
            Command::FocusElement { id: 1 },
            Command::PointAt { at, label: None },
            Command::PointElement { id: 2, label: None },
            Command::Circle {
                center: at,
                radius: 4,
            },
            Command::Arrow { from: at, to: at },
            Command::Highlight {
                rect: Rect::new(0, 0, 1, 1),
            },
            Command::Clear,
        ];
        for c in cmds {
            let mut held = HeldState::default();
            assert!(
                plan_events(&c, Some(&m()), &mut held)
                    .expect("plan")
                    .is_empty(),
                "{c:?}"
            );
            assert!(held.is_empty());
        }
    }

    #[test]
    fn non_hold_commands_leave_held_alone() {
        let mut held = HeldState {
            keys: vec![k("shift")],
            button: Some(MouseButton::Left),
        };
        let before = held.clone();
        plan_held(&Command::Press { keys: vec![k("a")] }, &mut held);
        plan_held(
            &Command::Move {
                at: Point::new(1, 1),
            },
            &mut held,
        );
        // 拒否された click も、同じく何も変えない。
        assert!(
            plan_events(
                &Command::Click {
                    at: Point::new(1, 1),
                    button: MouseButton::Left,
                    count: 1,
                },
                Some(&m()),
                &mut held,
            )
            .is_err()
        );
        assert_eq!(held, before);
    }

    // ---- 境界ケース ----

    /// ホバーの間隔は、move と press の間にあり、計画に含まれる。
    #[test]
    fn hover_pause_is_planned_before_mouse_down() {
        for cmd in [
            Command::Click {
                at: Point::new(1, 1),
                button: MouseButton::Left,
                count: 2,
            },
            Command::Double {
                at: Point::new(1, 1),
            },
            Command::Drag {
                from: Point::new(1, 1),
                to: Point::new(9, 9),
            },
        ] {
            let ev = plan(&cmd);
            assert!(matches!(ev[0], OsEvent::MouseMove { .. }), "{cmd:?}");
            assert_eq!(ev[1], OsEvent::Sleep { ms: HOVER_MS }, "{cmd:?}");
            assert!(matches!(ev[2], OsEvent::MouseDown { .. }), "{cmd:?}");
            // 待つのは最初の press だけ。この間隔はホバーのためのもので、
            // ダブルクリックのタイミングのためではない。
            assert_eq!(ev.iter().filter(|e| e.is_sleep()).count(), {
                if matches!(cmd, Command::Drag { .. }) {
                    1 + 1 + 8
                } else {
                    1
                }
            });
        }
    }

    /// ボタンが押されている間の click、double、drag、2 回目の hold は、
    /// エージェントの知らないところでそのボタンを押し直したり離したりするので拒否する。
    #[test]
    fn pointer_commands_are_refused_while_a_button_is_held() {
        let at = Point::new(1, 1);
        for cmd in [
            Command::Click {
                at,
                button: MouseButton::Left,
                count: 1,
            },
            Command::Double { at },
            Command::Drag { from: at, to: at },
            Command::Hold(HoldTarget::Mouse(MouseButton::Left)),
        ] {
            let mut held = HeldState {
                button: Some(MouseButton::Right),
                ..HeldState::default()
            };
            assert_eq!(
                plan_events(&cmd, Some(&m()), &mut held),
                Err(PlanError::ButtonHeld(MouseButton::Right)),
                "{cmd:?}"
            );
            assert_eq!(held.button, Some(MouseButton::Right));
        }
        let msg = PlanError::ButtonHeld(MouseButton::Right).to_string();
        assert!(msg.contains("release mouse first"), "{msg}");
    }

    /// scroll は先にポインタを動かす。
    /// ボタンが押されている間は、その移動が drag になる。
    #[test]
    fn scroll_while_a_button_is_held_drags_to_the_spot() {
        let mut held = HeldState {
            button: Some(MouseButton::Left),
            ..HeldState::default()
        };
        let ev = plan_held(
            &Command::Scroll {
                at: Point::new(3, 4),
                dx: 0,
                dy: 40,
            },
            &mut held,
        );
        assert!(matches!(
            &ev[0],
            OsEvent::MouseDrag {
                button: MouseButton::Left,
                ..
            }
        ));
    }

    /// 押下中の command、control、option は、入力テキストの
    /// flags にならない。shift は引き続き flags になる。
    #[test]
    fn typed_text_never_carries_shortcut_modifiers() {
        let mut held = HeldState {
            keys: vec![k("cmd"), k("control"), k("option"), k("shift")],
            button: None,
        };
        let ev = plan_held(&Command::Type { text: "qw".into() }, &mut held);
        assert_eq!(
            ev,
            vec![OsEvent::Unicode {
                text: "qw".into(),
                flags: Modifiers::SHIFT
            }]
        );
    }

    /// 長いテキストは間隔を置いて送り、最後のチャンクのあとには間隔を入れない。
    #[test]
    fn text_chunks_are_paced() {
        let ev = plan(&Command::Type {
            text: "a".repeat(45),
        });
        assert_eq!(ev.len(), 5);
        for (i, e) in ev.iter().enumerate() {
            assert_eq!(e.is_sleep(), i % 2 == 1, "{i}: {e:?}");
        }
        assert!(matches!(ev[4], OsEvent::Unicode { .. }));
        assert_eq!(ev[1], OsEvent::Sleep { ms: TYPE_PACE_MS });
        // チャンクが 1 つなら、間隔はまったくない。
        assert_eq!(plan(&Command::Type { text: "hi".into() }).len(), 1);
    }

    /// 1 回の press で同じ修飾キーが繰り返されても、押して離すのは 1 回だけ。
    /// これで、イベントが押下状態の追跡と一致する。
    #[test]
    fn repeated_modifier_in_a_press_is_pressed_once() {
        let ev = plan(&Command::Press {
            keys: vec![k("cmd"), k("cmd"), k("x")],
        });
        let downs = ev
            .iter()
            .filter(|e| matches!(e, OsEvent::KeyDown { key, .. } if *key == k("cmd")))
            .count();
        let ups = ev
            .iter()
            .filter(|e| matches!(e, OsEvent::KeyUp { key, .. } if *key == k("cmd")))
            .count();
        assert_eq!((downs, ups), (1, 1));
    }
}
