//! Limits shared by several crates, so producers and consumers cannot drift.

/// Longest label (`point X Y "label"`, overlay labels, element names in
/// labels), in characters.
pub const MAX_LABEL_CHARS: usize = 40;

/// Most elements an element table carries, and most element lines a planner
/// context shows.
pub const MAX_TABLE_ELEMENTS: usize = 150;

/// Screenshot pixels per scroll line unit. Scroll amounts in commands are
/// pixels; the OS scrolls in lines.
pub const SCROLL_PX_PER_LINE: i32 = 40;

/// Longest text one `type` command may carry, in characters.
pub const MAX_TYPE_CHARS: usize = 2000;
