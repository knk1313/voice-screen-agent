//! アプリの accessibility ツリーを番号つきの要素テーブルに読み込み、列挙した要素を
//! 操作する前に再確認する。
//!
//! プライバシー: パスワードフィールド(`AXSecureTextField`)とその配下は、role と
//! subrole 以外は決して読まず、列挙もしない。中心がフレーム上にない要素は捨てる。
//! そのため、スクリーンショットに写らないものがテーブル経由でモデルに届くことはない。

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vsa_types::limits::DEFAULT_TABLE_ELEMENTS;
use vsa_types::{Element, ElementTable, Frame, GlobalPoint, Mapping, Rect};

use crate::node::{
    AttrValue, AxNode, CONTEXT_ROLES, GlobalRect, ReadError, attr, frame_from, is_actionable,
    is_secure, is_text_role,
};
use crate::text::clean_opt;

/// テーブルが持つ要素の最大数(プロンプトに入れられる量)。
pub(crate) use vsa_types::limits::MAX_TABLE_ELEMENTS as MAX_ELEMENTS;

/// 丸めだけで、フレームがこのポイント数までずれることがある。
pub(crate) const FRAME_TOLERANCE: f64 = 1.0;

/// 1回のツリー走査の上限。巨大なアプリやハングしたアプリが、1ターンを止めないように
/// する。
///
/// 時間: 走査は `max_time` を過ぎたらプロセス間呼び出しを始めない。ノード1つにかかるのは
/// 最大2回の呼び出し(role と subrole、続けて残りを1回のバッチで)で、それぞれ
/// プロセス全体の AX メッセージのタイムアウトで上限が決まる。どの上限に達しても、
/// テーブルに `truncated` の印を付け、見つかったものは残す。
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalkLimits {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_time: Duration,
    /// アプリの最初の走査に使う時間。以降は `max_time`。
    pub first_max_time: Duration,
    /// テーブルが残す要素の数(最大 [`MAX_ELEMENTS`])。
    pub max_elements: usize,
    /// 走査が止まるまでに集める候補の数(テーブルは、そのうち最良の
    /// `max_elements` 個を残す)。
    pub max_candidates: usize,
    /// アプリが応答していないとみなして走査を止めるまでに、"cannot complete" が
    /// 返ってよい読み取りの回数。
    pub max_not_answering: usize,
}

impl Default for WalkLimits {
    fn default() -> Self {
        Self {
            max_depth: 48,
            max_nodes: 4000,
            // バッチ読み取りにより、ノード1つにかかる呼び出しは1〜2回になる。応答する
            // アプリなら、約1秒で数千ノードをカバーできる。読み取りはブロッキングの
            // ワーカースレッドで走る。
            max_time: Duration::from_millis(1000),
            first_max_time: Duration::from_millis(1000),
            max_elements: DEFAULT_TABLE_ELEMENTS,
            max_candidates: DEFAULT_TABLE_ELEMENTS * CANDIDATES_PER_ELEMENT,
            max_not_answering: 3,
        }
    }
}

/// 残す要素1つにつき集める候補の数。並べ替えて切る前に、役に立つ要素が走査の後ろの
/// ほうにあっても拾えるようにする。
const CANDIDATES_PER_ELEMENT: usize = 4;

/// `VSA_MAX_ELEMENTS` の値から、テーブルが残す要素の数を決める。空、数字でない、0 は
/// 既定値。大きすぎる値は [`MAX_ELEMENTS`] に丸める。
pub(crate) fn parse_max_elements(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .map_or(DEFAULT_TABLE_ELEMENTS, |n| n.min(MAX_ELEMENTS))
}

impl WalkLimits {
    /// Drive モードは、プランナーを呼ぶ前に毎ターン最前面のアプリを読む。
    /// そのため予算を短くしてある。最初の走査はさらに短い。
    pub fn drive() -> Self {
        Self {
            max_time: Duration::from_millis(800),
            first_max_time: Duration::from_millis(500),
            ..Self::default()
        }
    }

    /// 残す要素の数を変える。候補の上限もそれに合わせる。
    pub fn with_max_elements(self, n: usize) -> Self {
        let n = n.clamp(1, MAX_ELEMENTS);
        Self {
            max_elements: n,
            max_candidates: n * CANDIDATES_PER_ELEMENT,
            ..self
        }
    }

    /// 環境変数 `VSA_MAX_ELEMENTS` の数を使う。
    pub fn with_env_max_elements(self) -> Self {
        self.with_max_elements(parse_max_elements(
            std::env::var("VSA_MAX_ELEMENTS").ok().as_deref(),
        ))
    }

    /// 走査に使える時間。`first` は、そのアプリで最初の走査。
    pub fn walk_time(&self, first: bool) -> Duration {
        if first {
            self.first_max_time.min(self.max_time)
        } else {
            self.max_time
        }
    }
}

/// 要素を列挙するときと、操作する直前に再度、その要素を識別するもの。値は含まない。
/// そのため、フィールドに入力しても、そのフィールドが古い扱いにならない。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Snapshot {
    pub role: String,
    /// title、description、placeholder、identifier を連結したもの。
    pub name_key: String,
    pub frame: GlobalRect,
    pub enabled: bool,
}

/// 列挙した要素がもう一致しない理由。どれも `stale_target` になる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Staleness {
    Gone,
    RoleChanged,
    NameChanged,
    FrameChanged,
}

/// `now` が、テーブルが列挙した要素と同じものであれば `Ok`。有効かどうかの状態は
/// ここでは比べない(無効な要素は別に報告する)。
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

/// ノードの生の名前を、決まった順で。role と subrole を読んでパスワードフィールド
/// でないと分かったノードからしか読まない。
struct Names {
    title: Option<String>,
    description: Option<String>,
    placeholder: Option<String>,
    identifier: Option<String>,
}

/// 列挙するノードについて、role の後に1回のバッチで読むもの。frame、名前、値、
/// enabled。走査が降りるときは、子も追加する。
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

/// 複数行のテキストエリアについて読むもの。[`LISTED`] と同じだが、値の代わりに
/// 文字数を読む。ドキュメントやターミナルのスクロールバックは `AXTextArea` で、
/// 200文字を残すためにその全文をプロセス間でコピーするのは無駄である。値は、短い
/// ときだけ2回目の呼び出しで読む。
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

/// 値を読む対象にするテキストエリアの値の最大長(文字数)。
pub(crate) const MAX_TEXT_AREA_READ: i64 = 2_000;

/// 値を短いときだけ読む role。
const TEXT_AREA: &str = "AXTextArea";

/// 通過するだけのノードについて読むもの。frame(ディスプレイの外にあるサブツリーを
/// 飛ばすため)。走査が降りるときは、子も追加する。
const PASS: [&str; 2] = [attr::POSITION, attr::SIZE];

/// 操作の前に、列挙した要素をもう一度識別するもの。[`LISTED`] から値を除いたもの。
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
    /// title、description、placeholder、identifier の順の4つの値。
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

    /// 人が読める最良の名前。title、label、placeholder、identifier の順。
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

/// `n` を今識別するものを2回の呼び出し(role と subrole、続けて残り)で読み直す。
/// 要素が消えた、frame がない、またはパスワードフィールドになった(それ以上は読まない)
/// 場合は `None`。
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

/// グローバルな rect からフレームのピクセルへ。縮退している場合や、中心がフレーム上に
/// ない場合は `None`。結果はフレームに収まるよう切り詰め、最低 1x1 にする。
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
    // 4つとも有限で 0..=u32::MAX の範囲にあるので、キャストは正確である。
    let (x0, y0, x1, y1) = (x0 as i32, y0 as i32, x1 as i32, y1 as i32);
    Some(Rect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
}

/// 走査で見つかった1つの要素。並べ替えと番号付けの前のもの。
#[derive(Clone, Debug)]
pub(crate) struct Candidate<N> {
    pub node: N,
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    pub rect: Rect,
    pub actionable: bool,
    pub snapshot: Snapshot,
    /// 見つかったウィンドウの添字([`app_windows`] の順)。0 はフォーカス中(最前面)の
    /// ウィンドウ。
    pub window: usize,
    /// web area の内側(ブラウザのページの内容、Electron のビュー)。
    pub in_web: bool,
    /// アプリのフォーカス中の要素。
    pub focused: bool,
}

/// 走査で見つかったもの。
pub(crate) struct WalkResult<N> {
    pub candidates: Vec<Candidate<N>>,
    /// ツリー全体を見終える前に、上限に達して走査が止まった。
    pub cut_short: bool,
    /// アプリのフォーカス中の要素が web area、またはその内側にある。ページの内容は
    /// テーブルでブラウザ自身のツールバーより前に置く。
    pub web_focused: bool,
}

/// ブラウザのページの内容(Chrome、Safari、Electron)の role。
pub(crate) const WEB_AREA: &str = "AXWebArea";

/// 名前のない web コントロールが、その内側のテキストから取る名前の最大長。
const MAX_OWNED_NAME: usize = 200;

/// 到達できるアプリのすべてのウィンドウ。走査が予算を使う順に並べる。フォーカス中の
/// ウィンドウ、メインウィンドウ、`AXWindows` の順。`AXWindows` は空で返ることがある
/// (別の Space にあるウィンドウ)ため、リファレンスクライアントと同様に、
/// フォーカス中の要素のウィンドウと、アプリの `AXWindow` の子も加える。各ウィンドウは
/// 1回だけ列挙する。
pub(crate) fn app_windows<N: AxNode>(app: &N) -> Vec<N> {
    app_roots(app).0
}

/// [`app_windows`] と、アプリのフォーカス中の要素(同じ呼び出しで読む)。
pub(crate) fn app_roots<N: AxNode>(app: &N) -> (Vec<N>, Option<N>) {
    let Ok(values) = app.read_attrs(&[
        attr::FOCUSED_WINDOW,
        attr::MAIN_WINDOW,
        attr::WINDOWS,
        attr::FOCUSED_ELEMENT,
        attr::CHILDREN,
    ]) else {
        return (Vec::new(), None);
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
    if let Some(f) = focused.clone()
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
    (out, focused)
}

/// パスワードフィールドでないノードについて、2回目の呼び出しが返したもの。
struct NodeRead<N> {
    frame: Option<GlobalRect>,
    /// 列挙する role の場合だけある。
    listed: Option<(Names, Option<String>, bool)>,
    children: Vec<N>,
}

/// role と subrole からパスワードフィールドでないと分かったノードへの、2回目の呼び出し。
/// frame に加え、列挙する role では名前、値、enabled、走査が降りる場合は子も読む。
/// 何も要らないときは `Ok(None)`。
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

/// テキストエリアの値。`count`(`AXNumberOfCharacters`)が短いと示す場合、または
/// エリアが文字数を報告しない場合にだけ、専用の呼び出しで読む。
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

/// 読んだノードを、列挙すべきときは候補にする。
fn candidate<N: AxNode>(
    n: &N,
    role: &str,
    frame: Option<GlobalRect>,
    listed: (Names, Option<String>, bool),
    m: &Mapping,
    at: &Place,
) -> Option<Candidate<N>> {
    let actionable = is_actionable(role);
    let frame = frame?;
    // ブラウザの viewport からスクロールで外れたページの内容も frame を報告し、
    // しばしばツールバーに重なる。そのため、ページが表示しているものだけを列挙する。
    if let Some(clip) = at.clip {
        let (cx, cy) = frame.center();
        if !clip.contains(cx, cy) {
            return None;
        }
    }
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
        window: at.window,
        in_web: at.clip.is_some(),
        focused: false,
    })
}

/// ノードの位置。そのウィンドウ、属する web area の viewport、そしてその上にある最も
/// 近い名前のない web コントロール(その名前を与えうる)。
#[derive(Clone, Copy, Debug)]
struct Place {
    window: usize,
    clip: Option<GlobalRect>,
    owner: Option<usize>,
}

/// アプリのウィンドウを([`app_windows`] の順に)深さ優先で走査する。深さ、ノード数、
/// 時間(`deadline`)、候補数、アプリが応答しなくなることで上限が決まる。frame が
/// 丸ごとそのフレームのディスプレイの外にあるサブツリーは飛ばす。
///
/// プライバシー: どのノードも、最初の呼び出しでは role と subrole だけを要求する。
/// パスワードフィールドには2回目の呼び出しをせず、その配下も訪れない。
#[cfg(test)]
pub(crate) fn walk<N: AxNode>(
    roots: Vec<N>,
    m: &Mapping,
    limits: &WalkLimits,
    deadline: Instant,
) -> WalkResult<N> {
    walk_focused(roots, None, m, limits, deadline)
}

/// [`walk`]。アプリのフォーカス中の要素を把握している(web area がフォーカスを
/// 持つかを判断するため)。
///
/// ブラウザのページ: `AXWebArea` の内側では、web area 自身の frame(その viewport)に
/// 重なるノードだけを訪れ、要素は中心がその内側にあるときだけ列挙する。名前のない
/// コントロール(テキストが子にあるリンク)は、内側の静的テキストから名前を取り、
/// そのテキスト自体は単独では列挙しない。`max_candidates` は操作できる要素の数を
/// 抑える。文脈用のテキストにも同じ大きさの専用の上限があるので、テキストだらけの
/// ページがリンクやボタンを押し出すことはない。
pub(crate) fn walk_focused<N: AxNode>(
    roots: Vec<N>,
    focused: Option<&N>,
    m: &Mapping,
    limits: &WalkLimits,
    deadline: Instant,
) -> WalkResult<N> {
    let display = GlobalRect::new(m.origin_x, m.origin_y, m.width_pt, m.height_pt);
    let mut candidates: Vec<Candidate<N>> = Vec::new();
    let mut actionable_count = 0usize;
    let mut context_count = 0usize;
    let mut web_focused = false;
    let mut stack: Vec<(N, usize, Place)> = roots
        .into_iter()
        .enumerate()
        .rev()
        .map(|(i, n)| {
            let at = Place {
                window: i,
                clip: None,
                owner: None,
            };
            (n, 0, at)
        })
        .collect();
    let mut seen = 0usize;
    let mut not_answering = 0usize;
    let mut cut_short = false;
    // 読み取りの失敗を数える。アプリが応答しなくなったら true。
    let mut hung = |e: ReadError| {
        if e == ReadError::NotAnswering {
            not_answering += 1;
        }
        not_answering >= limits.max_not_answering
    };
    while let Some((n, depth, at)) = stack.pop() {
        if seen >= limits.max_nodes
            || actionable_count >= limits.max_candidates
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
            // これ以上は読まず、列挙もせず、その配下も同様にする。
            continue;
        }
        let web_area = role == WEB_AREA;
        if !web_focused && (web_area || at.clip.is_some()) && focused.is_some_and(|f| f.same_as(&n))
        {
            web_focused = true;
        }
        let context = CONTEXT_ROLES.contains(&role.as_str());
        let listed = is_actionable(&role) || context;
        // テキストフィールドが、操作できる子を持つことはまれである。
        let text = is_text_role(&role);
        let descend = !text && depth < limits.max_depth;
        if !text && depth >= limits.max_depth {
            cut_short = true;
        }
        if Instant::now() >= deadline {
            cut_short = true;
            break;
        }
        // web area の frame は、列挙しなくても読む。内容を切り抜く viewport だから。
        let read = match read_rest(&n, &role, listed, descend || web_area) {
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
            // ディスプレイの外に丸ごと出ている。その配下は何も列挙できない。
            continue;
        }
        if let (Some(clip), Some(f)) = (at.clip, read.frame)
            && f.is_proper()
            && !f.intersects(&clip)
        {
            // viewport からスクロールで外れたページの内容。
            continue;
        }
        let mut child_at = at;
        if web_area {
            child_at.clip = read.frame.filter(GlobalRect::is_proper).or(at.clip);
            child_at.owner = None;
        }
        if let Some(l) = read.listed
            && let Some(mut c) = candidate(&n, &role, read.frame, l, m, &at)
        {
            c.focused = focused.is_some_and(|f| f.same_as(&n));
            let owned_text = context && at.clip.is_some() && at.owner.is_some();
            if owned_text {
                // 名前のない web コントロールのテキストが、その名前になる。
                let text = c.value.clone().or_else(|| c.name.clone());
                if let (Some(text), Some(owner)) =
                    (text, at.owner.and_then(|i| candidates.get_mut(i)))
                {
                    let name = owner.name.get_or_insert_with(String::new);
                    if name.chars().count() < MAX_OWNED_NAME {
                        if !name.is_empty() {
                            name.push(' ');
                        }
                        name.push_str(&text);
                        *name = name.chars().take(MAX_OWNED_NAME).collect();
                    }
                }
            } else if c.actionable {
                child_at.owner =
                    (c.name.is_none() && at.clip.is_some()).then_some(candidates.len());
                actionable_count += 1;
                candidates.push(c);
            } else if context_count < limits.max_candidates {
                context_count += 1;
                candidates.push(c);
            }
        }
        stack.extend(
            read.children
                .into_iter()
                .rev()
                .map(|c| (c, depth + 1, child_at)),
        );
    }
    WalkResult {
        candidates,
        cut_short,
        web_focused,
    }
}

/// 走査で拾った候補から、モデルの役に立たないものを除く。
///
/// - 名前も値もないコントロール(テキストの欄とフォーカス中の要素は除く)。位置は
///   スクリーンショットから分かり、行の長さだけが増える
/// - role、名前、値、位置がすべて同じ重複(最初の1つを残す)
///
/// 番号は、これを通したあとに振る。`#N` が指す要素が、読み手の見る一覧と食い違わない。
pub(crate) fn refine<N>(items: Vec<Candidate<N>>) -> Vec<Candidate<N>> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|c| {
            let labelled = c.name.is_some() || c.value.is_some();
            if !labelled && !c.focused && !is_text_role(&c.role) {
                return false;
            }
            let at = (c.rect.x, c.rect.y, c.rect.w, c.rect.h);
            seen.insert((c.role.clone(), c.name.clone(), c.value.clone(), at))
        })
        .collect()
}

/// 大きな組。操作できて有効なもの、操作できるが無効なもの、文脈用の文字の順。
fn group<N>(c: &Candidate<N>) -> u8 {
    match (c.actionable, c.snapshot.enabled) {
        (true, true) => 0,
        (true, false) => 1,
        _ => 2,
    }
}

/// 有効な操作できる要素の中の、役に立つ順。フォーカス中の要素、テキストの欄、普通の
/// コントロール(ボタン、リンク、メニュー項目、…)、行とセルの順。
fn tier<N>(c: &Candidate<N>) -> u8 {
    if c.focused {
        0
    } else if is_text_role(&c.role) {
        1
    } else if c.role == "AXRow" || c.role == "AXCell" {
        3
    } else {
        2
    }
}

/// 並べ替える(操作できて有効なもの、次に操作できるが無効なもの、次に文脈用のテキスト)。
/// そして `limit` で切る。残した候補と、切り捨てがあったかを返す。
///
/// 組の中では、最前面のウィンドウが他のウィンドウより先、`web_first`
/// (web area がフォーカスを持つ)ならページの内容がブラウザ自身のツールバーより先、
/// その中で [`tier`] の順、名前のある要素が名前のない要素より先、その後は読み順。
pub(crate) fn order_and_cap<N>(
    mut items: Vec<Candidate<N>>,
    limit: usize,
    web_first: bool,
) -> (Vec<Candidate<N>>, bool) {
    // stable sort なので、キーが等しいものは走査の順を保つ。
    items.sort_by_key(|c| {
        (
            group(c),
            c.window.min(1),
            web_first && !c.in_web,
            tier(c),
            c.name.is_none() && c.value.is_none(),
            c.rect.y.div_euclid(8),
            c.rect.x,
        )
    });
    let cut = items.len() > limit;
    items.truncate(limit);
    (items, cut)
}

/// 渡されるテーブルと、executor が `#N` を操作するのに必要なもの。
pub(crate) struct StoredTable<N> {
    pub table: Arc<ElementTable>,
    pub mapping: Mapping,
    /// 添字 `id - 1` が要素 `id` を持つ。
    pub entries: Vec<(N, Snapshot)>,
}

impl<N: Clone> StoredTable<N> {
    pub fn lookup(&self, id: u32) -> Option<(N, Snapshot)> {
        let index = usize::try_from(id).ok()?.checked_sub(1)?;
        self.entries.get(index).cloned()
    }
}

/// 走査の結果から、1つのフレームの番号つきテーブルを作る。
pub(crate) fn build_table<N>(
    result: WalkResult<N>,
    table_id: u64,
    frame_seq: u64,
    mapping: Mapping,
    limit: usize,
) -> StoredTable<N> {
    let (kept, cut) = order_and_cap(refine(result.candidates), limit, result.web_focused);
    let mut elements = Vec::with_capacity(kept.len());
    let mut entries = Vec::with_capacity(kept.len());
    let mut focused = None;
    for (i, c) in kept.into_iter().enumerate() {
        let id = u32::try_from(i + 1).unwrap_or(u32::MAX);
        if c.focused {
            focused = Some(id);
        }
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
            focused,
        }),
        mapping,
        entries,
    }
}

/// アプリに、フルの accessibility ツリーを構築するよう求める。
///
/// Electron アプリは、スクリーンリーダーが検出されるまで、ほとんど何も公開しない。
/// アプリケーション要素の `AXManualAccessibility` を true にするのが、文書化された
/// オプトインの方法で、最近の Chromium のビルドもこれに従う。それ以外のアプリは
/// 「属性が未対応」と答えるが、これは無視する。これはツリーを読めるようにするだけで、
/// press も focus も入力もしないので、dry run でも行う。`AXEnhancedUserInterface`
/// (VoiceOver が設定する属性)は、あえて設定しない。アプリの挙動を変えることが
/// 知られているため(ウィンドウのアニメーション、Chrome の低速化、ウィンドウ
/// マネージャの誤動作)。
///
/// Electron アプリは、この属性が設定されている間ずっと、フルツリー(より多くのメモリと
/// CPU)を保持し続ける。そのため [`FullTree`] は、drop されるときにこれを false に戻す。
/// ただし、こちらが来る前からオンだった場合は戻さない。
pub(crate) struct FullTree<N: AxNode> {
    /// 属性をオンにしたアプリ。
    turned_on: Option<N>,
}

impl<N: AxNode> FullTree<N> {
    /// `app` にフルツリーを求める(上を参照)。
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

    /// このガードが属性をオンにした(そして、オフに戻す)場合は true。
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

/// 同じ絵と同じウィンドウの形のとき、続けて前のテーブルを使い回してよい回数。内容が
/// 少しずつ変わっても、この回数のあとには必ず読み直す。
pub(crate) const MAX_CONSECUTIVE_REUSE: u32 = 3;

/// 形を調べるウィンドウの数(フォーカス中のものから)。
const SHAPE_WINDOWS: usize = 4;

/// ウィンドウ1つの形。タイトル、位置と大きさ、直下の子の数。
#[derive(Clone, Debug, PartialEq)]
struct WindowShape {
    title: Option<String>,
    frame: Option<GlobalRect>,
    children: usize,
}

/// フォーカス中の要素の形。値はテキストの欄だけ読む。メモリの中で比べるだけで、
/// 外には出さない。
#[derive(Clone, Debug, PartialEq)]
struct FocusShape {
    snapshot: Snapshot,
    value: Option<String>,
}

/// ツリーを走査せずに読める、アプリの外形。前のテーブルを読んだときと同じなら、
/// ウィンドウの並びと、フォーカス中のウィンドウと要素が変わっていない。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Shape {
    windows: Vec<WindowShape>,
    focus: Option<FocusShape>,
}

/// アプリの外形を読む(ウィンドウごとに1回、フォーカス中の要素に数回の呼び出し)。
/// 読めなかったら `None`。そのときは使い回さない。
fn shape_of<N: AxNode>(roots: &[N], focused: Option<&N>) -> Option<Shape> {
    let mut windows = Vec::new();
    for w in roots.iter().take(SHAPE_WINDOWS) {
        let mut v = w
            .read_attrs(&[attr::TITLE, attr::POSITION, attr::SIZE, attr::CHILDREN])
            .ok()?
            .into_iter();
        let mut next = || v.next().unwrap_or(AttrValue::Missing);
        let title = next().text();
        let pos = next();
        let size = next();
        let children = next().into_nodes().len();
        windows.push(WindowShape {
            title,
            frame: frame_from(&pos, &size),
            children,
        });
    }
    let focus = focused.and_then(|f| {
        let snapshot = snapshot_of(f)?;
        let value = if is_text_role(&snapshot.role) {
            f.read_attrs(&[attr::VALUE])
                .ok()
                .and_then(|v| v.into_iter().next())
                .and_then(|v| v.text())
        } else {
            None
        };
        Some(FocusShape { snapshot, value })
    });
    Some(Shape { windows, focus })
}

/// 前のテーブルを読んだときの状態。
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    /// そのときのスクリーンショットの鍵([`picture_key`])。形を読めなかったときは `None`。
    pub picture: Option<u64>,
    pub mapping: Mapping,
    pub shape: Shape,
    /// そのテーブルを、続けて使い回した回数。
    pub reused: u32,
}

/// スクリーンショットの鍵。同じ JPEG なら同じ値。絵が変わっていなければ、画面に見える
/// 内容も変わっていない。形だけでは分からないページの中の変化(ウィンドウは同じで、
/// 中身だけが変わる)を、この鍵が受け持つ。
pub(crate) fn picture_key(frame: &Frame) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    frame.width.hash(&mut h);
    frame.height.hash(&mut h);
    frame.jpeg.hash(&mut h);
    h.finish()
}

/// 前のテーブルを、今回の読み取りに使い回してよいか。絵(鍵があるときだけ)、
/// mapping、外形がすべて同じで、続けて使い回した回数が上限未満のとき。
pub(crate) fn can_reuse(
    prev: &Seen,
    picture: Option<u64>,
    mapping: &Mapping,
    shape: &Shape,
) -> bool {
    prev.picture.is_some()
        && prev.picture == picture
        && prev.mapping == *mapping
        && prev.shape == *shape
        && prev.reused < MAX_CONSECUTIVE_REUSE
}

/// 1つのアプリのテーブルを読み、最新のものを、生きたハンドルとともに覚えておく。
pub(crate) struct SourceCore<N> {
    app: Option<N>,
    limits: WalkLimits,
    next_id: AtomicU64,
    latest: Mutex<Option<Arc<StoredTable<N>>>>,
    seen: Mutex<Option<Seen>>,
}

impl<N: AxNode> SourceCore<N> {
    pub fn new(app: Option<N>, limits: WalkLimits) -> Self {
        Self {
            app,
            limits,
            next_id: AtomicU64::new(1),
            latest: Mutex::new(None),
            seen: Mutex::new(None),
        }
    }

    pub fn app(&self) -> Option<&N> {
        self.app.as_ref()
    }

    /// ブロッキング。ツリーを走査し、結果を最新のテーブルとして保存する。`#N` は
    /// このテーブルに対して解決される。アプリやウィンドウがなく、読めないときは `None`。
    /// 絵の鍵を渡さないので、使い回さない([`SourceCore::read_seen`])。
    ///
    /// 最新のテーブルを読んだフレームと同じフレーム(同じ `frame_seq` と mapping)への
    /// 2回目の読み取りは、再走査も置き換えもせずにそのテーブルを返す。そのため、
    /// プランナーにすでに見せた id は、同じ要素を指し続ける。
    pub fn read(&self, mapping: Mapping, frame_seq: u64) -> Option<Arc<ElementTable>> {
        self.read_seen(mapping, frame_seq, None)
    }

    /// [`SourceCore::read`]。`picture` は今のフレームの絵の鍵([`picture_key`])。
    /// 前のテーブルと絵、mapping、アプリの外形が同じなら([`can_reuse`])、走査せずに
    /// 前のテーブルを新しいフレームのものとして返す。要素の番号とハンドルは変わらない。
    /// 使い回しは、操作の前の確かめ直しがあるので、古い要素を押すことはない。
    pub fn read_seen(
        &self,
        mapping: Mapping,
        frame_seq: u64,
        picture: Option<u64>,
    ) -> Option<Arc<ElementTable>> {
        let app = self.app.as_ref()?;
        if let Some(stored) = self.latest()
            && stored.table.frame_seq == frame_seq
            && stored.mapping == mapping
        {
            return Some(Arc::clone(&stored.table));
        }
        let (roots, focused) = app_roots(app);
        if roots.is_empty() {
            return None;
        }
        let shape = shape_of(&roots, focused.as_ref());
        let prior = self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let (Some(prior), Some(shape), Some(stored)) = (&prior, &shape, self.latest())
            && can_reuse(prior, picture, &mapping, shape)
        {
            let table = Arc::new(ElementTable {
                frame_seq,
                ..(*stored.table).clone()
            });
            let reused = StoredTable {
                table: Arc::clone(&table),
                mapping,
                entries: stored.entries.clone(),
            };
            *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(reused));
            *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen {
                reused: prior.reused + 1,
                ..prior.clone()
            });
            return Some(table);
        }
        let deadline = Instant::now() + self.limits.walk_time(prior.is_none());
        let result = walk_focused(roots, focused.as_ref(), &mapping, &self.limits, deadline);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let stored = build_table(result, id, frame_seq, mapping, self.limits.max_elements);
        let table = Arc::clone(&stored.table);
        let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(Arc::new(stored));
        drop(slot);
        let readable = shape.is_some();
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen {
            picture: picture.filter(|_| readable),
            mapping,
            shape: shape.unwrap_or_default(),
            reused: 0,
        });
        Some(table)
    }

    /// 生きたハンドルを持つ最新のテーブル。軽い。競合のないロック1回と `Arc` の
    /// clone だけで、ツリーを走査することも、テーブルを置き換えることもない
    /// (走査自体はロックを保持せずに行う)。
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
    fn the_same_picture_and_window_shape_reuse_the_table_without_walking() {
        let (tree, app, _win, ok, _field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        let first = core.read_seen(mapping(), 1, Some(7)).expect("first");
        let walked = tree.calls_for(ok).len();
        assert!(walked > 0);
        let second = core.read_seen(mapping(), 2, Some(7)).expect("second");
        assert_eq!(tree.calls_for(ok).len(), walked);
        assert_eq!(second.frame_seq, 2);
        assert_eq!(second.table_id, first.table_id);
        assert_eq!(second.elements, first.elements);
        let latest = core.latest().expect("latest");
        assert_eq!(latest.table.frame_seq, 2);
        assert!(latest.lookup(1).is_some());
        drop(tree);
    }

    #[test]
    fn a_different_picture_walks_again() {
        let (tree, app, _win, ok, _field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        let first = core.read_seen(mapping(), 1, Some(7)).expect("first");
        let walked = tree.calls_for(ok).len();
        let second = core.read_seen(mapping(), 2, Some(8)).expect("second");
        assert!(tree.calls_for(ok).len() > walked);
        assert_ne!(second.table_id, first.table_id);
        drop(tree);
    }

    #[test]
    fn without_a_picture_key_every_new_frame_walks() {
        let (tree, app, _win, ok, _field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        core.read_seen(mapping(), 1, None).expect("first");
        let walked = tree.calls_for(ok).len();
        core.read_seen(mapping(), 2, None).expect("second");
        assert!(tree.calls_for(ok).len() > walked);
        drop(tree);
    }

    #[test]
    fn a_changed_window_title_walks_again_even_with_the_same_picture() {
        let (tree, app, win, ok, _field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        core.read_seen(mapping(), 1, Some(7)).expect("first");
        let walked = tree.calls_for(ok).len();
        tree.set_string(win, attr::TITLE, "Other");
        core.read_seen(mapping(), 2, Some(7)).expect("second");
        assert!(tree.calls_for(ok).len() > walked);
        drop(tree);
    }

    #[test]
    fn a_moved_window_or_new_child_walks_again_even_with_the_same_picture() {
        let (tree, app, win, ok, field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        let first = core.read_seen(mapping(), 1, Some(7)).expect("first");
        tree.set_frame(win, 10.0, 0.0, 2000.0, 1000.0);
        let second = core.read_seen(mapping(), 2, Some(7)).expect("second");
        assert_ne!(second.table_id, first.table_id);
        let extra = tree.add(
            NodeSpec::new("AXButton")
                .title("New")
                .frame(500.0, 500.0, 50.0, 50.0),
        );
        tree.set_children(win, &[ok, field, extra]);
        let third = core.read_seen(mapping(), 3, Some(7)).expect("third");
        assert_ne!(third.table_id, second.table_id);
        assert!(
            third
                .elements
                .iter()
                .any(|e| e.name.as_deref() == Some("New"))
        );
        drop(tree);
    }

    #[test]
    fn a_changed_focused_element_or_its_value_walks_again() {
        let (tree, app, _win, ok, field) = two_button_app();
        tree.set_focused(Some(field));
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        let first = core.read_seen(mapping(), 1, Some(7)).expect("first");
        let again = core.read_seen(mapping(), 2, Some(7)).expect("again");
        assert_eq!(again.table_id, first.table_id);
        tree.set_string(field, attr::VALUE, "typed");
        let second = core.read_seen(mapping(), 3, Some(7)).expect("second");
        assert_ne!(second.table_id, first.table_id);
        tree.set_focused(Some(ok));
        let third = core.read_seen(mapping(), 4, Some(7)).expect("third");
        assert_ne!(third.table_id, second.table_id);
        drop(tree);
    }

    #[test]
    fn a_different_mapping_walks_again() {
        let (tree, app, _win, ok, _field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        core.read_seen(mapping(), 1, Some(7)).expect("first");
        let walked = tree.calls_for(ok).len();
        let mut other = mapping();
        other.shot_w = 800;
        other.shot_h = 400;
        core.read_seen(other, 2, Some(7)).expect("second");
        assert!(tree.calls_for(ok).len() > walked);
        drop(tree);
    }

    #[test]
    fn the_table_is_reused_at_most_a_few_times_in_a_row() {
        let (tree, app, _win, ok, _field) = two_button_app();
        let core = SourceCore::new(Some(tree.node(app)), WalkLimits::default());
        core.read_seen(mapping(), 1, Some(7)).expect("first");
        let walked = tree.calls_for(ok).len();
        for seq in 2..=(1 + u64::from(MAX_CONSECUTIVE_REUSE)) {
            core.read_seen(mapping(), seq, Some(7)).expect("reused");
            assert_eq!(tree.calls_for(ok).len(), walked, "seq {seq}");
        }
        core.read_seen(mapping(), 10, Some(7)).expect("fresh");
        assert!(tree.calls_for(ok).len() > walked);
        drop(tree);
    }

    #[test]
    fn the_reuse_decision_needs_every_condition() {
        let m = mapping();
        let shape = Shape::default();
        let seen = Seen {
            picture: Some(1),
            mapping: m,
            shape: shape.clone(),
            reused: 0,
        };
        assert!(can_reuse(&seen, Some(1), &m, &shape));
        assert!(!can_reuse(&seen, None, &m, &shape));
        assert!(!can_reuse(&seen, Some(2), &m, &shape));
        let mut other = m;
        other.width_pt += 1.0;
        assert!(!can_reuse(&seen, Some(1), &other, &shape));
        let mut tired = seen.clone();
        tired.reused = MAX_CONSECUTIVE_REUSE;
        assert!(!can_reuse(&tired, Some(1), &m, &shape));
        let mut none = seen;
        none.picture = None;
        assert!(!can_reuse(&none, None, &m, &shape));
    }

    fn shot(seq: u64, jpeg: &'static [u8], width: u32) -> Frame {
        Frame {
            jpeg: bytes::Bytes::from_static(jpeg),
            width,
            height: 500,
            t: 0.0,
            seq,
            display: None,
            changed: true,
            diff: 0.0,
            changed_rect: None,
            label: String::new(),
        }
    }

    #[test]
    fn the_picture_key_depends_on_the_pixels_and_size_but_not_on_the_frame_number() {
        let a = picture_key(&shot(1, b"abc", 1000));
        assert_eq!(a, picture_key(&shot(9, b"abc", 1000)));
        assert_ne!(a, picture_key(&shot(1, b"abd", 1000)));
        assert_ne!(a, picture_key(&shot(1, b"abc", 900)));
    }
}
