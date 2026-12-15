//! Local telemetry: structured events, never sent anywhere.

use serde_json::Value;

pub trait EventLog: Send + Sync {
    /// Record one event. `fields` is a JSON object.
    fn event(&self, kind: &str, fields: Value);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NullLog;

impl EventLog for NullLog {
    fn event(&self, _kind: &str, _fields: Value) {}
}
