//! A small Server-Sent Events decoder.
//!
//! Network chunks end anywhere: mid-line, mid-UTF-8 character, between the
//! `\r` and `\n` of a CRLF. The decoder keeps raw bytes until a line is
//! complete and only then decodes it, so none of those splits matter.
//!
//! A server that never sends a newline (or never ends an event) must not
//! grow memory without bound: a line, and the data of one event, are capped.

use vsa_types::ModelError;

/// Longest accepted line, and longest accepted event payload, in bytes. A
/// text delta or a JSON error object is far smaller.
pub(crate) const MAX_LINE_BYTES: usize = 256 * 1024;

/// One dispatched event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SseEvent {
    /// The `event:` field, when the server sent one.
    pub(crate) event: Option<String>,
    /// The `data:` lines joined with `\n`.
    pub(crate) data: String,
}

/// Incremental decoder: feed bytes with [`push`](Self::push), get events.
#[derive(Debug, Default)]
pub(crate) struct SseDecoder {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    /// Bytes held in `data`.
    data_len: usize,
    limit: usize,
    /// The previous chunk ended with `\r`; a leading `\n` belongs to it.
    skip_lf: bool,
}

impl SseDecoder {
    pub(crate) fn new() -> Self {
        Self::with_limit(MAX_LINE_BYTES)
    }

    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    fn too_long(&self) -> ModelError {
        ModelError::Protocol(format!("stream line longer than {} KiB", self.limit / 1024))
    }

    /// Add received bytes; returns the events that became complete, or a
    /// protocol error when a line or an event is longer than the limit.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, ModelError> {
        let mut chunk = chunk;
        if self.skip_lf && !chunk.is_empty() {
            self.skip_lf = false;
            if let Some((&b'\n', rest)) = chunk.split_first() {
                chunk = rest;
            }
        }
        self.buf.extend_from_slice(chunk);

        let mut events = Vec::new();
        let mut start = 0usize;
        while let Some(window) = self.buf.get(start..) {
            let Some(pos) = window.iter().position(|&b| b == b'\n' || b == b'\r') else {
                break;
            };
            let line_end = start + pos;
            if pos > self.limit {
                return Err(self.too_long());
            }
            let terminator = self.buf.get(line_end).copied();
            let line = String::from_utf8_lossy(self.buf.get(start..line_end).unwrap_or_default())
                .into_owned();
            start = line_end + 1;
            if terminator == Some(b'\r') {
                match self.buf.get(start) {
                    Some(b'\n') => start += 1,
                    Some(_) => {}
                    None => self.skip_lf = true,
                }
            }
            if let Some(ev) = self.line(&line) {
                events.push(ev);
            }
            if self.data_len > self.limit {
                return Err(self.too_long());
            }
        }
        self.buf.drain(..start.min(self.buf.len()));
        if self.buf.len() > self.limit {
            return Err(self.too_long());
        }
        Ok(events)
    }

    /// The stream ended: treat an unterminated last line and a missing final
    /// blank line leniently, as some servers close right after the last event.
    pub(crate) fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buf.is_empty() {
            let line = String::from_utf8_lossy(&self.buf).into_owned();
            self.buf.clear();
            if let Some(ev) = self.line(&line) {
                events.push(ev);
            }
        }
        if let Some(ev) = self.dispatch() {
            events.push(ev);
        }
        events
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = self.event.take();
        if self.data.is_empty() {
            return None;
        }
        let data = self.data.join("\n");
        self.data.clear();
        self.data_len = 0;
        Some(SseEvent { event, data })
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "data" => {
                self.data_len += value.len() + 1;
                self.data.push(value.to_owned());
            }
            "event" => self.event = Some(value.to_owned()),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_all(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut d = SseDecoder::new();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(d.push(c).unwrap());
        }
        out.extend(d.finish());
        out
    }

    fn data(events: &[SseEvent]) -> Vec<&str> {
        events.iter().map(|e| e.data.as_str()).collect()
    }

    #[test]
    fn simple_events_with_names() {
        let ev = decode_all(&[b"event: a\ndata: {\"x\":1}\n\nevent: b\ndata: two\n\n"]);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].event.as_deref(), Some("a"));
        assert_eq!(ev[0].data, "{\"x\":1}");
        assert_eq!(ev[1].event.as_deref(), Some("b"));
    }

    #[test]
    fn split_mid_line_and_mid_field_name() {
        let ev = decode_all(&[b"da", b"ta: hel", b"lo\n", b"\n"]);
        assert_eq!(data(&ev), ["hello"]);
    }

    #[test]
    fn split_mid_utf8_multibyte_character() {
        let bytes = "data: こんにちは\n\n".as_bytes();
        // Cut inside the three-byte encoding of the first kana.
        let (a, b) = bytes.split_at(8);
        let ev = decode_all(&[a, b]);
        assert_eq!(data(&ev), ["こんにちは"]);
        // And one byte at a time.
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(data(&decode_all(&singles)), ["こんにちは"]);
    }

    #[test]
    fn crlf_and_lone_cr_and_split_crlf() {
        assert_eq!(
            data(&decode_all(&[b"data: a\r\n\r\ndata: b\r\n\r\n"])),
            ["a", "b"]
        );
        assert_eq!(data(&decode_all(&[b"data: a\r\rdata: b\r\r"])), ["a", "b"]);
        // CR at the end of one chunk, LF at the start of the next.
        assert_eq!(
            data(&decode_all(&[b"data: a\r", b"\n\r", b"\ndata: b\n\n"])),
            ["a", "b"]
        );
    }

    #[test]
    fn comments_and_unknown_fields_are_ignored() {
        let ev = decode_all(&[b": keep-alive\nid: 7\nretry: 100\ndata: x\n\n: more\n\n"]);
        assert_eq!(data(&ev), ["x"]);
    }

    #[test]
    fn data_without_space_and_with_extra_space() {
        let ev = decode_all(&[b"data:nospace\n\ndata:  two spaces\n\ndata\n\n"]);
        assert_eq!(data(&ev), ["nospace", " two spaces", ""]);
    }

    #[test]
    fn multiple_data_lines_join_with_newline() {
        let ev = decode_all(&[b"data: a\ndata: b\n\n"]);
        assert_eq!(data(&ev), ["a\nb"]);
    }

    #[test]
    fn done_marker_is_plain_data() {
        let ev = decode_all(&[b"data: {\"a\":1}\n\ndata: [DONE]\n\n"]);
        assert_eq!(data(&ev), ["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn missing_final_blank_line_is_flushed_at_finish() {
        assert_eq!(data(&decode_all(&[b"data: last"])), ["last"]);
        assert_eq!(data(&decode_all(&[b"data: last\n"])), ["last"]);
    }

    #[test]
    fn event_without_data_is_not_dispatched() {
        assert!(decode_all(&[b"event: ping\n\n"]).is_empty());
    }

    #[test]
    fn invalid_utf8_does_not_panic() {
        let ev = decode_all(&[b"data: a\xffb\n\n"]);
        assert_eq!(ev.len(), 1);
    }
}

#[cfg(test)]
mod bound_tests {
    use super::*;

    #[test]
    fn s_l6_a_line_without_newline_is_rejected_at_the_limit() {
        let mut d = SseDecoder::with_limit(64);
        assert!(d.push(&[b'a'; 60]).unwrap().is_empty());
        assert!(matches!(d.push(&[b'a'; 10]), Err(ModelError::Protocol(_))));
    }

    #[test]
    fn s_l6_a_long_complete_line_and_a_huge_event_are_rejected() {
        let mut d = SseDecoder::with_limit(64);
        let mut line = b"data: ".to_vec();
        line.extend_from_slice(&[b'x'; 100]);
        line.push(b'\n');
        assert!(d.push(&line).is_err());
        // Many short data lines that never end the event add up.
        let mut d = SseDecoder::with_limit(64);
        let mut failed = false;
        for _ in 0..20 {
            if d.push(b"data: 0123456789\n").is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed);
    }

    #[test]
    fn s_l6_normal_traffic_under_the_limit_still_works() {
        let mut d = SseDecoder::with_limit(64);
        let out = d.push(b"data: ok\n\ndata: two\n\n").unwrap();
        assert_eq!(out.len(), 2);
    }
}
