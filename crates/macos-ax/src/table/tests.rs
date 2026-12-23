//! 要素の表のテスト。

use super::*;
use crate::fake::{FakeTree, NodeSpec};

fn mapping() -> Mapping {
    // 原点にある 2000x1000 pt のディスプレイの 1000x500 のスクリーンショット。
    Mapping {
        shot_w: 1000,
        shot_h: 500,
        origin_x: 0.0,
        origin_y: 0.0,
        width_pt: 2000.0,
        height_pt: 1000.0,
    }
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

#[test]
fn rect_conversion_scales_and_clips() {
    let m = mapping();
    assert_eq!(
        to_frame_rect(GlobalRect::new(100.0, 200.0, 50.0, 20.0), &m),
        Some(Rect::new(50, 100, 25, 10))
    );
    // 左端から一部がはみ出しているが、中心はフレーム上にある。切り詰める。
    assert_eq!(
        to_frame_rect(GlobalRect::new(-40.0, 0.0, 100.0, 10.0), &m),
        Some(Rect::new(0, 0, 30, 5))
    );
    // 中心がフレームの外にある。捨てる。
    assert_eq!(
        to_frame_rect(GlobalRect::new(-100.0, 0.0, 100.0, 10.0), &m),
        None
    );
    assert_eq!(
        to_frame_rect(GlobalRect::new(1990.0, 990.0, 40.0, 40.0), &m),
        None
    );
    // 縮退している。
    assert_eq!(
        to_frame_rect(GlobalRect::new(10.0, 10.0, 1.0, 30.0), &m),
        None
    );
    assert_eq!(
        to_frame_rect(GlobalRect::new(f64::NAN, 10.0, 10.0, 30.0), &m),
        None
    );
}

#[test]
fn rect_conversion_on_a_secondary_display() {
    let m = Mapping {
        shot_w: 1280,
        shot_h: 800,
        origin_x: -1440.0,
        origin_y: 0.0,
        width_pt: 1440.0,
        height_pt: 900.0,
    };
    let r = to_frame_rect(GlobalRect::new(-1440.0, 0.0, 144.0, 90.0), &m);
    assert_eq!(r, Some(Rect::new(0, 0, 128, 80)));
    // メインディスプレイ上にある。このフレームのものではない。
    assert_eq!(
        to_frame_rect(GlobalRect::new(10.0, 10.0, 50.0, 50.0), &m),
        None
    );
}

fn snap(role: &str, name: &str, f: [f64; 4]) -> Snapshot {
    Snapshot {
        role: role.into(),
        name_key: name.into(),
        frame: GlobalRect::new(f[0], f[1], f[2], f[3]),
        enabled: true,
    }
}

#[test]
fn staleness_compares_role_name_and_frame() {
    let then = snap("AXButton", "Send", [10.0, 20.0, 60.0, 24.0]);
    assert_eq!(check_stale(&then, Some(&then.clone())), Ok(()));
    assert_eq!(
        check_stale(
            &then,
            Some(&snap("AXButton", "Send", [10.6, 20.0, 60.0, 24.4]))
        ),
        Ok(())
    );
    let mut disabled = then.clone();
    disabled.enabled = false;
    assert_eq!(check_stale(&then, Some(&disabled)), Ok(()));
    assert_eq!(check_stale(&then, None), Err(Staleness::Gone));
    assert_eq!(
        check_stale(
            &then,
            Some(&snap("AXStaticText", "Send", [10.0, 20.0, 60.0, 24.0]))
        ),
        Err(Staleness::RoleChanged)
    );
    assert_eq!(
        check_stale(
            &then,
            Some(&snap("AXButton", "Delete", [10.0, 20.0, 60.0, 24.0]))
        ),
        Err(Staleness::NameChanged)
    );
    assert_eq!(
        check_stale(
            &then,
            Some(&snap("AXButton", "Send", [10.0, 60.0, 60.0, 24.0]))
        ),
        Err(Staleness::FrameChanged)
    );
    assert_eq!(
        check_stale(
            &then,
            Some(&snap("AXButton", "Send", [f64::NAN, 20.0, 60.0, 24.0]))
        ),
        Err(Staleness::FrameChanged)
    );
}

fn cand(role: &str, x: i32, y: i32, actionable: bool, enabled: bool, tag: u32) -> Candidate<u32> {
    let mut s = snap(role, "", [0.0, 0.0, 10.0, 10.0]);
    s.enabled = enabled;
    Candidate {
        node: tag,
        role: role.into(),
        name: Some(format!("n{tag}")),
        value: None,
        rect: Rect::new(x, y, 10, 10),
        actionable,
        snapshot: s,
        window: 0,
        in_web: false,
        focused: false,
    }
}

#[test]
fn orders_actionable_enabled_first_in_reading_order_and_caps() {
    let items = vec![
        cand("AXStaticText", 0, 0, false, true, 1),
        cand("AXButton", 50, 100, true, true, 2),
        cand("AXButton", 10, 100, true, true, 3),
        cand("AXButton", 0, 0, true, false, 4),
        cand("AXTextField", 0, 40, true, true, 5),
        cand("AXButton", 5, 103, true, true, 6),
    ];
    let (all, cut) = order_and_cap(items.clone(), 150, false);
    assert_eq!(
        all.iter().map(|c| c.node).collect::<Vec<_>>(),
        vec![5, 6, 3, 2, 4, 1]
    );
    assert!(!cut);
    let (few, cut) = order_and_cap(items, 2, false);
    assert_eq!(few.iter().map(|c| c.node).collect::<Vec<_>>(), vec![5, 6]);
    assert!(cut);
}

#[test]
fn build_assigns_ids_and_lookup_finds_them() {
    let r = WalkResult {
        candidates: vec![
            cand("AXStaticText", 0, 0, false, true, 1),
            cand("AXButton", 0, 0, true, true, 2),
        ],
        cut_short: false,
        web_focused: false,
    };
    let t = build_table(r, 7, 3, mapping(), 150);
    assert_eq!(t.table.table_id, 7);
    assert_eq!(t.table.frame_seq, 3);
    assert_eq!((t.table.width, t.table.height), (1000, 500));
    assert_eq!(
        t.table.elements.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(t.table.elements[0].role, "AXButton");
    assert_eq!(t.lookup(1).map(|(n, _)| n), Some(2));
    assert_eq!(t.lookup(2).map(|(n, _)| n), Some(1));
    assert!(t.lookup(0).is_none());
    assert!(t.lookup(3).is_none());
    assert!(!t.table.truncated);
}

#[test]
fn caps_at_150_and_sets_truncated() {
    let candidates = (0..200)
        .map(|i| cand("AXButton", i, 0, true, true, i as u32))
        .collect();
    let t = build_table(
        WalkResult {
            candidates,
            cut_short: false,
            web_focused: false,
        },
        1,
        1,
        mapping(),
        MAX_ELEMENTS,
    );
    assert_eq!(t.table.elements.len(), MAX_ELEMENTS);
    assert!(t.table.truncated);
    assert_eq!(t.table.elements.last().map(|e| e.id), Some(150));
}

/// ボタン、ラベルつきのテキスト、ラベルなしのテキスト、子を持つパスワード
/// フィールド、画面外のボタン、ネストしたグループを持つウィンドウ。
fn sample() -> (FakeTree, crate::fake::FakeNode) {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    let ok = tree.add(
        NodeSpec::new("AXButton")
            .title("  OK\n")
            .frame(100.0, 100.0, 80.0, 40.0),
    );
    let label = tree.add(
        NodeSpec::new("AXStaticText")
            .value("Hello")
            .frame(100.0, 300.0, 200.0, 40.0),
    );
    let empty = tree.add(NodeSpec::new("AXStaticText").frame(100.0, 400.0, 200.0, 40.0));
    let pw = tree.add(
        NodeSpec::new("AXTextField")
            .subrole("AXSecureTextField")
            .value("hunter2")
            .title("Password")
            .frame(100.0, 500.0, 200.0, 40.0),
    );
    let pw_child = tree.add(
        NodeSpec::new("AXButton")
            .title("Reveal")
            .frame(110.0, 505.0, 20.0, 20.0),
    );
    tree.set_children(pw, &[pw_child]);
    let off = tree.add(
        NodeSpec::new("AXButton")
            .title("Hidden")
            .frame(5000.0, 100.0, 80.0, 40.0),
    );
    let group = tree.add(NodeSpec::new("AXGroup").frame(0.0, 600.0, 1000.0, 300.0));
    let field = tree.add(
        NodeSpec::new("AXTextField")
            .placeholder("Search")
            .value("draft")
            .enabled(false)
            .frame(100.0, 700.0, 300.0, 40.0),
    );
    tree.set_children(group, &[field]);
    tree.set_children(win, &[ok, label, empty, pw, off, group]);
    let app_node = tree.node(app);
    (tree, app_node)
}

#[test]
fn reads_a_table_with_secure_fields_never_requested() {
    let (tree, app) = sample();
    let core = SourceCore::new(Some(app), WalkLimits::default());
    let table = core.read(mapping(), 42);
    let Some(table) = table else {
        panic!("no table");
    };
    let names: Vec<_> = table
        .elements
        .iter()
        .map(|e| {
            (
                e.role.as_str(),
                e.name.as_deref(),
                e.value.as_deref(),
                e.enabled,
            )
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ("AXButton", Some("OK"), None, true),
            ("AXTextField", Some("Search"), Some("draft"), false),
            ("AXStaticText", None, Some("Hello"), true),
        ]
    );
    assert_eq!(table.elements[0].rect, Rect::new(50, 50, 40, 20));
    assert_eq!(table.frame_seq, 42);
    assert!(!table.truncated);

    // パスワードフィールドは、role と subrole だけを要求した。その値、title、
    // frame は一切読まず、子はまったく読まない。
    let pw = tree.find_by_subrole("AXSecureTextField");
    let asked = tree.requests_for(pw);
    assert!(!asked.is_empty());
    assert!(
        asked.iter().all(|a| a == "AXRole" || a == "AXSubrole"),
        "secure field asked for {asked:?}"
    );
    let child = tree.find_by_title("Reveal");
    assert!(tree.requests_for(child).is_empty());
    assert!(!tree.value_requested(pw));
    // バッチ読み取りなら、role と subrole の1回の呼び出しだけ。
    assert_eq!(tree.calls_for(pw), vec![vec!["AXRole", "AXSubrole"]]);

    // 最新のテーブルは、executor 向けに、生きたハンドルとともに保存される。
    let stored = core.latest();
    assert_eq!(
        stored.as_ref().map(|s| s.table.table_id),
        Some(table.table_id)
    );
    assert!(stored.and_then(|s| s.lookup(1)).is_some());
}

#[test]
fn a_secure_role_is_skipped_too() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    let pw = tree.add(
        NodeSpec::new("AXSecureTextField")
            .value("secret")
            .frame(10.0, 10.0, 100.0, 30.0),
    );
    tree.set_children(win, &[pw]);
    let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
    let table = core.read(mapping(), 1);
    assert_eq!(table.map(|t| t.elements.len()), Some(0));
    assert!(
        tree.requests_for(pw)
            .iter()
            .all(|a| a == "AXRole" || a == "AXSubrole")
    );
}

#[test]
fn no_windows_means_no_table_and_no_app_means_none() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
    assert!(core.read(mapping(), 1).is_none());
    let none: SourceCore<crate::fake::FakeNode> = SourceCore::new(None, WalkLimits::default());
    assert!(none.read(mapping(), 1).is_none());
}

#[test]
fn main_and_focused_windows_are_added_once() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let w1 = tree.add(NodeSpec::new("AXWindow"));
    let w2 = tree.add(NodeSpec::new("AXWindow"));
    tree.set_windows(app, &[w1]);
    tree.set_node_attr(app, "AXMainWindow", w1);
    tree.set_node_attr(app, "AXFocusedWindow", w2);
    let wins = app_windows(&tree.node(app));
    assert_eq!(wins.len(), 2);
}

fn wide_tree(buttons: usize) -> (FakeTree, crate::fake::FakeNode) {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    let kids: Vec<usize> = (0..buttons)
        .map(|i| {
            tree.add(NodeSpec::new("AXButton").title(&format!("b{i}")).frame(
                (i % 40) as f64 * 40.0,
                (i / 40) as f64 * 40.0,
                30.0,
                30.0,
            ))
        })
        .collect();
    tree.set_children(win, &kids);
    let n = tree.node(app);
    (tree, n)
}

#[test]
fn walk_bounds_cut_short() {
    let (_tree, app) = wide_tree(100);
    let roots = app_windows(&app);
    let m = mapping();

    let limits = WalkLimits {
        max_nodes: 10,
        ..WalkLimits::default()
    };
    let r = walk(roots.clone(), &m, &limits, far());
    assert!(r.cut_short);
    assert_eq!(r.candidates.len(), 9);

    let r = walk(roots.clone(), &m, &WalkLimits::default(), Instant::now());
    assert!(r.cut_short);
    assert!(r.candidates.is_empty());

    let limits = WalkLimits {
        max_depth: 0,
        ..WalkLimits::default()
    };
    let r = walk(roots.clone(), &m, &limits, far());
    assert!(r.cut_short);
    assert!(r.candidates.is_empty());

    let limits = WalkLimits {
        max_candidates: 5,
        ..WalkLimits::default()
    };
    let r = walk(roots.clone(), &m, &limits, far());
    assert!(r.cut_short);
    assert_eq!(r.candidates.len(), 5);

    let r = walk(roots, &m, &WalkLimits::default(), far());
    assert!(!r.cut_short);
    assert_eq!(r.candidates.len(), 100);
}

#[test]
fn walk_preserves_document_order_for_ties() {
    let (_tree, app) = wide_tree(3);
    let r = walk(app_windows(&app), &mapping(), &WalkLimits::default(), far());
    let names: Vec<_> = r.candidates.iter().map(|c| c.name.clone()).collect();
    assert_eq!(
        names,
        vec![Some("b0".into()), Some("b1".into()), Some("b2".into())]
    );
}

#[test]
fn a_cut_walk_marks_the_table_truncated() {
    let (_tree, app) = wide_tree(500);
    let core = SourceCore::new(Some(app), WalkLimits::default());
    let t = core.read(mapping(), 1);
    assert_eq!(
        t.as_ref().map(|t| t.elements.len()),
        Some(WalkLimits::default().max_elements)
    );
    assert_eq!(t.map(|t| t.truncated), Some(true));
}

#[test]
fn snapshot_refuses_secure_and_gone_nodes() {
    let tree = FakeTree::new();
    let b = tree.add(
        NodeSpec::new("AXButton")
            .title("Go")
            .frame(1.0, 2.0, 30.0, 40.0),
    );
    let s = snapshot_of(&tree.node(b));
    assert_eq!(
        s.map(|s| (s.role, s.name_key)),
        Some(("AXButton".into(), "Go\u{1F}\u{1F}\u{1F}".into()))
    );
    let pw = tree.add(
        NodeSpec::new("AXTextField")
            .subrole("AXSecureTextField")
            .frame(1.0, 2.0, 30.0, 40.0),
    );
    assert!(snapshot_of(&tree.node(pw)).is_none());
    assert!(
        tree.requests_for(pw)
            .iter()
            .all(|a| a == "AXRole" || a == "AXSubrole")
    );
    let gone = tree.add(NodeSpec::new("AXButton").frame(1.0, 2.0, 3.0, 4.0));
    tree.remove(gone);
    assert!(snapshot_of(&tree.node(gone)).is_none());
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn batched_reads_cost_one_or_two_calls_per_node() {
    let (tree, app) = sample();
    let core = SourceCore::new(Some(app), WalkLimits::default());
    assert!(core.read(mapping(), 1).is_some());
    let head = strs(&["AXRole", "AXSubrole"]);
    // 列挙したボタン。まず role、次に残りのすべてを1回の呼び出しで。
    let ok = tree.find_by_title("  OK\n");
    let mut listed = strs(&LISTED);
    listed.push("AXChildren".into());
    assert_eq!(tree.calls_for(ok), vec![head.clone(), listed]);
    // 列挙したテキストフィールド。子は要求しない(走査はその中へ降りない)。
    let field = tree.find("AXPlaceholderValue", "Search");
    assert_eq!(tree.calls_for(field), vec![head.clone(), strs(&LISTED)]);
    // 通過するだけのグループ。frame と子。
    let group = tree.find("AXRole", "AXGroup");
    assert_eq!(
        tree.calls_for(group),
        vec![head, strs(&["AXPosition", "AXSize", "AXChildren"])]
    );
}

#[test]
fn default_budget_is_about_one_second() {
    assert_eq!(WalkLimits::default().max_time, Duration::from_millis(1000));
}

#[test]
fn focused_window_first_then_main_then_others() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let wins: Vec<usize> = (0..3)
        .map(|i| {
            let w = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
            let b = tree.add(
                NodeSpec::new("AXButton")
                    .title(&format!("w{i}"))
                    .frame(10.0, 10.0, 50.0, 50.0),
            );
            tree.set_children(w, &[b]);
            w
        })
        .collect();
    let (w0, w1, w2) = (wins[0], wins[1], wins[2]);
    tree.set_windows(app, &[w0, w1, w2]);
    tree.set_node_attr(app, "AXMainWindow", w1);
    tree.set_node_attr(app, "AXFocusedWindow", w2);
    let order: Vec<usize> = app_windows(&tree.node(app))
        .iter()
        .map(|n| n.id())
        .collect();
    assert_eq!(order, vec![w2, w1, w0]);
    // 途中で打ち切られた走査は、予算をフォーカス中のウィンドウに使う。
    let limits = WalkLimits {
        max_nodes: 2,
        ..WalkLimits::default()
    };
    let r = walk(app_windows(&tree.node(app)), &mapping(), &limits, far());
    let names: Vec<_> = r.candidates.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names, vec![Some("w2".to_owned())]);
    assert!(r.cut_short);
}

#[test]
fn subtrees_off_the_display_are_skipped() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let here = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 800.0, 600.0));
    let there = tree.add(NodeSpec::new("AXWindow").frame(5000.0, 0.0, 800.0, 600.0));
    let inside = tree.add(
        NodeSpec::new("AXButton")
            .title("far")
            .frame(5010.0, 10.0, 50.0, 50.0),
    );
    tree.set_children(there, &[inside]);
    // 使える frame のないコンテナも、走査はする。
    let frameless = tree.add(NodeSpec::new("AXGroup"));
    let near = tree.add(
        NodeSpec::new("AXButton")
            .title("near")
            .frame(10.0, 10.0, 50.0, 50.0),
    );
    tree.set_children(frameless, &[near]);
    tree.set_children(here, &[frameless]);
    tree.set_windows(app, &[here, there]);
    let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
    let t = core.read(mapping(), 1);
    let names: Vec<_> = t
        .iter()
        .flat_map(|t| t.elements.iter().map(|e| e.name.clone()))
        .collect();
    assert_eq!(names, vec![Some("near".to_owned())]);
    assert!(tree.requests_for(inside).is_empty());
}

#[test]
fn windows_from_the_focused_element_and_app_children() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let via_focus = tree.add(NodeSpec::new("AXWindow"));
    let field = tree.add(NodeSpec::new("AXTextField"));
    tree.set_node_attr(field, "AXWindow", via_focus);
    tree.set_focused(Some(field));
    let child_win = tree.add(NodeSpec::new("AXWindow"));
    let menu = tree.add(NodeSpec::new("AXMenuBar"));
    tree.set_children(app, &[menu, child_win, via_focus]);
    let order: Vec<usize> = app_windows(&tree.node(app))
        .iter()
        .map(|n| n.id())
        .collect();
    assert_eq!(order, vec![via_focus, child_win]);
    // フォーカス中のウィンドウは、それ自体がウィンドウである。
    tree.set_focused(Some(child_win));
    let order: Vec<usize> = app_windows(&tree.node(app))
        .iter()
        .map(|n| n.id())
        .collect();
    assert_eq!(order, vec![child_win, via_focus]);
}

#[test]
fn a_hung_app_stops_the_walk_and_marks_the_table_truncated() {
    let (tree, app) = wide_tree(20);
    // 応答しないノードが1つなら飛ばして、走査は続く。
    let b0 = tree.find_by_title("b0");
    tree.set_not_answering(b0);
    let r = walk(app_windows(&app), &mapping(), &WalkLimits::default(), far());
    assert_eq!(r.candidates.len(), 19);
    assert!(!r.cut_short);
    // 3つ応答しないと、アプリはハングしたとみなされる。それ以降は何も読まない。
    for t in ["b1", "b2"] {
        tree.set_not_answering(tree.find_by_title(t));
    }
    let b3 = tree.find_by_title("b3");
    let before = tree.requests_for(b3).len();
    let core = SourceCore::new(Some(app), WalkLimits::default());
    let t = core.read(mapping(), 1);
    assert_eq!(t.as_ref().map(|t| t.elements.len()), Some(0));
    assert_eq!(t.map(|t| t.truncated), Some(true));
    assert_eq!(tree.requests_for(b3).len(), before);
}

#[test]
fn the_walk_deadline_bounds_slow_nodes() {
    let (tree, app) = wide_tree(50);
    for i in 0..50 {
        tree.set_delay(
            tree.find_by_title(&format!("b{i}")),
            Duration::from_millis(5),
        );
    }
    let limits = WalkLimits {
        max_time: Duration::from_millis(30),
        ..WalkLimits::default()
    };
    let started = Instant::now();
    let core = SourceCore::new(Some(app), limits);
    let t = core.read(mapping(), 1);
    // 50ノード x 2回の呼び出し x 5 ms なら 500 ms かかる。
    assert!(started.elapsed() < Duration::from_millis(250));
    let n = t.as_ref().map_or(0, |t| t.elements.len());
    assert!(n > 0 && n < 50, "{n}");
    assert_eq!(t.map(|t| t.truncated), Some(true));
}

#[test]
fn latest_is_cheap_and_a_reread_of_the_same_frame_keeps_the_table() {
    let (tree, app) = sample();
    let core = SourceCore::new(Some(app), WalkLimits::default());
    assert!(core.latest().is_none());
    let first = core.read(mapping(), 5).map(|t| t.table_id);
    let calls = tree.call_count();
    // `latest` は AX を呼ばず、同じテーブルを返す。
    for _ in 0..3 {
        assert_eq!(core.latest().map(|s| s.table.table_id), first);
    }
    assert_eq!(tree.call_count(), calls);
    // 同じフレームでもう一度読んでも、走査も置き換えもしない。
    assert_eq!(core.read(mapping(), 5).map(|t| t.table_id), first);
    assert_eq!(tree.call_count(), calls);
    assert_eq!(core.latest().map(|s| s.table.table_id), first);
    // 新しいフレームは、新しい読み取りになる。
    let second = core.read(mapping(), 6).map(|t| t.table_id);
    assert_ne!(second, first);
    assert!(tree.call_count() > calls);
}

#[test]
fn request_full_tree_sets_manual_accessibility() {
    let tree = FakeTree::new();
    let electron = tree.add(NodeSpec::new("AXApplication").settable("AXManualAccessibility"));
    let guard = FullTree::request(&tree.node(electron));
    assert!(guard.turned_on());
    assert_eq!(
        tree.sets(),
        vec![(
            electron,
            "AXManualAccessibility".to_owned(),
            "true".to_owned()
        )]
    );
    let native = tree.add(NodeSpec::new("AXApplication"));
    assert!(!FullTree::request(&tree.node(native)).turned_on());
    drop(guard);
}

#[test]
fn manual_accessibility_is_cleared_when_the_source_goes() {
    let tree = FakeTree::new();
    let electron = tree.add(NodeSpec::new("AXApplication").settable("AXManualAccessibility"));
    drop(FullTree::request(&tree.node(electron)));
    let sets: Vec<String> = tree.sets().into_iter().map(|(_, _, v)| v).collect();
    assert_eq!(sets, vec!["true".to_owned(), "false".to_owned()]);
}

#[test]
fn manual_accessibility_found_on_is_left_on() {
    let tree = FakeTree::new();
    let app = tree.add(
        NodeSpec::new("AXApplication")
            .settable("AXManualAccessibility")
            .flag("AXManualAccessibility", true),
    );
    let guard = FullTree::request(&tree.node(app));
    assert!(!guard.turned_on());
    drop(guard);
    assert!(tree.sets().is_empty());
}

#[test]
fn a_long_text_area_value_is_not_copied() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 1000.0, 800.0));
    let long = "x".repeat(50_000);
    let scrollback = tree.add(
        NodeSpec::new("AXTextArea")
            .title("shell")
            .value(&long)
            .frame(10.0, 10.0, 500.0, 400.0),
    );
    let note = tree.add(
        NodeSpec::new("AXTextArea")
            .title("note")
            .value("short note")
            .frame(10.0, 500.0, 500.0, 100.0),
    );
    let field = tree.add(
        NodeSpec::new("AXTextField")
            .title("name")
            .value("Ada")
            .frame(600.0, 10.0, 200.0, 30.0),
    );
    tree.set_windows(app, &[win]);
    tree.set_children(win, &[scrollback, note, field]);
    let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
    let table = core.read(mapping(), 1);
    assert!(table.is_some());
    assert!(!tree.value_requested(scrollback));
    assert!(tree.value_requested(note));
    assert!(tree.value_requested(field));
    let latest = core.latest().map(|s| Arc::clone(&s.table));
    let values: Vec<Option<String>> = latest
        .map(|t| t.elements.iter().map(|e| e.value.clone()).collect())
        .unwrap_or_default();
    assert!(values.contains(&Some("short note".to_owned())));
    assert!(values.contains(&Some("Ada".to_owned())));
    assert!(!values.iter().flatten().any(|v| v.starts_with("xxx")));
    // 短いテキストエリアは2回の呼び出しで読み、テキストフィールドは今までどおり1回。
    assert_eq!(tree.calls_for(note).len(), 3);
    assert_eq!(tree.calls_for(field).len(), 2);
}

/// ブラウザのウィンドウ。ツールバー(戻る、再読み込み、アドレスフィールド、
/// 40個のブックマークボタン)が、web area(viewport、y 200..1000 pt)の上にある。
/// web area には、テキストが子にあるリンクが `links` 個、名前つきのボタン、
/// placeholder つきの検索フィールド、チェックボックス、メニュー項目、viewport の上に
/// スクロールで外れたリンク、300段落のテキストがある。ツリー、アプリ、アドレス
/// フィールド、web area を返す。
fn browser(links: usize) -> (FakeTree, crate::fake::FakeNode, usize, usize) {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    tree.set_node_attr(app, "AXFocusedWindow", win);
    let toolbar = tree.add(NodeSpec::new("AXToolbar").frame(0.0, 0.0, 2000.0, 200.0));
    let mut chrome = vec![
        tree.add(
            NodeSpec::new("AXButton")
                .description("Back")
                .frame(10.0, 60.0, 40.0, 40.0),
        ),
        tree.add(
            NodeSpec::new("AXButton")
                .description("Reload")
                .frame(60.0, 60.0, 40.0, 40.0),
        ),
    ];
    let address = tree.add(
        NodeSpec::new("AXTextField")
            .description("Address and search bar")
            .value("example.com")
            .frame(120.0, 60.0, 1200.0, 40.0),
    );
    chrome.push(address);
    for i in 0..40 {
        chrome.push(
            tree.add(
                NodeSpec::new("AXButton")
                    .title(&format!("Bookmark {i}"))
                    .frame(10.0 + 48.0 * i as f64, 140.0, 44.0, 30.0),
            ),
        );
    }
    tree.set_children(toolbar, &chrome);
    let web = tree.add(
        NodeSpec::new("AXWebArea")
            .title("Example")
            .frame(0.0, 200.0, 2000.0, 800.0),
    );
    let doc = tree.add(NodeSpec::new("AXGroup").frame(0.0, -2000.0, 2000.0, 6000.0));
    let mut page = Vec::new();
    // viewport の上にスクロールで外れている。画面上なら、ツールバーに重なる位置に
    // ある。
    let gone = tree.add(NodeSpec::new("AXLink").frame(100.0, 100.0, 200.0, 30.0));
    let gone_text = tree.add(
        NodeSpec::new("AXStaticText")
            .value("Scrolled away")
            .frame(100.0, 100.0, 200.0, 30.0),
    );
    tree.set_children(gone, &[gone_text]);
    page.push(gone);
    page.push(
        tree.add(
            NodeSpec::new("AXButton")
                .description("Create")
                .frame(20.0, 220.0, 120.0, 40.0),
        ),
    );
    page.push(
        tree.add(
            NodeSpec::new("AXTextField")
                .placeholder("Search mail")
                .frame(200.0, 220.0, 600.0, 40.0),
        ),
    );
    page.push(
        tree.add(
            NodeSpec::new("AXCheckBox")
                .title("Remember me")
                .frame(900.0, 220.0, 30.0, 30.0),
        ),
    );
    page.push(
        tree.add(
            NodeSpec::new("AXMenuItem")
                .title("Settings")
                .frame(1000.0, 220.0, 120.0, 30.0),
        ),
    );
    for i in 0..links {
        let link = tree.add(NodeSpec::new("AXLink").frame(
            20.0 + 300.0 * (i % 6) as f64,
            280.0 + 10.0 * (i / 6) as f64,
            280.0,
            8.0,
        ));
        let text = tree.add(
            NodeSpec::new("AXStaticText")
                .value(&format!("Link {i}"))
                .frame(
                    20.0 + 300.0 * (i % 6) as f64,
                    280.0 + 10.0 * (i / 6) as f64,
                    280.0,
                    8.0,
                ),
        );
        tree.set_children(link, &[text]);
        page.push(link);
    }
    for i in 0..300 {
        page.push(
            tree.add(
                NodeSpec::new("AXStaticText")
                    .value(&format!("Paragraph {i}"))
                    .frame(20.0, 600.0 + i as f64, 900.0, 2.0),
            ),
        );
    }
    tree.set_children(doc, &page);
    tree.set_children(web, &[doc]);
    tree.set_children(win, &[toolbar, web]);
    let app_node = tree.node(app);
    (tree, app_node, address, web)
}

fn names(t: &ElementTable) -> Vec<String> {
    t.elements
        .iter()
        .map(|e| format!("{} {}", e.role, e.name.as_deref().unwrap_or("-")))
        .collect()
}

#[test]
fn browser_page_content_is_listed_with_names_and_clipped_to_the_viewport() {
    let (tree, app, _, web) = browser(10);
    tree.set_focused(Some(web));
    let core = SourceCore::new(Some(app), WalkLimits::default());
    let Some(t) = core.read(mapping(), 1) else {
        panic!("no table");
    };
    let all = names(&t);
    for want in [
        "AXButton Create",
        "AXTextField Search mail",
        "AXCheckBox Remember me",
        "AXMenuItem Settings",
        "AXLink Link 0",
        "AXLink Link 9",
        "AXButton Back",
        "AXTextField Address and search bar",
    ] {
        assert!(all.iter().any(|n| n == want), "{want} missing: {all:?}");
    }
    // スクロールで外れたリンクは列挙されず、リンクのテキストも二重には列挙されない。
    assert!(!all.iter().any(|n| n.contains("Scrolled away")), "{all:?}");
    assert!(
        !t.elements
            .iter()
            .any(|e| e.role == "AXStaticText" && e.value.as_deref() == Some("Link 3")),
        "{all:?}"
    );
    // ページにフォーカスがあるときは、ページの内容が先に来る。
    assert_eq!(
        all.first().map(String::as_str),
        Some("AXTextField Search mail")
    );
    let create_at = all.iter().position(|n| n == "AXButton Create");
    let back_at = all.iter().position(|n| n == "AXButton Back");
    assert!(create_at < back_at, "{all:?}");
}

#[test]
fn page_links_survive_the_cap_ahead_of_toolbar_chrome_and_text() {
    // ツールバーのコントロール43個 + ページのコントロール4個 + リンク150個 > 150。
    let (tree, app, _, web) = browser(150);
    tree.set_focused(Some(web));
    let core = SourceCore::new(
        Some(app),
        WalkLimits::default().with_max_elements(MAX_ELEMENTS),
    );
    let Some(t) = core.read(mapping(), 1) else {
        panic!("no table");
    };
    assert_eq!(t.elements.len(), MAX_ELEMENTS);
    assert!(t.truncated);
    let all = names(&t);
    assert!(all.iter().any(|n| n == "AXLink Link 140"), "{all:?}");
    assert!(all.iter().any(|n| n == "AXTextField Search mail"));
    // ページがテーブルを埋めた。ブックマークバーは入れず、段落がリンクの位置を
    // 奪うこともなかった。
    assert!(!all.iter().any(|n| n.starts_with("AXButton Bookmark")));
    assert!(!all.iter().any(|n| n.starts_with("AXStaticText")));
}

#[test]
fn with_the_address_field_focused_the_toolbar_keeps_reading_order() {
    let (tree, app, address, _) = browser(10);
    tree.set_focused(Some(address));
    let core = SourceCore::new(
        Some(app),
        WalkLimits::default().with_max_elements(MAX_ELEMENTS),
    );
    let Some(t) = core.read(mapping(), 1) else {
        panic!("no table");
    };
    let all = names(&t);
    assert_eq!(
        all.first().map(String::as_str),
        Some("AXTextField Address and search bar")
    );
    let back_at = all.iter().position(|n| n == "AXButton Back");
    let create_at = all.iter().position(|n| n == "AXButton Create");
    assert!(back_at < create_at, "{all:?}");
}

#[test]
fn the_focused_field_is_marked_in_the_table() {
    let (tree, app, address, _) = browser(3);
    tree.set_focused(Some(address));
    let core = SourceCore::new(Some(app), WalkLimits::default());
    let Some(t) = core.read(mapping(), 1) else {
        panic!("no table");
    };
    let focused = t.focused.and_then(|id| t.get(id));
    assert_eq!(
        focused.and_then(|e| e.name.as_deref()),
        Some("Address and search bar")
    );
    // フォーカスがテーブルの外(web area 自体)にあれば、印は付かない。
    let (tree, app, _, web) = browser(3);
    tree.set_focused(Some(web));
    let core = SourceCore::new(Some(app), WalkLimits::default());
    let Some(t) = core.read(mapping(), 1) else {
        panic!("no table");
    };
    assert_eq!(t.focused, None);
}

#[test]
fn a_page_full_of_text_does_not_stop_the_walk_before_its_links() {
    // このページでは、300段落がリンクの後に来る。それらの後にもリンクを1つ
    // 置き、候補の上限を小さくする。
    let (tree, app, _, web) = browser(2);
    tree.set_focused(Some(web));
    let limits = WalkLimits {
        max_candidates: 60,
        ..WalkLimits::default()
    };
    let (roots, focused) = app_roots(&app);
    let r = walk_focused(roots, focused.as_ref(), &mapping(), &limits, far());
    assert!(r.web_focused);
    let text = r.candidates.iter().filter(|c| !c.actionable).count();
    assert_eq!(text, 60, "text has a bound of its own");
    let links = r.candidates.iter().filter(|c| c.role == "AXLink").count();
    assert_eq!(links, 2);
    drop(tree);
}

#[test]
fn order_puts_the_front_window_and_named_elements_first() {
    let mut back = cand("AXButton", 0, 0, true, true, 1);
    back.window = 1;
    back.name = Some("Other window".into());
    let mut unnamed = cand("AXButton", 0, 10, true, true, 2);
    unnamed.name = None;
    let mut named = cand("AXButton", 0, 20, true, true, 3);
    named.name = Some("OK".into());
    let mut web = cand("AXLink", 0, 30, true, true, 4);
    web.in_web = true;
    web.name = Some("Docs".into());
    let items = vec![back, unnamed, named, web];
    let order = |web_first| {
        order_and_cap(items.clone(), 150, web_first)
            .0
            .iter()
            .map(|c| c.node)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(false), vec![3, 4, 2, 1]);
    assert_eq!(order(true), vec![4, 3, 2, 1]);
}
fn unnamed(mut c: Candidate<u32>) -> Candidate<u32> {
    c.name = None;
    c
}

fn nodes_of(items: &[Candidate<u32>]) -> Vec<u32> {
    items.iter().map(|c| c.node).collect()
}

#[test]
fn refine_drops_unlabelled_controls_but_keeps_text_fields_and_the_focused_element() {
    let mut focused = unnamed(cand("AXButton", 0, 0, true, true, 3));
    focused.focused = true;
    let items = vec![
        unnamed(cand("AXButton", 0, 0, true, true, 1)),
        unnamed(cand("AXTextField", 0, 20, true, true, 2)),
        focused,
        cand("AXButton", 0, 40, true, true, 4),
        unnamed(cand("AXStaticText", 0, 60, false, true, 5)),
    ];
    assert_eq!(nodes_of(&refine(items)), vec![2, 3, 4]);
}

#[test]
fn refine_keeps_an_unlabelled_control_that_has_a_value() {
    let mut c = unnamed(cand("AXSlider", 0, 0, true, true, 1));
    c.value = Some("0.5".into());
    assert_eq!(nodes_of(&refine(vec![c])), vec![1]);
}

#[test]
fn refine_drops_duplicates_with_the_same_role_label_value_and_position() {
    let a = cand("AXButton", 10, 10, true, true, 1);
    let mut twin = a.clone();
    twin.node = 2;
    let mut moved = a.clone();
    moved.node = 3;
    moved.rect = Rect::new(40, 10, 10, 10);
    let mut other_role = a.clone();
    other_role.node = 4;
    other_role.role = "AXCheckBox".into();
    let mut other_name = a.clone();
    other_name.node = 5;
    other_name.name = Some("different".into());
    let kept = refine(vec![a, twin, moved, other_role, other_name]);
    assert_eq!(nodes_of(&kept), vec![1, 3, 4, 5]);
}

#[test]
fn order_ranks_text_fields_then_controls_then_rows_then_disabled_then_static_text() {
    let items = vec![
        cand("AXStaticText", 0, 0, false, true, 1),
        cand("AXRow", 0, 10, true, true, 2),
        cand("AXButton", 0, 20, true, false, 3),
        cand("AXLink", 0, 30, true, true, 4),
        cand("AXButton", 0, 40, true, true, 5),
        cand("AXMenuItem", 0, 50, true, true, 6),
        cand("AXSearchField", 0, 60, true, true, 7),
        cand("AXTextField", 0, 70, true, true, 8),
    ];
    let (ordered, _) = order_and_cap(items, 150, false);
    assert_eq!(nodes_of(&ordered), vec![7, 8, 4, 5, 6, 2, 3, 1]);
}

#[test]
fn order_puts_the_focused_element_first_even_among_text_fields() {
    let mut focused = cand("AXButton", 0, 500, true, true, 1);
    focused.focused = true;
    let items = vec![cand("AXTextField", 0, 0, true, true, 2), focused];
    let (ordered, _) = order_and_cap(items, 150, false);
    assert_eq!(nodes_of(&ordered), vec![1, 2]);
}

#[test]
fn the_cap_keeps_the_most_useful_elements_not_the_first_in_reading_order() {
    let mut items: Vec<_> = (0..10)
        .map(|i| cand("AXStaticText", 0, i * 20, false, true, i as u32))
        .collect();
    items.push(cand("AXButton", 0, 900, true, true, 100));
    items.push(cand("AXTextField", 0, 950, true, true, 101));
    let (kept, cut) = order_and_cap(items, 3, false);
    assert_eq!(nodes_of(&kept), vec![101, 100, 0]);
    assert!(cut);
}

#[test]
fn build_numbers_the_elements_after_filtering_so_each_id_names_its_own_element() {
    let a = cand("AXButton", 10, 10, true, true, 1);
    let mut twin = a.clone();
    twin.node = 2;
    let candidates = vec![
        unnamed(cand("AXButton", 0, 0, true, true, 3)),
        a,
        twin,
        cand("AXTextField", 0, 50, true, true, 4),
        cand("AXStaticText", 0, 90, false, true, 5),
        cand("AXButton", 100, 100, true, true, 6),
    ];
    let t = build_table(
        WalkResult {
            candidates,
            cut_short: false,
            web_focused: false,
        },
        1,
        1,
        mapping(),
        4,
    );
    let ids: Vec<u32> = t.table.elements.iter().map(|e| e.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4]);
    let nodes: Vec<u32> = ids
        .iter()
        .map(|id| t.lookup(*id).map(|(n, _)| n).unwrap_or(u32::MAX))
        .collect();
    assert_eq!(nodes, vec![4, 1, 6, 5]);
    let names: Vec<_> = t
        .table
        .elements
        .iter()
        .map(|e| e.name.clone().unwrap_or_default())
        .collect();
    assert_eq!(names, vec!["n4", "n1", "n6", "n5"]);
    assert!(t.lookup(5).is_none());
    assert!(!t.table.truncated);
}

#[test]
fn building_over_the_cap_marks_the_table_truncated_after_filtering() {
    let candidates = (0..6)
        .map(|i| cand("AXButton", i * 20, 0, true, true, i as u32))
        .collect();
    let t = build_table(
        WalkResult {
            candidates,
            cut_short: false,
            web_focused: false,
        },
        1,
        1,
        mapping(),
        5,
    );
    assert_eq!(t.table.elements.len(), 5);
    assert!(t.table.truncated);
}

#[test]
fn the_default_cap_is_forty_and_scales_the_candidate_limit() {
    assert_eq!(WalkLimits::default().max_elements, 40);
    assert_eq!(WalkLimits::drive().max_elements, 40);
    let l = WalkLimits::default().with_max_elements(25);
    assert_eq!(l.max_elements, 25);
    assert_eq!(l.max_candidates, 100);
}

#[test]
fn the_cap_setting_is_parsed_clamped_and_falls_back_to_the_default() {
    assert_eq!(parse_max_elements(None), 40);
    assert_eq!(parse_max_elements(Some("")), 40);
    assert_eq!(parse_max_elements(Some("abc")), 40);
    assert_eq!(parse_max_elements(Some("0")), 40);
    assert_eq!(parse_max_elements(Some(" 25 ")), 25);
    assert_eq!(parse_max_elements(Some("100000")), MAX_ELEMENTS);
}

#[test]
fn a_read_applies_the_configured_cap() {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(NodeSpec::new("AXWindow").frame(0.0, 0.0, 2000.0, 1000.0));
    tree.set_windows(app, &[win]);
    let buttons: Vec<usize> = (0..12)
        .map(|i| {
            tree.add(NodeSpec::new("AXButton").title(&format!("b{i}")).frame(
                10.0 + f64::from(i) * 100.0,
                100.0,
                80.0,
                40.0,
            ))
        })
        .collect();
    tree.set_children(win, &buttons);
    let core = SourceCore::new(
        Some(tree.node(app)),
        WalkLimits::default().with_max_elements(5),
    );
    let table = core.read(mapping(), 1).expect("table");
    assert_eq!(table.elements.len(), 5);
    assert!(table.truncated);
    drop(tree);
}

#[test]
fn the_first_walk_gets_a_tighter_time_budget_than_later_walks() {
    let l = WalkLimits::drive();
    assert!(l.walk_time(true) < l.walk_time(false));
    assert_eq!(l.walk_time(false), l.max_time);
    let b = WalkLimits::default();
    assert!(b.walk_time(true) <= b.walk_time(false));
}

fn two_button_app() -> (FakeTree, usize, usize, usize, usize) {
    let tree = FakeTree::new();
    let app = tree.add(NodeSpec::new("AXApplication"));
    let win = tree.add(
        NodeSpec::new("AXWindow")
            .title("Main")
            .frame(0.0, 0.0, 2000.0, 1000.0),
    );
    tree.set_windows(app, &[win]);
    let ok = tree.add(
        NodeSpec::new("AXButton")
            .title("OK")
            .frame(100.0, 100.0, 80.0, 40.0),
    );
    let field = tree.add(
        NodeSpec::new("AXTextField")
            .placeholder("Search")
            .frame(100.0, 300.0, 200.0, 40.0),
    );
    tree.set_children(win, &[ok, field]);
    (tree, app, win, ok, field)
}

#[test]
fn a_new_frame_with_identical_pixels_and_window_shape_still_walks_again() {
    let (tree, app, _win, ok, _field) = two_button_app();
    let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
    let first = core.read(mapping(), 1).expect("first");
    let walked = tree.calls_for(ok).len();
    tree.set_string(ok, attr::TITLE, "OK (on)");
    let second = core.read(mapping(), 2).expect("second");
    assert!(tree.calls_for(ok).len() > walked);
    assert_ne!(second.table_id, first.table_id);
    assert!(
        second
            .elements
            .iter()
            .any(|e| e.name.as_deref() == Some("OK (on)"))
    );
    drop(tree);
}
