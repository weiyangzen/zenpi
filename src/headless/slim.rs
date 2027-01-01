//! Zero-DOM `--slim-events` / `event_format: "slim"` wire encoder (`ZPP-031`, Issue `#29` P2-11).
//!
//! Emits minimal streaming delta JSONL lines without building intermediate
//! `serde_json::Value` DOM trees or duplicating `view` / `project` / `block`
//! envelopes on every token (`~75%` wire reduction), and identifies droppable
//! delta events that should bypass reconnect WAL persistence while preserving
//! every terminal, approval, usage, and lifecycle event.
#![forbid(unsafe_code)]

use std::io::{self, Write};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventFormat {
    #[default]
    Full,
    Slim,
}

impl EventFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "default" => Some(Self::Full),
            "slim" | "compact" => Some(Self::Slim),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Slim => "slim",
        }
    }
}

/// True for high-frequency streaming deltas that can safely skip WAL writes
/// in slim mode (superseded by terminal `text_done`/`reasoning_done`/`tool_call_done`).
pub const fn is_slim_wal_skippable_event(event_type: &str) -> bool {
    matches!(
        event_type.as_bytes(),
        b"text_delta" | b"reasoning_delta" | b"tool_call_delta" | b"tool_progress"
    )
}

#[inline]
fn write_json_escaped(buf: &mut Vec<u8>, s: &str) {
    buf.push(b'"');
    for b in s.bytes() {
        match b {
            b'"' => buf.extend_from_slice(br#"\""#),
            b'\\' => buf.extend_from_slice(br#"\\"#),
            b'\n' => buf.extend_from_slice(br#"\n"#),
            b'\r' => buf.extend_from_slice(br#"\r"#),
            b'\t' => buf.extend_from_slice(br#"\t"#),
            0..=31 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                buf.extend_from_slice(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(b >> 4) as usize],
                    HEX[(b & 0x0f) as usize],
                ]);
            }
            _ => buf.push(b),
        }
    }
    buf.push(b'"');
}

/// Format a zero-DOM slim delta JSONL line into `buf` (`~75%` smaller than full v2 event).
///
/// Format:
/// `{"type":"event","seq":42,"turn_id":"t-1","event":"text_delta","delta":"hello"}\n`
pub fn encode_slim_delta(
    buf: &mut Vec<u8>,
    seq: u64,
    session_id: Option<&str>,
    turn_id: Option<&str>,
    event_kind: &str,
    delta: &str,
    call_id: Option<&str>,
) {
    buf.clear();
    buf.extend_from_slice(br#"{"type":"event","seq":"#);
    let _ = write!(buf, "{seq}");
    if let Some(sid) = session_id {
        buf.extend_from_slice(br#","session_id":"#);
        write_json_escaped(buf, sid);
    }
    if let Some(tid) = turn_id {
        buf.extend_from_slice(br#","turn_id":"#);
        write_json_escaped(buf, tid);
    }
    buf.extend_from_slice(br#","event":"#);
    write_json_escaped(buf, event_kind);
    if let Some(cid) = call_id {
        buf.extend_from_slice(br#","call_id":"#);
        write_json_escaped(buf, cid);
    }
    buf.extend_from_slice(br#","delta":"#);
    write_json_escaped(buf, delta);
    buf.extend_from_slice(b"}\n");
}

/// Write a zero-DOM slim delta line directly to `out`.
pub fn write_slim_delta<W: Write>(
    out: &mut W,
    seq: u64,
    session_id: Option<&str>,
    turn_id: Option<&str>,
    event_kind: &str,
    delta: &str,
    call_id: Option<&str>,
) -> io::Result<()> {
    let mut buf = Vec::with_capacity(delta.len() + 128);
    encode_slim_delta(
        &mut buf, seq, session_id, turn_id, event_kind, delta, call_id,
    );
    out.write_all(&buf)?;
    out.flush()
}
