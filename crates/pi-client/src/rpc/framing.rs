//! Strict JSONL framing for Pi's stdout.
//!
//! Rules from `docs/pi-rpc/rpc.md`, enforced here so no call site can get them
//! wrong:
//!
//! - Split records on LF (`0x0A`) **only**. `U+2028` / `U+2029` are legal inside
//!   JSON strings and are never record boundaries. This is why we scan raw bytes
//!   for `b'\n'` instead of using any line-oriented reader.
//! - Strip one optional preceding CR (`0x0D`) to accept CRLF.
//! - Skip empty records.
//!
//! The decoder is a byte-oriented push parser: feed it arbitrary chunks from the
//! pipe, drain whole records. It never requires chunk boundaries to align with
//! record boundaries, and it handles multi-byte UTF-8 sequences split across
//! chunks, because it never decodes UTF-8 until a full record is isolated.

/// Maximum bytes buffered for a single unterminated record before the stream is
/// considered corrupt. Protects against a runaway producer eating all memory.
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

/// A byte-level JSONL record splitter.
#[derive(Debug, Default)]
pub struct JsonlDecoder {
    buf: Vec<u8>,
}

/// Why a record could not be produced.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FramingError {
    #[error("record exceeded {MAX_RECORD_BYTES} bytes without a newline terminator")]
    RecordTooLarge,
    #[error("record is not valid UTF-8")]
    InvalidUtf8,
}

impl JsonlDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append raw bytes read from the pipe.
    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// Pop the next complete record, if one is buffered.
    ///
    /// Returns `Ok(None)` when more input is needed. Empty records (bare `\n` or
    /// `\r\n`) are skipped rather than returned.
    pub fn next_record(&mut self) -> Result<Option<String>, FramingError> {
        loop {
            // Scan raw bytes: only 0x0A terminates a record. A line reader that
            // also honours U+2028/U+2029 would corrupt records containing them
            // inside JSON strings.
            let Some(idx) = self.buf.iter().position(|&b| b == b'\n') else {
                if self.buf.len() > MAX_RECORD_BYTES {
                    self.buf.clear();
                    return Err(FramingError::RecordTooLarge);
                }
                return Ok(None);
            };

            let mut record: Vec<u8> = self.buf.drain(..=idx).collect();
            record.pop(); // trailing LF
            if record.last() == Some(&b'\r') {
                record.pop(); // optional CR of a CRLF terminator
            }

            if record.is_empty() {
                continue;
            }

            return String::from_utf8(record)
                .map(Some)
                .map_err(|_| FramingError::InvalidUtf8);
        }
    }

    /// Bytes currently buffered for an incomplete record.
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    /// Any trailing bytes left when the stream ended without a final newline.
    /// Pi always terminates records, so a non-empty remainder is a truncated
    /// record (typically a child killed mid-write) and must not be parsed.
    pub fn take_remainder(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

/// Encode one outbound record: compact JSON plus a single LF.
pub fn encode_record<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(dec: &mut JsonlDecoder) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(r) = dec.next_record().unwrap() {
            out.push(r);
        }
        out
    }

    #[test]
    fn splits_on_lf() {
        let mut d = JsonlDecoder::new();
        d.push(b"{\"a\":1}\n{\"b\":2}\n");
        assert_eq!(collect(&mut d), vec![r#"{"a":1}"#, r#"{"b":2}"#]);
    }

    #[test]
    fn handles_chunk_boundaries_mid_record() {
        let mut d = JsonlDecoder::new();
        d.push(b"{\"a\":");
        assert_eq!(collect(&mut d), Vec::<String>::new());
        d.push(b"1}\n");
        assert_eq!(collect(&mut d), vec![r#"{"a":1}"#]);
    }

    #[test]
    fn handles_utf8_split_across_chunks() {
        // "č" is 0xC4 0x8D — split it between two pushes.
        let mut d = JsonlDecoder::new();
        d.push(&[b'{', b'"', b'x', b'"', b':', b'"', 0xC4]);
        assert!(d.next_record().unwrap().is_none());
        d.push(&[0x8D, b'"', b'}', b'\n']);
        assert_eq!(collect(&mut d), vec!["{\"x\":\"č\"}"]);
    }

    #[test]
    fn does_not_split_on_u2028_or_u2029() {
        // U+2028 / U+2029 are legal inside JSON strings. Node's readline would
        // break records here; we must not.
        let record = "{\"text\":\"line\u{2028}sep\u{2029}para\"}";
        let mut d = JsonlDecoder::new();
        d.push(format!("{record}\n").as_bytes());
        let got = collect(&mut d);
        assert_eq!(got, vec![record.to_string()]);
        let parsed: serde_json::Value = serde_json::from_str(&got[0]).unwrap();
        assert_eq!(parsed["text"], "line\u{2028}sep\u{2029}para");
    }

    #[test]
    fn strips_crlf_terminator() {
        let mut d = JsonlDecoder::new();
        d.push(b"{\"a\":1}\r\n{\"b\":2}\r\n");
        assert_eq!(collect(&mut d), vec![r#"{"a":1}"#, r#"{"b":2}"#]);
    }

    #[test]
    fn preserves_lone_cr_inside_record() {
        // A CR that is not immediately before the LF is content, not framing.
        let mut d = JsonlDecoder::new();
        d.push(b"{\"a\":\"x\ry\"}\n");
        assert_eq!(collect(&mut d), vec!["{\"a\":\"x\ry\"}"]);
    }

    #[test]
    fn skips_empty_records() {
        let mut d = JsonlDecoder::new();
        d.push(b"\n\r\n{\"a\":1}\n\n");
        assert_eq!(collect(&mut d), vec![r#"{"a":1}"#]);
    }

    #[test]
    fn rejects_invalid_utf8_record() {
        let mut d = JsonlDecoder::new();
        d.push(&[0xFF, 0xFE, b'\n']);
        assert_eq!(d.next_record(), Err(FramingError::InvalidUtf8));
    }

    #[test]
    fn remainder_is_exposed_not_parsed() {
        let mut d = JsonlDecoder::new();
        d.push(b"{\"a\":1}\n{\"trunc");
        assert_eq!(collect(&mut d), vec![r#"{"a":1}"#]);
        assert_eq!(d.buffered_len(), 7);
        assert_eq!(d.take_remainder(), b"{\"trunc".to_vec());
        assert_eq!(d.buffered_len(), 0);
    }

    #[test]
    fn encode_appends_single_lf() {
        let bytes = encode_record(&serde_json::json!({"type":"abort"})).unwrap();
        assert_eq!(bytes, b"{\"type\":\"abort\"}\n".to_vec());
    }

    #[test]
    fn round_trips_record_containing_escaped_newlines() {
        let value = serde_json::json!({"text": "a\nb"});
        let bytes = encode_record(&value).unwrap();
        // The embedded newline must be JSON-escaped, so exactly one LF frames it.
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        let mut d = JsonlDecoder::new();
        d.push(&bytes);
        let rec = d.next_record().unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&rec).unwrap(),
            value
        );
    }
}
