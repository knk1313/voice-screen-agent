//! 1つの accessibility ノードを、プラットフォームに依存せず見るためのビュー。
//!
//! 何を読み、列挙し、操作するかを決めるものはすべて [`AxNode`] に対して書かれており、
//! Linux ではメモリ上の偽のツリーに対して動く。macOS のモジュールは、本物の
//! `AXUIElement` をこの trait に合わせるだけである。

/// macOS の Accessibility API の属性名とアクション名。
pub(crate) mod attr {
    pub const ROLE: &str = "AXRole";
    pub const SUBROLE: &str = "AXSubrole";
    pub const ROLE_DESCRIPTION: &str = "AXRoleDescription";
    pub const TITLE: &str = "AXTitle";
    pub const DESCRIPTION: &str = "AXDescription";
    pub const TITLE_UI_ELEMENT: &str = "AXTitleUIElement";
    pub const PLACEHOLDER: &str = "AXPlaceholderValue";
    pub const IDENTIFIER: &str = "AXIdentifier";
    pub const VALUE: &str = "AXValue";
    pub const NUMBER_OF_CHARACTERS: &str = "AXNumberOfCharacters";
    pub const ENABLED: &str = "AXEnabled";
    pub const FOCUSED: &str = "AXFocused";
    pub const CHILDREN: &str = "AXChildren";
    pub const PARENT: &str = "AXParent";
    pub const WINDOWS: &str = "AXWindows";
    pub const MAIN_WINDOW: &str = "AXMainWindow";
    pub const FOCUSED_WINDOW: &str = "AXFocusedWindow";
    pub const FOCUSED_ELEMENT: &str = "AXFocusedUIElement";
    pub const SELECTED_TEXT: &str = "AXSelectedText";
    pub const POSITION: &str = "AXPosition";
    pub const SIZE: &str = "AXSize";
    /// 要素が属するウィンドウ。
    pub const WINDOW: &str = "AXWindow";
    /// Electron(と最近の Chromium)のオプトイン。アプリケーション要素に true を設定すると、
    /// VoiceOver が動いていなくても、アプリが完全な accessibility ツリーを構築する。
    pub const MANUAL_ACCESSIBILITY: &str = "AXManualAccessibility";

    pub const PRESS: &str = "AXPress";
    pub const CONFIRM: &str = "AXConfirm";
    pub const CANCEL: &str = "AXCancel";
}

/// グローバルな画面ポイントでの矩形(原点はメインディスプレイの左上、Y は下向き)。
/// `AXPosition` と `AXSize` が報告する形式。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GlobalRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl GlobalRect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_finite(&self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.w.is_finite() && self.h.is_finite()
    }

    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn area(&self) -> f64 {
        self.w.max(0.0) * self.h.max(0.0)
    }

    /// 有限で、幅と高さが正である。
    pub fn is_proper(&self) -> bool {
        self.is_finite() && self.w > 0.0 && self.h > 0.0
    }

    /// 2つの矩形が、辺だけでなく面で重なっている。
    pub fn intersects(&self, o: &GlobalRect) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.y + o.h && o.y < self.y + self.h
    }
}

/// バッチ読み取りで得た1つの属性値。CF の型に従ってデコードしてある。
#[derive(Clone, Debug)]
pub(crate) enum AttrValue<N> {
    /// 値なし。属性が未対応か、空か、そのスロットにエラーのプレースホルダが入っていた。
    Missing,
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    /// `CGPoint` を持つ `AXValue`。
    Point(f64, f64),
    /// `CGSize` を持つ `AXValue`。
    Size(f64, f64),
    Node(N),
    Nodes(Vec<N>),
    /// それ以外の型(range、URL など)。存在はするが、ここでは使わない。
    Other,
}

impl<N> AttrValue<N> {
    /// 文字列、または文字列にした数値(チェックボックスの値は 0/1)。
    pub fn text(&self) -> Option<String> {
        match self {
            Self::Str(s) => Some(s.clone()),
            Self::Int(i) => Some(i.to_string()),
            Self::Float(f) => Some(f.to_string()),
            _ => None,
        }
    }

    pub fn flag(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Int(i) => Some(*i != 0),
            _ => None,
        }
    }

    pub fn into_nodes(self) -> Vec<N> {
        match self {
            Self::Nodes(v) => v,
            _ => Vec::new(),
        }
    }

    pub fn into_node(self) -> Option<N> {
        match self {
            Self::Node(n) => Some(n),
            _ => None,
        }
    }
}

/// `AXPosition` と `AXSize` の値から、グローバルポイントでの有限な rect を作る。
pub(crate) fn frame_from<N>(pos: &AttrValue<N>, size: &AttrValue<N>) -> Option<GlobalRect> {
    match (pos, size) {
        (AttrValue::Point(x, y), AttrValue::Size(w, h)) => {
            let r = GlobalRect::new(*x, *y, *w, *h);
            r.is_finite().then_some(r)
        }
        _ => None,
    }
}

/// バッチ読み取りが何も返さなかった理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// アプリが時間内に応答しなかった(`kAXErrorCannotComplete`)。これが数回続くのは
    /// アプリがハングしているということなので、呼び出し側はそのアプリの読み取りを止める。
    NotAnswering,
    /// それ以外の失敗(要素が消えた、属性リストが不正など)。
    Failed,
}

/// テキスト入力の role。クリックするとフォーカスされ、入力はそこに入り、ツリーの
/// 走査はその中へは降りない。
pub(crate) const TEXT_ROLES: &[&str] =
    &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];

/// 左クリックで押す role(`AXPress` 経由)。
pub(crate) const PRESS_ROLES: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXDisclosureTriangle",
    "AXMenuBarItem",
    "AXTab",
];

/// モデルが直接操作する role。テーブルでは先頭に並べる。
pub(crate) const ACTIONABLE: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXDisclosureTriangle",
    "AXTab",
    "AXTextField",
    "AXTextArea",
    "AXSearchField",
    "AXComboBox",
    "AXCell",
    "AXRow",
    "AXSlider",
    "AXIncrementor",
    "AXColorWell",
];

/// 文脈のためだけに載せる role(操作できるものの後に並べる)。しかも、何かテキストを
/// 持っているときだけ。
pub(crate) const CONTEXT_ROLES: &[&str] = &["AXStaticText", "AXImage"];

/// 粗いヒットテストが返しうるコンテナ。これに当たった場合は、その点の下にある最小の
/// 要素まで降りて絞り込む。
pub(crate) const CONTAINER_ROLES: &[&str] = &[
    "AXApplication",
    "AXWindow",
    "AXGroup",
    "AXScrollArea",
    "AXSplitGroup",
    "AXLayoutArea",
];

const SECURE: &str = "AXSecureTextField";

/// パスワードフィールド。AppKit は role `AXTextField`、subrole `AXSecureTextField` として
/// 報告する。toolkit によっては role 自体がそうなる。
pub(crate) fn is_secure(role: &str, subrole: &str) -> bool {
    role == SECURE || subrole == SECURE
}

pub(crate) fn is_text_role(role: &str) -> bool {
    TEXT_ROLES.contains(&role)
}

pub(crate) fn is_press_role(role: &str) -> bool {
    PRESS_ROLES.contains(&role)
}

pub(crate) fn is_actionable(role: &str) -> bool {
    ACTIONABLE.contains(&role)
}

/// 1つの accessibility ノード。どの呼び出しも失敗してもエラーにせず(`None`、空、
/// `false`)、呼び出し側がイベントにフォールバックできるようにする。
///
/// 実装は clone が軽く(retain したハンドル)、どのスレッドからでも使える必要がある。
/// 読み取りはブロッキングのワーカースレッドで走るため。
pub(crate) trait AxNode: Clone + Send + Sync + 'static {
    /// 複数の属性を1回のプロセス間呼び出しで読む
    /// (`AXUIElementCopyMultipleAttributeValues`)。成功時の結果は、名前ごとにちょうど
    /// 1エントリを順番どおりに持つ。存在しない属性は [`AttrValue::Missing`] になる。
    /// ノードの role と subrole を読んでパスワードフィールドでないと確かめる前に、
    /// 値を持つ属性を要求してはならない。
    fn read_attrs(&self, names: &[&str]) -> Result<Vec<AttrValue<Self>>, ReadError>;
    /// 文字列の属性。数値は文字列にして返す。
    fn string_attr(&self, name: &str) -> Option<String>;
    /// 要素1つを持つ属性。
    fn node_attr(&self, name: &str) -> Option<Self>;
    /// 要素のリストを持つ属性。
    fn nodes_attr(&self, name: &str) -> Vec<Self>;
    fn actions(&self) -> Vec<String>;
    /// 同じ要素を指しているか。
    fn same_as(&self, other: &Self) -> bool;
    /// ヒットテスト。アプリケーション要素に対して行う(アプリ自身が答えるので、
    /// 他のウィンドウがその点を覆っていても動く)。
    fn element_at(&self, x: f64, y: f64) -> Option<Self>;
    fn perform(&self, action: &str) -> bool;
    fn is_settable(&self, name: &str) -> bool;
    fn set_bool(&self, name: &str, value: bool) -> bool;
    fn set_string(&self, name: &str, value: &str) -> bool;

    fn role(&self) -> String {
        self.string_attr(attr::ROLE).unwrap_or_default()
    }

    /// role と subrole を1回の呼び出しで読む(ない場合は空文字列)。どのノードに対して
    /// 呼んでも安全で、それ以外は何も要求しない。
    fn role_and_subrole(&self) -> Result<(String, String), ReadError> {
        let v = self.read_attrs(&[attr::ROLE, attr::SUBROLE])?;
        let get = |i: usize| v.get(i).and_then(AttrValue::text).unwrap_or_default();
        Ok((get(0), get(1)))
    }

    /// role と subrole だけを読むので、どのノードに対して呼んでも安全。fail closed に
    /// する。role を読めなかったノードは secure とみなすので、一時的な失敗で
    /// パスワードフィールドの値を読んでしまうことはない。
    fn secure(&self) -> bool {
        match self.role_and_subrole() {
            Ok((role, subrole)) => is_secure(&role, &subrole),
            Err(_) => true,
        }
    }
}
