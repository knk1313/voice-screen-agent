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
    AttrValue, AxNode, CONTEXT_ROLES, GlobalRect, ReadError, attr, frame_from, is_actionable,
    is_secure, is_text_role,
};
use crate::text::clean_opt;

/// Most elements a table carries (what the prompt may hold).
pub(crate) use vsa_types::limits::MAX_TABLE_ELEMENTS as MAX_ELEMENTS;

/// Frames may differ by this many points from rounding alone.
pub(crate) const FRAME_TOLERANCE: f64 = 1.0;

/// Bounds on one tree walk, so a huge or hung app cannot stall a turn.
///
/// Time: the walk never starts a cross-process call after `max_time`, and
/// one node costs at most two calls (role and subrole, then the rest in one
/// batch), each bounded by the process-wide AX messaging timeout. Hitting
/// any bound marks the table `truncated` and keeps what was found.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalkLimits {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_time: Duration,
    /// Candidates collected before the walk stops (the table keeps the best
    /// [`MAX_ELEMENTS`] of them).
    pub max_candidates: usize,
    /// Reads answered "cannot complete" before the app counts as not
    /// answering and the walk stops.
    pub max_not_answering: usize,
}

impl Default for WalkLimits {
    fn default() -> Self {
        Self {
            max_depth: 48,
            max_nodes: 4000,
            // Batched reads make a node cost one or two calls; about a
            // second covers a few thousand nodes in a responsive app. The
            // read runs on a blocking worker thread.
            max_time: Duration::from_millis(1000),
            max_candidates: MAX_ELEMENTS * 3,
            max_not_answering: 3,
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

/// The raw names of a node, in a fixed order. Only ever read from a node
/// whose role and subrole showed it is not a password field.
struct Names {
    title: Option<String>,
    description: Option<String>,
    placeholder: Option<String>,
    identifier: Option<String>,
}

/// What a listed node is read for, in one batch after its role: frame,
/// names, value, enabled. Children are appended when the walk descends.
const LISTED: [&str; 8] = [
    attr::POSITION,
    attr::SIZE,
    attr::TITLE,
    attr::DESCRIPTION,
    attr::PLACEHOLDER,
    attr::IDENTIFIER,
    attr::VALUE,
    attr::ENABLED,
];

/// What a multi-line text area is read for: like [`LISTED`], with its
/// character count in place of its value. Review round 2, L5: a document
/// or a terminal's scrollback is an `AXTextArea`, and copying its whole
/// text across processes to keep 200 characters is wasteful; the value is
/// read in a second call only when it is short.
const LISTED_TEXT_AREA: [&str; 8] = [
    attr::POSITION,
    attr::SIZE,
    attr::TITLE,
    attr::DESCRIPTION,
    attr::PLACEHOLDER,
    attr::IDENTIFIER,
    attr::NUMBER_OF_CHARACTERS,
    attr::ENABLED,
];

/// The longest text-area value that is read at all, in characters.
pub(crate) const MAX_TEXT_AREA_READ: i64 = 2_000;

/// The role whose value is read only when short.
const TEXT_AREA: &str = "AXTextArea";

/// What a node that is only passed through is read for: its frame (to skip
/// subtrees off the display). Children are appended when the walk descends.
const PASS: [&str; 2] = [attr::POSITION, attr::SIZE];

/// What identifies a listed element again before acting on it: like
/// [`LISTED`] without the value.
const RECHECK: [&str; 7] = [
    attr::POSITION,
    attr::SIZE,
    attr::TITLE,
    attr::DESCRIPTION,
    attr::PLACEHOLDER,
    attr::IDENTIFIER,
    attr::ENABLED,
];

impl Names {
    /// Four values in the order title, description, placeholder, identifier.
    fn take<N>(next: &mut impl FnMut() -> AttrValue<N>) -> Self {
        Self {
            title: next().text(),
            description: next().text(),
            placeholder: next().text(),
            identifier: next().text(),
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

/// Re-read what identifies `n` now, in two calls: role and subrole, then
/// the rest. `None` when it is gone, has no frame, or has become a password
/// field (which is never read further).
pub(crate) fn snapshot_of<N: AxNode>(n: &N) -> Option<Snapshot> {
    let (role, subrole) = n.role_and_subrole().ok()?;
    if role.is_empty() || is_secure(&role, &subrole) {
        return None;
    }
    let mut values = n.read_attrs(&RECHECK).ok()?.into_iter();
    let mut next = || values.next().unwrap_or(AttrValue::Missing);
    let pos = next();
    let size = next();
    let frame = frame_from(&pos, &size)?;
    let names = Names::take(&mut next);
    let enabled = next().flag().unwrap_or(true);
    Some(Snapshot {
        role,
        name_key: names.key(),
        frame,
        enabled,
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

/// Every window of the app we can reach, in the order the walk spends its
/// budget on them: the focused window, the main window, then `AXWindows`.
/// `AXWindows` can come back empty (windows on another Space), so, as the
/// reference client does, the focused element's window and the app's
/// `AXWindow` children are added too. Each window is listed once.
pub(crate) fn app_windows<N: AxNode>(app: &N) -> Vec<N> {
    let Ok(values) = app.read_attrs(&[
        attr::FOCUSED_WINDOW,
        attr::MAIN_WINDOW,
        attr::WINDOWS,
        attr::FOCUSED_ELEMENT,
        attr::CHILDREN,
    ]) else {
        return Vec::new();
    };
    let mut values = values.into_iter();
    let mut next = || values.next().unwrap_or(AttrValue::Missing);
    let focused_window = next().into_node();
    let main_window = next().into_node();
    let windows = next().into_nodes();
    let focused = next().into_node();
    let children = next().into_nodes();

    let mut out: Vec<N> = Vec::new();
    let mut add = |w: N| {
        if !out.iter().any(|o| o.same_as(&w)) {
            out.push(w);
        }
    };
    focused_window.into_iter().for_each(&mut add);
    main_window.into_iter().for_each(&mut add);
    windows.into_iter().for_each(&mut add);
    if let Some(f) = focused
        && let Ok(v) = f.read_attrs(&[attr::ROLE, attr::WINDOW])
    {
        let mut v = v.into_iter();
        let is_window = v
            .next()
            .and_then(|r| r.text())
            .is_some_and(|r| r == "AXWindow");
        let window = v.next().and_then(AttrValue::into_node);
        if is_window {
            add(f);
        } else if let Some(w) = window {
            add(w);
        }
    }
    for c in children {
        if c.role() == "AXWindow" {
            add(c);
        }
    }
    out
}

/// What the second call returned for a node that is not a password field.
struct NodeRead<N> {
    frame: Option<GlobalRect>,
    /// Present for listed roles only.
    listed: Option<(Names, Option<String>, bool)>,
    children: Vec<N>,
}

/// The second call for a node whose role and subrole showed it is not a
/// password field: frame, plus names, value and enabled for listed roles,
/// plus children when the walk descends. `Ok(None)` when nothing is needed.
fn read_rest<N: AxNode>(
    n: &N,
    role: &str,
    listed: bool,
    descend: bool,
) -> Result<Option<NodeRead<N>>, ReadError> {
    if !listed && !descend {
        return Ok(None);
    }
    let text_area = listed && role == TEXT_AREA;
    let mut names: Vec<&str> = if text_area {
        LISTED_TEXT_AREA.to_vec()
    } else if listed {
        LISTED.to_vec()
    } else {
        PASS.to_vec()
    };
    if descend {
        names.push(attr::CHILDREN);
    }
    let mut values = n.read_attrs(&names)?.into_iter();
    let mut next = || values.next().unwrap_or(AttrValue::Missing);
    let pos = next();
    let size = next();
    let frame = frame_from(&pos, &size);
    let listed = listed.then(|| {
        let names = Names::take(&mut next);
        let value = next();
        let enabled = next().flag().unwrap_or(true);
        (names, value, enabled)
    });
    let children = if descend {
        next().into_nodes()
    } else {
        Vec::new()
    };
    let listed = listed.map(|(names, value, enabled)| {
        let value = if text_area {
            short_text_area_value(n, &value)
        } else {
            value.text()
        };
        (names, value, enabled)
    });
    Ok(Some(NodeRead {
        frame,
        listed,
        children,
    }))
}

/// A text area's value, read in its own call only when `count` (its
/// `AXNumberOfCharacters`) says it is short, or when the area does not
/// report a count.
fn short_text_area_value<N: AxNode>(n: &N, count: &AttrValue<N>) -> Option<String> {
    match count {
        AttrValue::Int(c) if *c > MAX_TEXT_AREA_READ => None,
        AttrValue::Int(0) => None,
        _ => n
            .read_attrs(&[attr::VALUE])
            .ok()?
            .into_iter()
            .next()
            .and_then(|v| v.text()),
    }
}

/// Turn a read node into a candidate when it should be listed.
fn candidate<N: AxNode>(
    n: &N,
    role: &str,
    frame: Option<GlobalRect>,
    listed: (Names, Option<String>, bool),
    m: &Mapping,
) -> Option<Candidate<N>> {
    let actionable = is_actionable(role);
    let frame = frame?;
    let rect = to_frame_rect(frame, m)?;
    let (names, value, enabled) = listed;
    let value = clean_opt(value);
    let name = names.best();
    if !actionable && name.is_none() && value.is_none() {
        return None;
    }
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

/// Depth-first walk over the app's windows (in [`app_windows`] order),
/// bounded by depth, node count, time (`deadline`), candidate count and
/// an app that stops answering. A subtree whose frame lies wholly off the
/// frame's display is skipped.
///
/// Privacy: the first call on every node asks for role and subrole only;
/// a password field gets no second call, and nothing under it is visited.
pub(crate) fn walk<N: AxNode>(
    roots: Vec<N>,
    m: &Mapping,
    limits: &WalkLimits,
    deadline: Instant,
) -> WalkResult<N> {
    let display = GlobalRect::new(m.origin_x, m.origin_y, m.width_pt, m.height_pt);
    let mut candidates = Vec::new();
    let mut stack: Vec<(N, usize)> = roots.into_iter().rev().map(|n| (n, 0)).collect();
    let mut seen = 0usize;
    let mut not_answering = 0usize;
    let mut cut_short = false;
    // Counts a failed read; true when the app has stopped answering.
    let mut hung = |e: ReadError| {
        if e == ReadError::NotAnswering {
            not_answering += 1;
        }
        not_answering >= limits.max_not_answering
    };
    while let Some((n, depth)) = stack.pop() {
        if seen >= limits.max_nodes
            || candidates.len() >= limits.max_candidates
            || Instant::now() >= deadline
        {
            cut_short = true;
            break;
        }
        seen += 1;
        let (role, subrole) = match n.role_and_subrole() {
            Ok(rs) => rs,
            Err(e) => {
                if hung(e) {
                    cut_short = true;
                    break;
                }
                continue;
            }
        };
        if is_secure(&role, &subrole) {
            // Never read further, never listed, and nothing under it either.
            continue;
        }
        let listed = is_actionable(&role) || CONTEXT_ROLES.contains(&role.as_str());
        // Text fields rarely hold more actionable children.
        let text = is_text_role(&role);
        let descend = !text && depth < limits.max_depth;
        if !text && depth >= limits.max_depth {
            cut_short = true;
        }
        if Instant::now() >= deadline {
            cut_short = true;
            break;
        }
        let read = match read_rest(&n, &role, listed, descend) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => {
                if hung(e) {
                    cut_short = true;
                    break;
                }
                continue;
            }
        };
        if read
            .frame
            .is_some_and(|f| f.is_proper() && !f.intersects(&display))
        {
            // Wholly off this display: nothing under it can be listed.
            continue;
        }
        if let Some(l) = read.listed
            && let Some(c) = candidate(&n, &role, read.frame, l, m)
        {
            candidates.push(c);
        }
        stack.extend(read.children.into_iter().rev().map(|c| (c, depth + 1)));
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

/// Asks the app to build its full accessibility tree (review X-L8).
///
/// Electron apps expose almost nothing until a screen reader is detected;
/// setting `AXManualAccessibility` to true on the application element is
/// their documented opt-in, and recent Chromium builds honour it too. Other
/// apps answer "attribute unsupported", which is ignored. This only makes
/// the tree readable: it presses, focuses and types nothing, so it is done
/// in dry runs as well. `AXEnhancedUserInterface` (the attribute VoiceOver
/// sets) is deliberately not set: it is known to change app behaviour
/// (window animations, slower Chrome, window managers misbehaving).
///
/// Review round 2, L7: Electron apps keep the full tree (more memory and
/// CPU) for as long as the attribute stays set, so [`FullTree`] sets it
/// back to false when dropped, unless it was already on before we came.
pub(crate) struct FullTree<N: AxNode> {
    /// The app we turned the attribute on for.
    turned_on: Option<N>,
}

impl<N: AxNode> FullTree<N> {
    /// Ask `app` for its full tree (see above).
    pub fn request(app: &N) -> Self {
        let already_on = app
            .read_attrs(&[attr::MANUAL_ACCESSIBILITY])
            .ok()
            .and_then(|v| v.into_iter().next())
            .and_then(|v| v.flag())
            == Some(true);
        if already_on {
            return Self { turned_on: None };
        }
        let accepted = app.set_bool(attr::MANUAL_ACCESSIBILITY, true);
        Self {
            turned_on: accepted.then(|| app.clone()),
        }
    }

    /// True when this guard turned the attribute on (and will turn it off).
    #[cfg(test)]
    pub fn turned_on(&self) -> bool {
        self.turned_on.is_some()
    }
}

impl<N: AxNode> Drop for FullTree<N> {
    fn drop(&mut self) {
        if let Some(app) = self.turned_on.take() {
            let _ = app.set_bool(attr::MANUAL_ACCESSIBILITY, false);
        }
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

    /// Blocking: walk the tree and store the result as the newest table,
    /// the one `#N` resolves against. `None` when there is no app or no
    /// window to read.
    ///
    /// A second read for the frame the newest table was read for (same
    /// `frame_seq` and mapping) returns that table without walking again
    /// and without replacing it, so ids already shown to the planner keep
    /// pointing at the same elements (review A-M9).
    pub fn read(&self, mapping: Mapping, frame_seq: u64) -> Option<Arc<ElementTable>> {
        let app = self.app.as_ref()?;
        if let Some(stored) = self.latest()
            && stored.table.frame_seq == frame_seq
            && stored.mapping == mapping
        {
            return Some(Arc::clone(&stored.table));
        }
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

    /// The newest table with its live handles. Cheap: one uncontended lock
    /// and an `Arc` clone; never walks the tree and never replaces the
    /// table (the walk itself runs without holding the lock).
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
        // With batched reads: exactly one call, for role and subrole.
        assert_eq!(tree.calls_for(pw), vec![vec!["AXRole", "AXSubrole"]]);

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

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn h2_batched_reads_cost_one_or_two_calls_per_node() {
        let (tree, app) = sample();
        let core = SourceCore::new(Some(app), WalkLimits::default());
        assert!(core.read(mapping(), 1).is_some());
        let head = strs(&["AXRole", "AXSubrole"]);
        // A listed button: role first, then everything else in one call.
        let ok = tree.find_by_title("  OK\n");
        let mut listed = strs(&LISTED);
        listed.push("AXChildren".into());
        assert_eq!(tree.calls_for(ok), vec![head.clone(), listed]);
        // A listed text field: no children asked (the walk does not
        // descend into it).
        let field = tree.find("AXPlaceholderValue", "Search");
        assert_eq!(tree.calls_for(field), vec![head.clone(), strs(&LISTED)]);
        // A group that is only passed through: frame and children.
        let group = tree.find("AXRole", "AXGroup");
        assert_eq!(
            tree.calls_for(group),
            vec![head, strs(&["AXPosition", "AXSize", "AXChildren"])]
        );
    }

    #[test]
    fn h2_default_budget_is_about_one_second() {
        assert_eq!(WalkLimits::default().max_time, Duration::from_millis(1000));
    }

    #[test]
    fn h2_focused_window_first_then_main_then_others() {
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
        // A walk cut short spends its budget on the focused window.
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
    fn h2_subtrees_off_the_display_are_skipped() {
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
        // A container without a usable frame is still walked.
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
    fn l7_windows_from_the_focused_element_and_app_children() {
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
        // A focused window is itself the window.
        tree.set_focused(Some(child_win));
        let order: Vec<usize> = app_windows(&tree.node(app))
            .iter()
            .map(|n| n.id())
            .collect();
        assert_eq!(order, vec![child_win, via_focus]);
    }

    #[test]
    fn m8_a_hung_app_stops_the_walk_and_marks_the_table_truncated() {
        let (tree, app) = wide_tree(20);
        // One node not answering is skipped; the walk goes on.
        let b0 = tree.find_by_title("b0");
        tree.set_not_answering(b0);
        let r = walk(app_windows(&app), &mapping(), &WalkLimits::default(), far());
        assert_eq!(r.candidates.len(), 19);
        assert!(!r.cut_short);
        // Three of them: the app counts as hung; nothing after is read.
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
    fn m8_the_walk_deadline_bounds_slow_nodes() {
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
        // 50 nodes x 2 calls x 5 ms would be 500 ms.
        assert!(started.elapsed() < Duration::from_millis(250));
        let n = t.as_ref().map_or(0, |t| t.elements.len());
        assert!(n > 0 && n < 50, "{n}");
        assert_eq!(t.map(|t| t.truncated), Some(true));
    }

    #[test]
    fn m9_latest_is_cheap_and_a_reread_of_the_same_frame_keeps_the_table() {
        let (tree, app) = sample();
        let core = SourceCore::new(Some(app), WalkLimits::default());
        assert!(core.latest().is_none());
        let first = core.read(mapping(), 5).map(|t| t.table_id);
        let calls = tree.call_count();
        // `latest` makes no AX call and returns the same table.
        for _ in 0..3 {
            assert_eq!(core.latest().map(|s| s.table.table_id), first);
        }
        assert_eq!(tree.call_count(), calls);
        // Reading again for the same frame neither walks nor replaces.
        assert_eq!(core.read(mapping(), 5).map(|t| t.table_id), first);
        assert_eq!(tree.call_count(), calls);
        assert_eq!(core.latest().map(|s| s.table.table_id), first);
        // A new frame is a new read.
        let second = core.read(mapping(), 6).map(|t| t.table_id);
        assert_ne!(second, first);
        assert!(tree.call_count() > calls);
    }

    #[test]
    fn l8_request_full_tree_sets_manual_accessibility() {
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
    fn r2_l7_manual_accessibility_is_cleared_when_the_source_goes() {
        let tree = FakeTree::new();
        let electron = tree.add(NodeSpec::new("AXApplication").settable("AXManualAccessibility"));
        drop(FullTree::request(&tree.node(electron)));
        let sets: Vec<String> = tree.sets().into_iter().map(|(_, _, v)| v).collect();
        assert_eq!(sets, vec!["true".to_owned(), "false".to_owned()]);
    }

    #[test]
    fn r2_l7_manual_accessibility_found_on_is_left_on() {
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
    fn r2_l5_a_long_text_area_value_is_not_copied() {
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
        // The short text area takes two calls; a text field still one.
        assert_eq!(tree.calls_for(note).len(), 3);
        assert_eq!(tree.calls_for(field).len(), 2);
    }
}
