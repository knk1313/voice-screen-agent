//! パーサー、ストリーミング、往復についての、振る舞いのテスト。

mod parser;
mod roundtrip;
mod streaming;
mod strictness;

use std::sync::Arc;

use vsa_types::{Command, Element, ElementTable, Parsed, Rect};

use crate::{ParserConfig, parse_line};

pub(crate) fn px() -> ParserConfig {
    ParserConfig::pixels(1280, 800)
}

pub(crate) fn unbounded() -> ParserConfig {
    ParserConfig::default()
}

pub(crate) fn parsed(line: &str, cfg: &ParserConfig) -> Option<Parsed> {
    parse_line(line, 0, cfg)
}

/// 行をパースしたコマンド。そうならなければ（テストでは）panic する。
pub(crate) fn cmd(line: &str) -> Command {
    cmd_with(line, &px())
}

pub(crate) fn cmd_with(line: &str, cfg: &ParserConfig) -> Command {
    match parsed(line, cfg) {
        Some(Parsed::Command(c)) => c.command,
        other => panic!("{line:?} did not parse to a command: {other:?}"),
    }
}

/// 行の却下理由。却下でなければ（テストでは）panic する。
pub(crate) fn reason(line: &str) -> String {
    reason_with(line, &px())
}

pub(crate) fn reason_with(line: &str, cfg: &ParserConfig) -> String {
    match parsed(line, cfg) {
        Some(Parsed::Rejected(r)) => r.reason,
        other => panic!("{line:?} was not rejected: {other:?}"),
    }
}

pub(crate) fn is_prose(line: &str) -> bool {
    parsed(line, &px()).is_none()
}

pub(crate) fn table() -> Arc<ElementTable> {
    let el = |id, name: &str, enabled| Element {
        id,
        role: "AXButton".into(),
        name: Some(name.into()),
        value: None,
        enabled,
        rect: Rect::new(10, 10, 50, 20),
        front: true,
    };
    Arc::new(ElementTable {
        table_id: 7,
        frame_seq: 1,
        width: 1280,
        height: 800,
        elements: vec![
            el(1, "Send", true),
            el(2, "Save", false),
            el(12, "Search", true),
        ],
        truncated: false,
        focused: None,
    })
}
