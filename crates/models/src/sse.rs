//! 小さな Server-Sent Events のデコーダー。
//!
//! ネットワークのチャンクは、どこで終わるか分からない。行の途中、UTF-8 の文字の
//! 途中、CRLF の `\r` と `\n` の間などである。デコーダーは、1行が完成するまで生の
//! バイトを保持し、そのあとでデコードする。そのため、どの位置で分割されても影響しない。
//!
//! 改行を送らない(またはイベントを終わらせない)サーバーに、メモリを際限なく
//! 増やされてはならない。そのため、1行と、1つのイベントのデータには上限を設ける。

use vsa_types::ModelError;

/// 受け付ける1行の最大長と、1つのイベントのペイロードの最大長(バイト)。テキストの
/// 差分や JSON のエラーオブジェクトは、これよりずっと小さい。
pub(crate) const MAX_LINE_BYTES: usize = 256 * 1024;

/// ディスパッチした1つのイベント。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SseEvent {
    /// サーバーが送った場合の `event:` フィールド。
    pub(crate) event: Option<String>,
    /// `data:` の各行を `\n` で連結したもの。
    pub(crate) data: String,
}

/// 逐次的なデコーダー: [`push`](Self::push) でバイトを渡すと、イベントが得られる。
#[derive(Debug, Default)]
pub(crate) struct SseDecoder {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    /// `data` に溜まっているバイト数。
    data_len: usize,
    limit: usize,
    /// 前のチャンクが `\r` で終わった。先頭の `\n` は、それに属する。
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

    /// 受信したバイトを追加し、完成したイベントを返す。1行またはイベントが上限より
    /// 長いときは、protocol エラーを返す。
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

    /// ストリームが終わった。終端のない最後の行や、最後の空行がない場合も、寛容に
    /// 扱う。最後のイベントの直後に接続を閉じるサーバーがあるためである。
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
        // 最初のかなの3バイトのエンコーディングの途中で切る。
        let (a, b) = bytes.split_at(8);
        let ev = decode_all(&[a, b]);
        assert_eq!(data(&ev), ["こんにちは"]);
        // さらに、1バイトずつでも試す。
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
        // 1つのチャンクの末尾が CR で、次のチャンクの先頭が LF。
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
    fn a_line_without_newline_is_rejected_at_the_limit() {
        let mut d = SseDecoder::with_limit(64);
        assert!(d.push(&[b'a'; 60]).unwrap().is_empty());
        assert!(matches!(d.push(&[b'a'; 10]), Err(ModelError::Protocol(_))));
    }

    #[test]
    fn a_long_complete_line_and_a_huge_event_are_rejected() {
        let mut d = SseDecoder::with_limit(64);
        let mut line = b"data: ".to_vec();
        line.extend_from_slice(&[b'x'; 100]);
        line.push(b'\n');
        assert!(d.push(&line).is_err());
        // イベントを終わらせない短い data 行が多数あると、合計で上限に達する。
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
    fn normal_traffic_under_the_limit_still_works() {
        let mut d = SseDecoder::with_limit(64);
        let out = d.push(b"data: ok\n\ndata: two\n\n").unwrap();
        assert_eq!(out.len(), 2);
    }
}
