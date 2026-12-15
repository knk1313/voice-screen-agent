//! Reading an app's accessibility tree into a numbered element table, and
//! re-checking a listed element before acting on it.
//!
//! Privacy: a password field (`AXSecureTextField`) and everything under it
//! is never read beyond its role and subrole, and never listed. Elements
//! whose centre is not on the frame are dropped, so nothing the screenshot
//! does not show reaches a model through the table.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vsa_types::{Element, ElementTable, GlobalPoint, Mapping, Rect};

use crate::node::{
    AxNode, CONTEXT_ROLES, GlobalRect, attr, is_actionable, is_secure, is_text_role,
};
use crate::text::clean_opt;

/// Most elements a table carries (what the prompt may hold).
pub(crate) use vsa_types::limits::MAX_TABLE_ELEMENTS as MAX_ELEMENTS;

/// Frames may differ by this many points from rounding alone.
pub(crate) const FRAME_TOLERANCE: f64 = 1.0;

/// Bounds on one tree walk, so a huge or hung app cannot stall a turn.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalkLimits {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_time: Duration,
    /// Candidates collected before the walk stops (the table keeps the best
    /// [`MAX_ELEMENTS`] of them).
    pub max_candidates: usize,
}

impl Default for WalkLimits {
    fn default() -> Self {
        Self {
            max_depth: 48,
            max_nodes: 4000,
            max_time: Duration::from_millis(250),
            max_candidates: MAX_ELEMENTS * 3,
        }
    }
}

/// What identifies an element when it is listed, and again right before
/// acting on it. The value is not part of it, so typing into a field does
/// not make the field stale.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Snapshot {
    pub role: String,
    /// Title, description, placeholder and identifier, joined.
    pub name_key: String,
    pub frame: GlobalRect,
    pub enabled: bool,
}

/// Why a listed element no longer matches; any of these is `stale_target`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Staleness {
    Gone,
    RoleChanged,
    NameChanged,
    FrameChanged,
}

/// `Ok` when `now` is still the element the table listed. Enabled state is
/// not compared here (a disabled element is reported separately).
pub(crate) fn check_stale(then: &Snapshot, now: Option<&Snapshot>) -> Result<(), Staleness> {
    let Some(now) = now else {
        return Err(Staleness::Gone);
    };
    if now.role != then.role {
        return Err(Staleness::RoleChanged);
    }
    if now.name_key != then.name_key {
        return Err(Staleness::NameChanged);
    }
    let a = [then.frame.x, then.frame.y, then.frame.w, then.frame.h];
    let b = [now.frame.x, now.frame.y, now.frame.w, now.frame.h];
    if a.iter()
        .zip(b.iter())
        .any(|(p, q)| (p - q).abs().is_nan() || (p - q).abs() > FRAME_TOLERANCE)
    {
        return Err(Staleness::FrameChanged);
    }
    Ok(())
}

/// The raw names of a node, read in a fixed order. Never call on a secure
/// node.
struct Names {
    title: Option<String>,
    description: Option<String>,
    placeholder: Option<String>,
    identifier: Option<String>,
}

impl Names {
    fn read<N: AxNode>(n: &N) -> Self {
        Self {
            title: n.string_attr(attr::TITLE),
            description: n.string_attr(attr::DESCRIPTION),
            placeholder: n.string_attr(attr::PLACEHOLDER),
            identifier: n.string_attr(attr::IDENTIFIER),
        }
    }

    fn key(&self) -> String {
        [
            &self.title,
            &self.description,
            &self.placeholder,
            &self.identifier,
        ]
        .iter()
        .map(|s| s.as_deref().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\u{1F}")
    }

    /// Best human name: title, label, placeholder, identifier.
    fn best(&self) -> Option<String> {
        [
            &self.title,
            &self.description,
            &self.placeholder,
            &self.identifier,
        ]
        .into_iter()
        .find_map(|s| clean_opt(s.clone()))
    }
}

/// Re-read what identifies `n` now. `None` when it is gone, has no frame, or
/// has become a password field (which is never read further).
pub(crate) fn snapshot_of<N: AxNode>(n: &N) -> Option<Snapshot> {
    let role = n.string_attr(attr::ROLE)?;
    if role.is_empty() {
        return None;
    }
    let subrole = n.string_attr(attr::SUBROLE).unwrap_or_default();
    if is_secure(&role, &subrole) {
        return None;
    }
    let frame = n.frame()?;
    let names = Names::read(n);
    Some(Snapshot {
        role,
        name_key: names.key(),
        frame,
        enabled: n.bool_attr(attr::ENABLED).unwrap_or(true),
    })
}

/// A global rect -> frame pixels. `None` when it is degenerate or its centre
/// is not on the frame. The result is clipped to the frame and at least
/// 1x1.
pub(crate) fn to_frame_rect(g: GlobalRect, m: &Mapping) -> Option<Rect> {
    if !g.is_finite() || g.w <= 1.0 || g.h <= 1.0 {
        return None;
    }
    if !(m.width_pt > 0.0 && m.height_pt > 0.0) || m.shot_w == 0 || m.shot_h == 0 {
        return None;
    }
    let (cx, cy) = g.center();
    m.to_shot(GlobalPoint::new(cx, cy))?;
    let sx = f64::from(m.shot_w) / m.width_pt;
    let sy = f64::from(m.shot_h) / m.height_pt;
    let w = f64::from(m.shot_w);
    let h = f64::from(m.shot_h);
    let x0 = ((g.x - m.origin_x) * sx).floor().clamp(0.0, w - 1.0);
    let y0 = ((g.y - m.origin_y) * sy).floor().clamp(0.0, h - 1.0);
    let x1 = ((g.x + g.w - m.origin_x) * sx).ceil().clamp(1.0, w);
    let y1 = ((g.y + g.h - m.origin_y) * sy).ceil().clamp(1.0, h);
    // All four are finite and within 0..=u32::MAX, so the casts are exact.
    let (x0, y0, x1, y1) = (x0 as i32, y0 as i32, x1 as i32, y1 as i32);
    Some(Rect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
}

/// One element found by the walk, before ordering and numbering.
#[derive(Clone, Debug)]
pub(crate) struct Candidate<N> {
    pub node: N,
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    pub rect: Rect,
    pub actionable: bool,
    pub snapshot: Snapshot,
}

/// What a walk found.
pub(crate) struct WalkResult<N> {
    pub candidates: Vec<Candidate<N>>,
    /// The walk stopped at a bound before seeing the whole tree.
    pub cut_short: bool,
}

/// Every window of the app we can reach: `AXWindows` can come back empty
/// (windows on another Space), so the main and focused windows are added.
pub(crate) fn app_windows<N: AxNode>(app: &N) -> Vec<N> {
    let mut out = app.nodes_attr(attr::WINDOWS);
    for extra in [
        app.node_attr(attr::MAIN_WINDOW),
        app.node_attr(attr::FOCUSED_WINDOW),
    ]
    .into_iter()
    .flatten()
    {
        if !out.iter().any(|w| w.same_as(&extra)) {
            out.push(extra);
        }
    }
    out
}

/// Look at one node and turn it into a candidate when it should be listed.
fn candidate<N: AxNode>(n: &N, role: &str, m: &Mapping) -> Option<Candidate<N>> {
    let actionable = is_actionable(role);
    if !actionable && !CONTEXT_ROLES.contains(&role) {
        return None;
    }
    let frame = n.frame()?;
    let rect = to_frame_rect(frame, m)?;
    let names = Names::read(n);
    let value = clean_opt(n.string_attr(attr::VALUE));
    let name = names.best();
    if !actionable && name.is_none() && value.is_none() {
        return None;
    }
    let enabled = n.bool_attr(attr::ENABLED).unwrap_or(true);
    Some(Candidate {
        node: n.clone(),
        role: role.to_owned(),
        name,
        value,
        rect,
        actionable,
        snapshot: Snapshot {
            role: role.to_owned(),
            name_key: names.key(),
            frame,
            enabled,
        },
    })
}

/// Depth-first walk over the app's windows, bounded by depth, node count,
/// time (`deadline`) and candidate count.
pub(crate) fn walk<N: AxNode>(
    roots: Vec<N>,
    m: &Mapping,
    limits: &WalkLimits,
    deadline: Instant,
) -> WalkResult<N> {
    let mut candidates = Vec::new();
    let mut stack: Vec<(N, usize)> = roots.into_iter().rev().map(|n| (n, 0)).collect();
    let mut seen = 0usize;
    let mut cut_short = false;
    while let Some((n, depth)) = stack.pop() {
        if seen >= limits.max_nodes
            || candidates.len() >= limits.max_candidates
            || Instant::now() >= deadline
        {
            cut_short = true;
            break;
        }
        seen += 1;
        let role = n.role();
        let subrole = n.string_attr(attr::SUBROLE).unwrap_or_default();
        if is_secure(&role, &subrole) {
            // Never read, never listed, and nothing under it either.
            continue;
        }
        if let Some(c) = candidate(&n, &role, m) {
            candidates.push(c);
        }
        // Text fields rarely hold more actionable children.
        if is_text_role(&role) {
            continue;
        }
        if depth >= limits.max_depth {
            cut_short = true;
            continue;
        }
        let children = n.nodes_attr(attr::CHILDREN);
        stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
    }
    WalkResult {
        candidates,
        cut_short,
    }
}

/// Order (actionable and enabled first, then actionable but disabled, then
/// context text; each group in reading order) and cap at `limit`. Returns
/// the kept candidates and whether any were cut.
pub(crate) fn order_and_cap<N>(
    mut items: Vec<Candidate<N>>,
    limit: usize,
) -> (Vec<Candidate<N>>, bool) {
    fn group<N>(c: &Candidate<N>) -> u8 {
        match (c.actionable, c.snapshot.enabled) {
            (true, true) => 0,
            (true, false) => 1,
            _ => 2,
        }
    }
    // A stable sort keeps the walk order for equal keys.
    items.sort_by_key(|c| (group(c), c.rect.y.div_euclid(8), c.rect.x));
    let cut = items.len() > limit;
    items.truncate(limit);
    (items, cut)
}

/// A table as handed out, plus what the executor needs to act on `#N`.
pub(crate) struct StoredTable<N> {
    pub table: Arc<ElementTable>,
    pub mapping: Mapping,
    /// Index `id - 1` holds element `id`.
    pub entries: Vec<(N, Snapshot)>,
}

impl<N: Clone> StoredTable<N> {
    pub fn lookup(&self, id: u32) -> Option<(N, Snapshot)> {
        let index = usize::try_from(id).ok()?.checked_sub(1)?;
        self.entries.get(index).cloned()
    }
}

/// Build the numbered table for one frame from walk results.
pub(crate) fn build_table<N>(
    result: WalkResult<N>,
    table_id: u64,
    frame_seq: u64,
    mapping: Mapping,
    limit: usize,
) -> StoredTable<N> {
    let (kept, cut) = order_and_cap(result.candidates, limit);
    let mut elements = Vec::with_capacity(kept.len());
    let mut entries = Vec::with_capacity(kept.len());
    for (i, c) in kept.into_iter().enumerate() {
        let id = u32::try_from(i + 1).unwrap_or(u32::MAX);
        elements.push(Element {
            id,
            role: c.role,
            name: c.name,
            value: c.value,
            enabled: c.snapshot.enabled,
            rect: c.rect,
        });
        entries.push((c.node, c.snapshot));
    }
    StoredTable {
        table: Arc::new(ElementTable {
            table_id,
            frame_seq,
            width: mapping.shot_w,
            height: mapping.shot_h,
            elements,
            truncated: cut || result.cut_short,
        }),
        mapping,
        entries,
    }
}

/// Reads tables for one app and remembers the newest, with live handles.
pub(crate) struct SourceCore<N> {
    app: Option<N>,
    limits: WalkLimits,
    next_id: AtomicU64,
    latest: Mutex<Option<Arc<StoredTable<N>>>>,
}

impl<N: AxNode> SourceCore<N> {
    pub fn new(app: Option<N>, limits: WalkLimits) -> Self {
        Self {
            app,
            limits,
            next_id: AtomicU64::new(1),
            latest: Mutex::new(None),
        }
    }

    pub fn app(&self) -> Option<&N> {
        self.app.as_ref()
    }

    /// Blocking: walk the tree and store the result as the newest table.
    /// `None` when there is no app or no window to read.
    pub fn read(&self, mapping: Mapping, frame_seq: u64) -> Option<Arc<ElementTable>> {
        let app = self.app.as_ref()?;
        let deadline = Instant::now() + self.limits.max_time;
        let roots = app_windows(app);
        if roots.is_empty() {
            return None;
        }
        let result = walk(roots, &mapping, &self.limits, deadline);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let stored = build_table(result, id, frame_seq, mapping, MAX_ELEMENTS);
        let table = Arc::clone(&stored.table);
        let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(Arc::new(stored));
        Some(table)
    }

    pub fn latest(&self) -> Option<Arc<StoredTable<N>>> {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeTree, NodeSpec};

    fn mapping() -> Mapping {
        // 1000x500 screenshot of a 2000x1000 pt display at the origin.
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
        // Partly off the left edge, centre on frame: clipped.
        assert_eq!(
            to_frame_rect(GlobalRect::new(-40.0, 0.0, 100.0, 10.0), &m),
            Some(Rect::new(0, 0, 30, 5))
        );
        // Centre off the frame: dropped.
        assert_eq!(
            to_frame_rect(GlobalRect::new(-100.0, 0.0, 100.0, 10.0), &m),
            None
        );
        assert_eq!(
            to_frame_rect(GlobalRect::new(1990.0, 990.0, 40.0, 40.0), &m),
            None
        );
        // Degenerate.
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
        // On the main display: not this frame.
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

    fn cand(
        role: &str,
        x: i32,
        y: i32,
        actionable: bool,
        enabled: bool,
        tag: u32,
    ) -> Candidate<u32> {
        let mut s = snap(role, "", [0.0, 0.0, 10.0, 10.0]);
        s.enabled = enabled;
        Candidate {
            node: tag,
            role: role.into(),
            name: None,
            value: None,
            rect: Rect::new(x, y, 10, 10),
            actionable,
            snapshot: s,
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
        let (all, cut) = order_and_cap(items.clone(), 150);
        assert_eq!(
            all.iter().map(|c| c.node).collect::<Vec<_>>(),
            vec![5, 6, 3, 2, 4, 1]
        );
        assert!(!cut);
        let (few, cut) = order_and_cap(items, 2);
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

    /// A window with a button, a labelled text, an unlabelled text, a
    /// password field holding a child, an off-screen button and a nested
    /// group.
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

        // The password field: only role and subrole were asked; its value,
        // title and frame never; its child not at all.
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

        // The newest table is stored with live handles for the executor.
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
        assert_eq!(t.as_ref().map(|t| t.elements.len()), Some(MAX_ELEMENTS));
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
}
