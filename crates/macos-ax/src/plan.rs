//! Deciding how the Background executor carries out a command, and the
//! blocking accessibility steps it uses. All platform-free.

use std::time::{Duration, Instant};

use vsa_types::{Command, HeldState, Point, StopFlag};

use crate::node::{
    AttrValue, AxNode, CONTAINER_ROLES, attr, frame_from, is_press_role, is_secure, is_text_role,
};
use crate::table::app_windows;

/// How one command is carried out.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Route {
    /// Not an accessibility job: hand the command to the fallback sink as
    /// it is (say, note, task, done, inspect, wait, and pointer or keyboard
    /// commands without an AX equivalent).
    Delegate,
    Open(String),
    /// Guide-mode drawing: not this executor's.
    Guide,
    Element(ElementOp),
    /// A pixel or keyboard command with an AX shortcut: try it first, else
    /// hand the command to the fallback.
    Pixel(AxAttempt),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ElementOp {
    Press(u32),
    Focus(u32),
    Type(u32, String),
}

/// An accessibility shortcut for a pixel command.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AxAttempt {
    /// Left single click: press or focus the element under the point.
    Click(Point),
    /// Insert text into the focused field.
    Insert(String),
    /// A single key with an AX equivalent on the focused element.
    KeyAction(&'static str),
}

/// The AX action a single unmodified key maps to.
pub(crate) fn key_action(key: &str) -> Option<&'static str> {
    match key {
        "return" => Some(attr::CONFIRM),
        "escape" => Some(attr::CANCEL),
        _ => None,
    }
}

pub(crate) fn route(cmd: &Command, held: &HeldState) -> Route {
    let plain = held.is_empty();
    match cmd {
        Command::Say { .. }
        | Command::Note { .. }
        | Command::Task(_)
        | Command::Done { .. }
        | Command::Inspect { .. }
        | Command::Wait { .. } => Route::Delegate,
        Command::Open { name } => Route::Open(name.clone()),
        Command::PointAt { .. }
        | Command::PointElement { .. }
        | Command::Circle { .. }
        | Command::Arrow { .. }
        | Command::Highlight { .. }
        | Command::Clear => Route::Guide,
        Command::PressElement { id } => Route::Element(ElementOp::Press(*id)),
        Command::FocusElement { id } => Route::Element(ElementOp::Focus(*id)),
        Command::TypeElement { id, text } => Route::Element(ElementOp::Type(*id, text.clone())),
        Command::Click {
            at,
            button: vsa_types::MouseButton::Left,
            count: 1,
        } if plain => Route::Pixel(AxAttempt::Click(*at)),
        Command::Type { text } if plain && !text.is_empty() => {
            Route::Pixel(AxAttempt::Insert(text.clone()))
        }
        Command::Press { keys } if plain => match keys.as_slice() {
            [k] => key_action(k.name())
                .map(|a| Route::Pixel(AxAttempt::KeyAction(a)))
                .unwrap_or(Route::Delegate),
            _ => Route::Delegate,
        },
        Command::Move { .. }
        | Command::Click { .. }
        | Command::Double { .. }
        | Command::Drag { .. }
        | Command::Scroll { .. }
        | Command::Type { .. }
        | Command::Press { .. }
        | Command::Hold(_)
        | Command::Release(_) => Route::Delegate,
    }
}

/// What an AX click does to the element it found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClickKind {
    Press,
    Focus,
}

/// The smallest element under a global point. The app's own hit test comes
/// first; a hit that does not hold the point is ignored (inactive apps can
/// answer with their menu bar), and a hit on a container is refined by
/// walking down. Password fields may be found (their role and frame only
/// are read) but are never descended into.
///
/// Bounded (review X-M8): at most `max_nodes` nodes, and no node is read
/// after `deadline`; when a bound is hit the best node so far is returned.
/// A node costs one call (role, subrole and frame together), plus one for
/// its children when it holds the point.
pub(crate) fn deepest_at<N: AxNode>(
    app: &N,
    x: f64,
    y: f64,
    max_nodes: usize,
    deadline: Instant,
) -> Option<N> {
    let hit = app.element_at(x, y).and_then(|h| {
        let v = h
            .read_attrs(&[attr::ROLE, attr::POSITION, attr::SIZE])
            .ok()?;
        let role = v.first().and_then(AttrValue::text).unwrap_or_default();
        let holds = match (v.get(1), v.get(2)) {
            (Some(p), Some(s)) => frame_from(p, s).is_some_and(|f| f.contains(x, y)),
            _ => false,
        };
        (role == "AXApplication" || holds).then_some((h, role))
    });
    if let Some((h, role)) = &hit
        && !CONTAINER_ROLES.contains(&role.as_str())
    {
        return Some(h.clone());
    }
    let roots = match hit {
        Some((h, role)) if role != "AXApplication" => vec![h],
        _ => app_windows(app),
    };
    let mut stack: Vec<N> = roots;
    let mut best: Option<(N, f64)> = None;
    let mut seen = 0usize;
    while let Some(n) = stack.pop() {
        if seen >= max_nodes || Instant::now() >= deadline {
            break;
        }
        seen += 1;
        let Ok(v) = n.read_attrs(&[attr::ROLE, attr::SUBROLE, attr::POSITION, attr::SIZE]) else {
            continue;
        };
        let text = |i: usize| v.get(i).and_then(AttrValue::text).unwrap_or_default();
        let frame = match (v.get(2), v.get(3)) {
            (Some(p), Some(s)) => frame_from(p, s),
            _ => None,
        };
        let Some(f) = frame.filter(|f| f.contains(x, y)) else {
            continue;
        };
        let area = f.area();
        if best.as_ref().is_none_or(|(_, a)| area <= *a) {
            best = Some((n.clone(), area));
        }
        if !is_secure(&text(0), &text(1)) && Instant::now() < deadline {
            stack.extend(n.nodes_attr(attr::CHILDREN));
        }
    }
    best.map(|(n, _)| n)
}

/// Walk up from a hit (at most four levels) to something a left click can
/// press or focus.
pub(crate) fn click_target<N: AxNode>(hit: &N) -> Option<(N, ClickKind)> {
    let mut node = Some(hit.clone());
    for _ in 0..4 {
        let n = node?;
        let role = n.role();
        if is_text_role(&role) || n.secure() {
            return Some((n, ClickKind::Focus));
        }
        if is_press_role(&role) && n.actions().iter().any(|a| a == attr::PRESS) {
            return Some((n, ClickKind::Press));
        }
        node = n.node_attr(attr::PARENT);
    }
    None
}

/// Give keyboard focus to a node.
pub(crate) fn focus<N: AxNode>(n: &N) -> bool {
    n.set_bool(attr::FOCUSED, true)
}

fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\u{A0}', " ")
}

/// True when `after` shows `text` inserted into `before`, allowing editor
/// normalisation (line endings, non-breaking spaces, a trailing newline from
/// rich editors). With `require_more`, a field that already held the text
/// must now hold it once more (a whole-value write can echo the old value).
pub(crate) fn did_insert(text: &str, before: &str, after: &str, require_more: bool) -> bool {
    let t = normalize(text);
    if t.is_empty() {
        return false;
    }
    let b = normalize(before);
    let a = normalize(after);
    if a == b || !a.contains(&t) {
        return false;
    }
    if require_more && b.contains(&t) {
        return a.matches(&t).count() > b.matches(&t).count();
    }
    true
}

/// The whole value to write when the selection cannot be replaced. Rich
/// editors report "\n" for an empty field; that sentinel is dropped.
pub(crate) fn appended_value(before: &str, text: &str) -> String {
    if (before == "\n" || before == "\r\n") && !text.starts_with('\n') {
        text.to_owned()
    } else {
        format!("{before}{text}")
    }
}

/// How an AX insert went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Insert {
    /// The field's value shows the text.
    Verified,
    /// No write was accepted: nothing changed, events may type instead.
    NotPossible,
    /// A write was accepted but the value never showed the text. Typing
    /// with events now could insert it twice, so the caller reports an
    /// error instead.
    Unconfirmed,
    /// The kill switch was set before a write; nothing more was written.
    Stopped,
}

/// Poll `field`'s value until it shows the insert or `settle` passes.
fn wait_insert<N: AxNode>(
    field: &N,
    text: &str,
    before: &str,
    require_more: bool,
    settle: Duration,
) -> bool {
    let deadline = Instant::now() + settle;
    loop {
        let after = field.string_attr(attr::VALUE).unwrap_or_default();
        if did_insert(text, before, &after, require_more) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Insert `text` into a text field through AX and confirm the value
/// changed: first replace the selection (inserts at the caret, like
/// typing), else write the whole value. Never used on a password field,
/// whose value must not be read. `stop` is checked before each write.
pub(crate) fn ax_insert<N: AxNode>(
    field: &N,
    text: &str,
    settle: Duration,
    stop: &StopFlag,
) -> Insert {
    if text.is_empty() || field.secure() || !is_text_role(&field.role()) {
        return Insert::NotPossible;
    }
    let before = field.string_attr(attr::VALUE).unwrap_or_default();
    let mut accepted = false;
    let settable = field.is_settable(attr::SELECTED_TEXT);
    if settable && stop.is_stopped() {
        return Insert::Stopped;
    }
    if settable && field.set_string(attr::SELECTED_TEXT, text) {
        accepted = true;
        if wait_insert(field, text, &before, false, settle) {
            return Insert::Verified;
        }
        // The write may have landed after all; do not add it a second time.
        let now = field.string_attr(attr::VALUE).unwrap_or_default();
        if normalize(&now) != normalize(&before) {
            return Insert::Unconfirmed;
        }
    }
    let next = appended_value(&before, text);
    let settable = field.is_settable(attr::VALUE);
    if settable && stop.is_stopped() {
        return Insert::Stopped;
    }
    if settable && field.set_string(attr::VALUE, &next) {
        accepted = true;
        if wait_insert(field, text, &before, true, settle) {
            return Insert::Verified;
        }
    }
    if accepted {
        Insert::Unconfirmed
    } else {
        Insert::NotPossible
    }
}

/// The text field typing should go to: the app's focused element, else the
/// field we focused last. Password fields are excluded (their value cannot
/// be verified without reading it); events type into them instead.
pub(crate) fn typing_target<N: AxNode>(app: &N, last_focused: Option<&N>) -> Option<N> {
    let usable = |n: &N| is_text_role(&n.role()) && !n.secure();
    if let Some(f) = app.node_attr(attr::FOCUSED_ELEMENT) {
        return usable(&f).then_some(f);
    }
    last_focused.filter(|n| usable(n)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeTree, NodeSpec};
    use vsa_types::{HoldTarget, Key, MouseButton, ReleaseTarget};

    fn key(k: &str) -> Key {
        Key::canonical(k).unwrap_or_else(|| panic!("bad key {k}"))
    }

    #[test]
    fn routes_commands() {
        let free = HeldState::default();
        let shift = HeldState {
            keys: vec![key("shift")],
            button: None,
        };
        let p = Point::new(3, 4);
        let cases: Vec<(Command, &HeldState, Route)> = vec![
            (Command::Say { text: "hi".into() }, &free, Route::Delegate),
            (
                Command::Done {
                    summary: "x".into(),
                },
                &free,
                Route::Delegate,
            ),
            (
                Command::Inspect {
                    rect: vsa_types::Rect::new(0, 0, 1, 1),
                },
                &free,
                Route::Delegate,
            ),
            (Command::Wait { ms: 50 }, &free, Route::Delegate),
            (
                Command::Open {
                    name: "Notes".into(),
                },
                &free,
                Route::Open("Notes".into()),
            ),
            (Command::Clear, &free, Route::Guide),
            (Command::PointAt { at: p, label: None }, &free, Route::Guide),
            (
                Command::PressElement { id: 3 },
                &free,
                Route::Element(ElementOp::Press(3)),
            ),
            (
                Command::FocusElement { id: 4 },
                &shift,
                Route::Element(ElementOp::Focus(4)),
            ),
            (
                Command::TypeElement {
                    id: 5,
                    text: "a".into(),
                },
                &free,
                Route::Element(ElementOp::Type(5, "a".into())),
            ),
            (
                Command::Click {
                    at: p,
                    button: MouseButton::Left,
                    count: 1,
                },
                &free,
                Route::Pixel(AxAttempt::Click(p)),
            ),
            (
                Command::Click {
                    at: p,
                    button: MouseButton::Left,
                    count: 1,
                },
                &shift,
                Route::Delegate,
            ),
            (
                Command::Click {
                    at: p,
                    button: MouseButton::Right,
                    count: 1,
                },
                &free,
                Route::Delegate,
            ),
            (
                Command::Click {
                    at: p,
                    button: MouseButton::Left,
                    count: 2,
                },
                &free,
                Route::Delegate,
            ),
            (Command::Double { at: p }, &free, Route::Delegate),
            (
                Command::Type { text: "hey".into() },
                &free,
                Route::Pixel(AxAttempt::Insert("hey".into())),
            ),
            (
                Command::Type { text: "hey".into() },
                &shift,
                Route::Delegate,
            ),
            (
                Command::Press {
                    keys: vec![key("return")],
                },
                &free,
                Route::Pixel(AxAttempt::KeyAction("AXConfirm")),
            ),
            (
                Command::Press {
                    keys: vec![key("escape")],
                },
                &free,
                Route::Pixel(AxAttempt::KeyAction("AXCancel")),
            ),
            (
                Command::Press {
                    keys: vec![key("tab")],
                },
                &free,
                Route::Delegate,
            ),
            (
                Command::Press {
                    keys: vec![key("cmd"), key("return")],
                },
                &free,
                Route::Delegate,
            ),
            (
                Command::Press {
                    keys: vec![key("return")],
                },
                &shift,
                Route::Delegate,
            ),
            (
                Command::Hold(HoldTarget::Key(key("shift"))),
                &free,
                Route::Delegate,
            ),
            (Command::Release(ReleaseTarget::All), &free, Route::Delegate),
            (
                Command::Scroll {
                    at: p,
                    dx: 0,
                    dy: 5,
                },
                &free,
                Route::Delegate,
            ),
        ];
        for (cmd, held, want) in cases {
            assert_eq!(route(&cmd, held), want, "{cmd:?}");
        }
    }

    #[test]
    fn insert_verification() {
        assert!(did_insert("hi", "", "hi", false));
        assert!(did_insert("hi", "a", "ahi", false));
        assert!(!did_insert("hi", "a", "a", false));
        assert!(!did_insert("", "a", "ab", false));
        assert!(did_insert("a b", "", "a\u{A0}b", false));
        assert!(did_insert("x\ny", "", "x\r\ny", false));
        assert!(did_insert("hi", "\n", "hi\n", false));
        // Already present: a whole-value write must add one more.
        assert!(!did_insert("hi", "hi", "hi ", true));
        assert!(did_insert("hi", "hi", "hihi", true));
        assert!(did_insert("hi", "hi", "hi ", false));
    }

    #[test]
    fn appended_value_drops_the_empty_editor_sentinel() {
        assert_eq!(appended_value("\n", "abc"), "abc");
        assert_eq!(appended_value("\r\n", "abc"), "abc");
        assert_eq!(appended_value("\n", "\nabc"), "\n\nabc");
        assert_eq!(appended_value("x", "abc"), "xabc");
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    fn settle() -> Duration {
        Duration::from_millis(30)
    }

    #[test]
    fn ax_insert_prefers_the_selection_and_verifies() {
        let tree = FakeTree::new();
        let f = tree.add(NodeSpec::new("AXTextField").value("ab").editable());
        assert_eq!(
            ax_insert(&tree.node(f), "cd", settle(), &StopFlag::new()),
            Insert::Verified
        );
        assert_eq!(tree.string(f, "AXValue").as_deref(), Some("abcd"));
        assert!(
            tree.sets()
                .iter()
                .all(|(_, name, _)| name == "AXSelectedText")
        );
    }

    #[test]
    fn ax_insert_falls_back_to_the_whole_value() {
        // Only the whole value is writable; an empty rich editor reports "\n".
        let tree = FakeTree::new();
        let f = tree.add(NodeSpec::new("AXTextArea").value("\n").value_writable());
        assert_eq!(
            ax_insert(&tree.node(f), "x", settle(), &StopFlag::new()),
            Insert::Verified
        );
        assert_eq!(tree.string(f, "AXValue").as_deref(), Some("x"));
        assert_eq!(tree.sets(), vec![(f, "AXValue".to_owned(), "x".to_owned())]);
    }

    #[test]
    fn ax_insert_reports_unconfirmed_and_not_possible() {
        let tree = FakeTree::new();
        // Accepts writes but nothing changes.
        let dead = tree.add(
            NodeSpec::new("AXTextField")
                .value("v")
                .settable("AXSelectedText")
                .settable("AXValue"),
        );
        assert_eq!(
            ax_insert(&tree.node(dead), "x", settle(), &StopFlag::new()),
            Insert::Unconfirmed
        );
        // Accepts nothing.
        let ro = tree.add(NodeSpec::new("AXTextField").value("v"));
        assert_eq!(
            ax_insert(&tree.node(ro), "x", settle(), &StopFlag::new()),
            Insert::NotPossible
        );
        // Not a text field.
        let b = tree.add(NodeSpec::new("AXButton").editable());
        assert_eq!(
            ax_insert(&tree.node(b), "x", settle(), &StopFlag::new()),
            Insert::NotPossible
        );
    }

    #[test]
    fn ax_insert_never_touches_a_password_field() {
        let tree = FakeTree::new();
        let pw = tree.add(
            NodeSpec::new("AXTextField")
                .subrole("AXSecureTextField")
                .value("secret")
                .editable(),
        );
        assert_eq!(
            ax_insert(&tree.node(pw), "x", settle(), &StopFlag::new()),
            Insert::NotPossible
        );
        assert!(!tree.value_requested(pw));
        assert!(tree.sets().is_empty());
    }

    #[test]
    fn typing_target_prefers_the_focused_field() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let a = tree.add(NodeSpec::new("AXTextField"));
        let b = tree.add(NodeSpec::new("AXTextArea"));
        let btn = tree.add(NodeSpec::new("AXButton"));
        let pw = tree.add(NodeSpec::new("AXTextField").subrole("AXSecureTextField"));
        let appn = tree.node(app);
        let last = tree.node(b);
        assert_eq!(typing_target(&appn, Some(&last)).map(|n| n.id()), Some(b));
        tree.set_focused(Some(a));
        assert_eq!(typing_target(&appn, Some(&last)).map(|n| n.id()), Some(a));
        tree.set_focused(Some(btn));
        assert!(typing_target(&appn, Some(&last)).is_none());
        tree.set_focused(Some(pw));
        assert!(typing_target(&appn, Some(&last)).is_none());
        assert!(!tree.value_requested(pw));
    }

    #[test]
    fn hit_test_refines_containers_and_walks_up_to_a_target() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 500.0, 500.0));
        tree.set_windows(app, &[win]);
        let group = tree.add(NodeSpec::new("AXGroup").frame(0.0, 0.0, 200.0, 200.0));
        let button = tree.add(
            NodeSpec::new("AXButton")
                .action("AXPress")
                .frame(10.0, 10.0, 100.0, 40.0),
        );
        let icon = tree.add(NodeSpec::new("AXImage").frame(15.0, 15.0, 20.0, 20.0));
        tree.set_children(win, &[group]);
        tree.set_children(group, &[button]);
        tree.set_children(button, &[icon]);
        let appn = tree.node(app);

        // No hit test answer: walk the windows for the smallest element.
        let hit = deepest_at(&appn, 20.0, 20.0, 3000, far());
        assert_eq!(hit.as_ref().map(|n| n.id()), Some(icon));
        let target = hit.as_ref().and_then(click_target);
        assert_eq!(
            target.map(|(n, k)| (n.id(), k)),
            Some((button, ClickKind::Press))
        );

        // A hit on a container is refined.
        tree.set_hit(app, group);
        assert_eq!(
            deepest_at(&appn, 20.0, 20.0, 3000, far()).map(|n| n.id()),
            Some(icon)
        );
        // A leaf hit is final.
        tree.set_hit(app, button);
        assert_eq!(
            deepest_at(&appn, 20.0, 20.0, 3000, far()).map(|n| n.id()),
            Some(button)
        );
        // A hit that does not hold the point is ignored.
        assert_eq!(
            deepest_at(&appn, 300.0, 300.0, 3000, far()).map(|n| n.id()),
            Some(win)
        );
        assert!(deepest_at(&appn, 900.0, 900.0, 3000, far()).is_none());
    }

    #[test]
    fn click_target_focuses_text_and_gives_up_after_four_levels() {
        let tree = FakeTree::new();
        let field = tree.add(NodeSpec::new("AXTextField"));
        assert_eq!(
            click_target(&tree.node(field)).map(|(n, k)| (n.id(), k)),
            Some((field, ClickKind::Focus))
        );
        // A press role without AXPress is not pressed.
        let b = tree.add(NodeSpec::new("AXButton"));
        assert!(click_target(&tree.node(b)).is_none());
        // Five levels of groups above a pressable button: too far.
        let top = tree.add(NodeSpec::new("AXButton").action("AXPress"));
        let mut prev = top;
        for _ in 0..4 {
            let g = tree.add(NodeSpec::new("AXGroup"));
            tree.set_children(prev, &[g]);
            prev = g;
        }
        assert!(click_target(&tree.node(prev)).is_none());
    }

    #[test]
    fn hit_test_does_not_descend_into_password_fields() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 500.0, 500.0));
        tree.set_windows(app, &[win]);
        let pw = tree.add(
            NodeSpec::new("AXTextField")
                .subrole("AXSecureTextField")
                .settable("AXFocused")
                .frame(0.0, 0.0, 100.0, 30.0),
        );
        let inner = tree.add(NodeSpec::new("AXStaticText").frame(1.0, 1.0, 5.0, 5.0));
        tree.set_children(win, &[pw]);
        tree.set_children(pw, &[inner]);
        let hit = deepest_at(&tree.node(app), 2.0, 2.0, 3000, far());
        assert_eq!(hit.as_ref().map(|n| n.id()), Some(pw));
        assert!(tree.requests_for(inner).is_empty());
        let t = hit.as_ref().and_then(click_target);
        assert_eq!(t.map(|(n, k)| (n.id(), k)), Some((pw, ClickKind::Focus)));
        assert!(!tree.value_requested(pw));
    }

    #[test]
    fn m8_hit_test_refinement_is_time_bounded() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 500.0, 500.0));
        tree.set_windows(app, &[win]);
        // 60 nested groups, each a little smaller and slow to answer.
        let mut parent = win;
        let mut chain = Vec::new();
        for i in 0..60 {
            let inset = f64::from(i);
            let g = tree.add(NodeSpec::new("AXGroup").frame(
                inset,
                inset,
                400.0 - inset,
                400.0 - inset,
            ));
            tree.set_delay(g, Duration::from_millis(5));
            tree.set_children(parent, &[g]);
            chain.push(g);
            parent = g;
        }
        let started = Instant::now();
        let deadline = started + Duration::from_millis(40);
        let hit = deepest_at(&tree.node(app), 100.0, 100.0, 3000, deadline);
        // 60 x 5 ms would be 300 ms; the bound answers with the best so far.
        assert!(started.elapsed() < Duration::from_millis(200));
        let id = hit.map(|n| n.id());
        assert!(id.is_some());
        assert_ne!(id, chain.last().copied());
        // Without a bound the deepest group wins.
        let hit = deepest_at(&tree.node(app), 100.0, 100.0, 3000, far());
        assert_eq!(hit.map(|n| n.id()), chain.last().copied());
    }

    #[test]
    fn m8_hit_test_reads_a_node_in_one_call() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 500.0, 500.0));
        tree.set_windows(app, &[win]);
        let away = tree.add(NodeSpec::new("AXButton").frame(300.0, 300.0, 50.0, 50.0));
        tree.set_children(win, &[away]);
        let _ = deepest_at(&tree.node(app), 10.0, 10.0, 3000, far());
        assert_eq!(
            tree.calls_for(away),
            vec![vec!["AXRole", "AXSubrole", "AXPosition", "AXSize"]]
        );
    }

    #[test]
    fn stop_is_checked_before_each_ax_write() {
        let tree = FakeTree::new();
        let f = tree.add(NodeSpec::new("AXTextField").value("ab").editable());
        let stop = StopFlag::new();
        stop.trigger("test");
        assert_eq!(
            ax_insert(&tree.node(f), "cd", settle(), &stop),
            Insert::Stopped
        );
        assert!(tree.sets().is_empty());
        assert_eq!(tree.string(f, "AXValue").as_deref(), Some("ab"));
    }
}
