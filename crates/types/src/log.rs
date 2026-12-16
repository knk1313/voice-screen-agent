//! ローカルのテレメトリ。構造化したイベントで、どこにも送らない。

use serde_json::Value;

pub trait EventLog: Send + Sync {
    /// イベントを 1 件記録する。`fields` は JSON オブジェクト。
    fn event(&self, kind: &str, fields: Value);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NullLog;

impl EventLog for NullLog {
    fn event(&self, _kind: &str, _fields: Value) {}
}
