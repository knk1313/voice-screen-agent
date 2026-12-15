//! Accessibility element tables.
//!
//! When the agent works inside one target app, the platform reads that app's
//! accessibility tree into a numbered table. The planner gets it next to the
//! screenshot and may act on an element by id (`press #12`) instead of
//! guessing pixels. Text in a table comes from the app and is untrusted.

use std::sync::Arc;

use async_trait::async_trait;

use crate::frame::Frame;
use crate::geometry::Rect;

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    /// 1-based id, unique within its table.
    pub id: u32,
    /// Platform role, e.g. "AXButton".
    pub role: String,
    /// Best human name (title, label, placeholder), if any.
    pub name: Option<String>,
    pub value: Option<String>,
    pub enabled: bool,
    /// In the pixels of the frame the table belongs to.
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ElementTable {
    /// Identifies this read in logs.
    pub table_id: u64,
    /// The frame this table was read for.
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    /// Actionable and enabled elements first.
    pub elements: Vec<Element>,
    /// True when the app has more elements than the table carries.
    pub truncated: bool,
}

impl ElementTable {
    pub fn get(&self, id: u32) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    pub fn fits(&self, frame: &Frame) -> bool {
        self.width == frame.width && self.height == frame.height
    }
}

/// Reads element tables. Secure (password) fields and everything under them
/// are never read or listed.
#[async_trait]
pub trait ElementSource: Send + Sync {
    /// The table for this frame, or `None` when there is no target app, the
    /// read failed, or it would not match the frame's size.
    async fn table_for(&self, frame: &Frame) -> Option<Arc<ElementTable>>;
    /// The newest table already read; never walks the tree. Use it to look
    /// at the table element commands resolve against without replacing it.
    fn latest(&self) -> Option<Arc<ElementTable>> {
        None
    }
}
