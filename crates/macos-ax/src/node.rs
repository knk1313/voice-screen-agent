//! The platform-free view of one accessibility node.
//!
//! Everything that decides what to read, list or do is written against
//! [`AxNode`], so it runs on Linux against an in-memory fake tree. The macOS
//! module only adapts real `AXUIElement`s to this trait.

/// Attribute and action names of the macOS Accessibility API.
pub(crate) mod attr {
    pub const ROLE: &str = "AXRole";
    pub const SUBROLE: &str = "AXSubrole";
    pub const TITLE: &str = "AXTitle";
    pub const DESCRIPTION: &str = "AXDescription";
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
    /// The window an element belongs to.
    pub const WINDOW: &str = "AXWindow";
    /// Electron's (and recent Chromium's) opt-in: when set to true on the
    /// application element, the app builds its full accessibility tree
    /// without VoiceOver running.
    pub const MANUAL_ACCESSIBILITY: &str = "AXManualAccessibility";

    pub const PRESS: &str = "AXPress";
    pub const CONFIRM: &str = "AXConfirm";
    pub const CANCEL: &str = "AXCancel";
}

/// A rectangle in global screen points (origin top-left of the main display,
/// Y down), as `AXPosition` + `AXSize` report it.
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

    /// Finite with a positive width and height.
    pub fn is_proper(&self) -> bool {
        self.is_finite() && self.w > 0.0 && self.h > 0.0
    }

    /// The two rectangles overlap by more than an edge.
    pub fn intersects(&self, o: &GlobalRect) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.y + o.h && o.y < self.y + self.h
    }
}

/// One attribute value from a batched read, decoded by its CF type.
#[derive(Clone, Debug)]
pub(crate) enum AttrValue<N> {
    /// No value: the attribute is unsupported, empty, or its slot held an
    /// error placeholder.
    Missing,
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    /// An `AXValue` holding a `CGPoint`.
    Point(f64, f64),
    /// An `AXValue` holding a `CGSize`.
    Size(f64, f64),
    Node(N),
    Nodes(Vec<N>),
    /// Some other type (a range, a URL, ...): present but not used here.
    Other,
}

impl<N> AttrValue<N> {
    /// A string, or a number rendered as text (a checkbox's value is 0/1).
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

/// `AXPosition` + `AXSize` values -> a finite rect in global points.
pub(crate) fn frame_from<N>(pos: &AttrValue<N>, size: &AttrValue<N>) -> Option<GlobalRect> {
    match (pos, size) {
        (AttrValue::Point(x, y), AttrValue::Size(w, h)) => {
            let r = GlobalRect::new(*x, *y, *w, *h);
            r.is_finite().then_some(r)
        }
        _ => None,
    }
}

/// Why a batched read returned nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// The app did not answer in time (`kAXErrorCannotComplete`). A few of
    /// these mean the app is hung: the caller stops reading it.
    NotAnswering,
    /// Any other failure (the element is gone, the attribute list is bad).
    Failed,
}

/// Text input roles: clicking one focuses it, typing goes into it, and the
/// walk does not descend into it.
pub(crate) const TEXT_ROLES: &[&str] =
    &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];

/// Roles a left click presses (through `AXPress`).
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

/// Roles the model acts on directly; listed first in a table.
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

/// Roles listed only for context (after the actionable ones), and only when
/// they carry some text.
pub(crate) const CONTEXT_ROLES: &[&str] = &["AXStaticText", "AXImage"];

/// Containers a coarse hit test may answer with; a hit on one is refined by
/// walking down to the smallest element under the point.
pub(crate) const CONTAINER_ROLES: &[&str] = &[
    "AXApplication",
    "AXWindow",
    "AXGroup",
    "AXScrollArea",
    "AXSplitGroup",
    "AXLayoutArea",
];

const SECURE: &str = "AXSecureTextField";

/// A password field. AppKit reports role `AXTextField` with subrole
/// `AXSecureTextField`; some toolkits use the role itself.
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

/// One accessibility node. Every call fails soft (`None`, empty, `false`)
/// so callers can fall back to events.
///
/// Implementations must be cheap to clone (a retained handle) and usable
/// from any thread: reads run on a blocking worker thread.
pub(crate) trait AxNode: Clone + Send + Sync + 'static {
    /// Read several attributes in one cross-process call
    /// (`AXUIElementCopyMultipleAttributeValues`). On success the result
    /// has exactly one entry per name, in order; a missing attribute is
    /// [`AttrValue::Missing`]. Never ask for a value-bearing attribute of a
    /// node before its role and subrole showed it is not a password field.
    fn read_attrs(&self, names: &[&str]) -> Result<Vec<AttrValue<Self>>, ReadError>;
    /// A string attribute; numbers are rendered as text.
    fn string_attr(&self, name: &str) -> Option<String>;
    /// An attribute holding one element.
    fn node_attr(&self, name: &str) -> Option<Self>;
    /// An attribute holding a list of elements.
    fn nodes_attr(&self, name: &str) -> Vec<Self>;
    fn actions(&self) -> Vec<String>;
    /// Same underlying element.
    fn same_as(&self, other: &Self) -> bool;
    /// Hit test, asked of an application element (the app itself answers,
    /// so this works when other windows cover the point).
    fn element_at(&self, x: f64, y: f64) -> Option<Self>;
    fn perform(&self, action: &str) -> bool;
    fn is_settable(&self, name: &str) -> bool;
    fn set_bool(&self, name: &str, value: bool) -> bool;
    fn set_string(&self, name: &str, value: &str) -> bool;

    fn role(&self) -> String {
        self.string_attr(attr::ROLE).unwrap_or_default()
    }

    /// Role and subrole in one call (empty strings when missing). Safe to
    /// call on any node: nothing else is asked.
    fn role_and_subrole(&self) -> Result<(String, String), ReadError> {
        let v = self.read_attrs(&[attr::ROLE, attr::SUBROLE])?;
        let get = |i: usize| v.get(i).and_then(AttrValue::text).unwrap_or_default();
        Ok((get(0), get(1)))
    }

    /// Reads only role and subrole: safe to call on any node. Fails
    /// closed: a node whose role cannot be read counts as secure, so a
    /// transient failure never leads to reading a password field's value.
    fn secure(&self) -> bool {
        match self.role_and_subrole() {
            Ok((role, subrole)) => is_secure(&role, &subrole),
            Err(_) => true,
        }
    }
}
