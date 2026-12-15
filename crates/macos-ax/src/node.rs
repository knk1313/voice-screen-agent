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
    pub const ENABLED: &str = "AXEnabled";
    pub const FOCUSED: &str = "AXFocused";
    pub const CHILDREN: &str = "AXChildren";
    pub const PARENT: &str = "AXParent";
    pub const WINDOWS: &str = "AXWindows";
    pub const MAIN_WINDOW: &str = "AXMainWindow";
    pub const FOCUSED_WINDOW: &str = "AXFocusedWindow";
    pub const FOCUSED_ELEMENT: &str = "AXFocusedUIElement";
    pub const SELECTED_TEXT: &str = "AXSelectedText";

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
    /// A string attribute; numbers are rendered as text.
    fn string_attr(&self, name: &str) -> Option<String>;
    fn bool_attr(&self, name: &str) -> Option<bool>;
    /// An attribute holding one element.
    fn node_attr(&self, name: &str) -> Option<Self>;
    /// An attribute holding a list of elements.
    fn nodes_attr(&self, name: &str) -> Vec<Self>;
    /// `AXPosition` + `AXSize` in global points.
    fn frame(&self) -> Option<GlobalRect>;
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

    /// Reads only role and subrole: safe to call on any node.
    fn secure(&self) -> bool {
        let role = self.role();
        let subrole = self.string_attr(attr::SUBROLE).unwrap_or_default();
        is_secure(&role, &subrole)
    }
}
