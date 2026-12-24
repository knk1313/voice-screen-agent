//! アプリの accessibility ツリーを番号つきの要素テーブルに読み込み、列挙した要素を
//! 操作する前に再確認する。
//!
//! プライバシー: パスワードフィールド(`AXSecureTextField`)とその配下は、role と
//! subrole 以外は決して読まず、列挙もしない。中心がフレーム上にない要素は捨てる。
//! そのため、スクリーンショットに写らないものがテーブル経由でモデルに届くことはない。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vsa_types::limits::DEFAULT_TABLE_ELEMENTS;
use vsa_types::{Element, ElementTable, GlobalPoint, Mapping, Rect};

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
            front: c.window == 0,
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

/// 1つのアプリのテーブルを読み、最新のものを、生きたハンドルとともに覚えておく。
pub(crate) struct SourceCore<N> {
    app: Option<N>,
    limits: WalkLimits,
    next_id: AtomicU64,
    latest: Mutex<Option<Arc<StoredTable<N>>>>,
    walked: AtomicBool,
}

impl<N: AxNode> SourceCore<N> {
    pub fn new(app: Option<N>, limits: WalkLimits) -> Self {
        Self {
            app,
            limits,
            next_id: AtomicU64::new(1),
            latest: Mutex::new(None),
            walked: AtomicBool::new(false),
        }
    }

    pub fn app(&self) -> Option<&N> {
        self.app.as_ref()
    }

    /// ブロッキング。ツリーを走査し、結果を最新のテーブルとして保存する。`#N` は
    /// このテーブルに対して解決される。アプリやウィンドウがなく、読めないときは `None`。
    /// 新しいフレームでは毎回走査する。前のテーブルを使い回さない。絵が同じでも、小さな
    /// 変化(切り替えの状態、バッジ)が表に出なくなるためである。
    ///
    /// 最新のテーブルを読んだフレームと同じフレーム(同じ `frame_seq` と mapping)への
    /// 2回目の読み取りは、再走査も置き換えもせずにそのテーブルを返す。そのため、
    /// プランナーにすでに見せた id は、同じ要素を指し続ける。
    pub fn read(&self, mapping: Mapping, frame_seq: u64) -> Option<Arc<ElementTable>> {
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
        let deadline = Instant::now() + self.limits.walk_time(!self.walked.load(Ordering::Relaxed));
        let result = walk_focused(roots, focused.as_ref(), &mapping, &self.limits, deadline);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let stored = build_table(result, id, frame_seq, mapping, self.limits.max_elements);
        let table = Arc::clone(&stored.table);
        let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(Arc::new(stored));
        drop(slot);
        self.walked.store(true, Ordering::Relaxed);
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
mod tests;
