use vsa_types::{Command, CoordinateSpace, Parsed, Point};

use super::*;
use crate::{GrammarError, LineParser, ParserConfig, parse_all};

fn lines(out: &[Parsed]) -> Vec<String> {
    out.iter()
        .map(|p| match p {
            Parsed::Command(c) => c.line.clone(),
            Parsed::Rejected(r) => format!("!{}", r.reason),
        })
        .collect()
}

const REPLY: &str = "I will search now.\n```text\nclick 10 20\n```\n- type \"hi there\"\n2. press enter\nwait 99999\nthe end\ndone \"ok\"";

fn expected() -> Vec<String> {
    vec![
        "click 10 20 left".into(),
        "type \"hi there\"".into(),
        "press return".into(),
        "!wait must be 0-10000 ms".into(),
        "done \"ok\"".into(),
    ]
}

#[test]
fn parse_all_handles_a_whole_reply() {
    assert_eq!(lines(&parse_all(REPLY, &px())), expected());
}

#[test]
fn indexes_count_commands_and_rejections_only() {
    let out = parse_all(REPLY, &px());
    let idx: Vec<usize> = out
        .iter()
        .map(|p| match p {
            Parsed::Command(c) => c.index,
            Parsed::Rejected(r) => r.index,
        })
        .collect();
    assert_eq!(idx, [0, 1, 2, 3, 4]);
}

#[test]
fn every_two_way_split_gives_the_same_result() {
    for cut in 0..=REPLY.len() {
        if !REPLY.is_char_boundary(cut) {
            continue;
        }
        let (a, b) = REPLY.split_at(cut);
        let mut p = LineParser::new(px()).unwrap();
        let mut got = lines(&p.feed(a));
        got.extend(lines(&p.feed(b)));
        got.extend(lines(&p.flush()));
        assert_eq!(got, expected(), "cut at {cut}");
    }
}

#[test]
fn byte_at_a_time_and_char_at_a_time() {
    let text = "move 1 2\nsay \"caf\u{e9} \u{3042}\"\nclick 3 4";
    let want = lines(&parse_all(text, &px()));
    let mut p = LineParser::new(px()).unwrap();
    let mut got = Vec::new();
    for ch in text.chars() {
        got.extend(lines(&p.feed(&ch.to_string())));
    }
    got.extend(lines(&p.flush()));
    assert_eq!(got, want);
    assert_eq!(want.len(), 3);
}

#[test]
fn lines_are_emitted_when_their_newline_arrives() {
    let mut p = LineParser::new(px()).unwrap();
    assert!(p.feed("click 10 ").is_empty());
    assert_eq!(p.pending(), "click 10 ");
    assert!(p.feed("20").is_empty());
    assert_eq!(lines(&p.feed("\nmove 1")), ["click 10 20 left"]);
    assert_eq!(p.pending(), "move 1");
    assert_eq!(lines(&p.feed(" 2\n")), ["move 1 2"]);
    assert_eq!(p.pending(), "");
    assert!(p.flush().is_empty());
}

#[test]
fn flush_parses_the_tail_once() {
    let mut p = LineParser::new(px()).unwrap();
    assert!(p.feed("wait 100").is_empty());
    assert_eq!(lines(&p.flush()), ["wait 100"]);
    assert!(p.flush().is_empty());
    assert_eq!(p.pending(), "");
}

#[test]
fn flush_of_a_cut_off_string_is_a_rejection() {
    let mut p = LineParser::new(px()).unwrap();
    p.feed("type \"half a sent");
    assert_eq!(lines(&p.flush()), ["!unterminated quoted string"]);
}

#[test]
fn crlf_line_endings() {
    assert_eq!(
        lines(&parse_all("click 1 2\r\nwait 5\r\n", &px())),
        ["click 1 2 left", "wait 5"]
    );
}

#[test]
fn prose_is_kept_in_order() {
    let mut p = LineParser::new(px()).unwrap();
    p.feed("Let me look.\n\n   \nclick 1 2\n  Now typing the text  \nType the query\n");
    assert_eq!(
        p.prose(),
        ["Let me look.", "Now typing the text", "Type the query"]
    );
}

#[test]
fn code_fences() {
    let text = "```\nclick 1 2\n```\n```bash\nwait 5\n```\n```click 3 4```\n```wait\n";
    let mut p = LineParser::new(px()).unwrap();
    let mut got = lines(&p.feed(text));
    got.extend(lines(&p.flush()));
    // A fence tag that is a verb is a (malformed) command, not a tag.
    assert_eq!(
        got,
        [
            "click 1 2 left",
            "wait 5",
            "click 3 4 left",
            "!wait needs MS"
        ]
    );
    assert!(
        p.prose().is_empty(),
        "fence lines are not prose: {:?}",
        p.prose()
    );
}

#[test]
fn norm1000_stream_converts() {
    let mut p = LineParser::new(ParserConfig::norm1000(1000, 500)).unwrap();
    let out = p.feed("click 500 500\n");
    let [Parsed::Command(c)] = out.as_slice() else {
        panic!("{out:?}")
    };
    assert_eq!(
        c.command,
        Command::Click {
            at: Point::new(500, 250),
            button: Default::default(),
            count: 1
        }
    );
}

#[test]
fn norm1000_requires_a_size() {
    let no_size = ParserConfig {
        space: CoordinateSpace::Norm1000,
        ..ParserConfig::default()
    };
    assert_eq!(
        LineParser::new(no_size.clone()).unwrap_err(),
        GrammarError::Norm1000NeedsSize
    );
    let w_only = ParserConfig {
        width: Some(100),
        ..no_size.clone()
    };
    assert!(LineParser::new(w_only).is_err());
    let zero = ParserConfig {
        width: Some(0),
        height: Some(10),
        ..no_size
    };
    assert!(LineParser::new(zero).is_err());
    assert!(LineParser::new(ParserConfig::norm1000(1, 1)).is_ok());
    assert!(LineParser::new(ParserConfig::default()).is_ok());
}

#[test]
fn parse_all_with_a_bad_config_rejects_instead_of_guessing() {
    let bad = ParserConfig {
        space: CoordinateSpace::Norm1000,
        ..ParserConfig::default()
    };
    let out = parse_all("click 5 5\nwait 1\n", &bad);
    assert!(matches!(out.first(), Some(Parsed::Rejected(_))));
    assert!(matches!(out.get(1), Some(Parsed::Command(_))));
}

#[test]
fn element_table_flows_through_the_stream() {
    let mut p = LineParser::new(px().with_elements(table())).unwrap();
    let out = p.feed("press #1\nfocus #9\n");
    assert_eq!(lines(&out), ["press #1", "!no element #9 in the table"]);
}
