//! Zero-copy `ContentAtomV1` scatter-gather wire framing (`ZPP-016`).
//!
//! Streams pre-escaped `ContentAtomV1` slices directly out of `PROT_READ | MAP_SHARED`
//! `.slab` extents while injecting Anthropic rolling `"cache_control":{"type":"ephemeral"}`
//! and OpenAI Responses envelopes dynamically — ZERO payload mutation and ZERO full-body
//! prefix copies, guaranteeing bit-identical upstream LLM KV-cache prefixes across
//! consecutive turns and `/btw` side-branches.
#![forbid(unsafe_code)]

use std::io::{self, Read, Write};

use serde_json::Value;

use crate::core::TurnRole;
use crate::session::TurnView;
use crate::slab::{ContentAtomKind, TurnFrameView};

/// One piece of a scatter-gather HTTP request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireChunk<'a> {
    /// Zero-copy borrowed slice (typically pointing straight into a `PROT_READ` `.slab` VMA
    /// or static `.rodata` framing delimiter).
    Borrowed(&'a [u8]),
    /// Dynamically generated framing bytes (JSON envelope delimiters, cache_control marker,
    /// or fallback escaped string for legacy `.jsonl` turns).
    Owned(Vec<u8>),
}

impl<'a> WireChunk<'a> {
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(vec) => vec.as_slice(),
        }
    }

    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }

    pub fn is_borrowed(&self) -> bool {
        matches!(self, Self::Borrowed(_))
    }
}

/// Scatter-gather wire body plan composed of zero-copy slab slices + small framing chunks.
#[derive(Debug, Clone, Default)]
pub struct ScatterWirePlan<'a> {
    chunks: Vec<WireChunk<'a>>,
    slab_borrowed_bytes: usize,
    slab_borrowed_chunks: usize,
}

impl<'a> ScatterWirePlan<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a static framing literal (zero allocation).
    pub fn push_literal(&mut self, lit: &'static [u8]) {
        if !lit.is_empty() {
            self.chunks.push(WireChunk::Borrowed(lit));
        }
    }

    /// Append a zero-copy slice borrowed directly from a `PROT_READ` slab atom.
    pub fn push_slab_slice(&mut self, slice: &'a [u8]) {
        if !slice.is_empty() {
            self.slab_borrowed_bytes = self.slab_borrowed_bytes.saturating_add(slice.len());
            self.slab_borrowed_chunks += 1;
            self.chunks.push(WireChunk::Borrowed(slice));
        }
    }

    /// Append a small dynamically formatted framing buffer.
    pub fn push_owned(&mut self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.chunks.push(WireChunk::Owned(bytes));
        }
    }

    pub fn chunks(&self) -> &[WireChunk<'a>] {
        &self.chunks
    }

    pub fn total_bytes(&self) -> usize {
        self.chunks.iter().map(WireChunk::len).sum()
    }

    /// Total bytes streamed zero-copy directly out of `PROT_READ` slab memory.
    pub fn slab_borrowed_bytes(&self) -> usize {
        self.slab_borrowed_bytes
    }

    /// Number of zero-copy chunks borrowed directly from `PROT_READ` slab memory.
    pub fn slab_borrowed_chunks(&self) -> usize {
        self.slab_borrowed_chunks
    }

    /// Create a streaming `io::Read` adapter over this scatter plan (`0` full-body allocation).
    pub fn to_reader(&self) -> ScatterWireReader<'_> {
        ScatterWireReader {
            chunks: &self.chunks,
            chunk_idx: 0,
            offset: 0,
        }
    }

    /// Write all scatter chunks sequentially to `writer`.
    pub fn write_to(&self, writer: &mut impl Write) -> io::Result<usize> {
        let mut written = 0_usize;
        for chunk in &self.chunks {
            let bytes = chunk.as_bytes();
            writer.write_all(bytes)?;
            written += bytes.len();
        }
        Ok(written)
    }

    /// Materialize the wire body into a single `Vec<u8>` (for verification and tests).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.total_bytes());
        for chunk in &self.chunks {
            out.extend_from_slice(chunk.as_bytes());
        }
        out
    }
}

/// Zero-allocation streaming `io::Read` over a [`ScatterWirePlan`].
pub struct ScatterWireReader<'a> {
    chunks: &'a [WireChunk<'a>],
    chunk_idx: usize,
    offset: usize,
}

impl Read for ScatterWireReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.chunk_idx < self.chunks.len() {
            let cur = self.chunks[self.chunk_idx].as_bytes();
            if self.offset < cur.len() {
                let n = (cur.len() - self.offset).min(buf.len());
                buf[..n].copy_from_slice(&cur[self.offset..self.offset + n]);
                self.offset += n;
                return Ok(n);
            }
            self.chunk_idx += 1;
            self.offset = 0;
        }
        Ok(0)
    }
}

/// Locate the pre-escaped `TextEscapedJson` slice inside a `TurnFrameView<'a>`, if present.
fn pre_escaped_text_atom<'a>(frame: TurnFrameView<'a>) -> Option<&'a [u8]> {
    if !frame.pre_escaped_atoms() {
        return None;
    }
    frame
        .atoms()
        .find(|(atom, _)| atom.kind == ContentAtomKind::TextEscapedJson as u16)
        .map(|(_, bytes)| bytes)
}

/// Push a JSON-quoted string for `turn.content()`, using the zero-copy `ContentAtomV1`
/// pre-escaped slice directly from `PROT_READ` memory whenever slab-backed!
fn push_turn_json_text<'a>(plan: &mut ScatterWirePlan<'a>, view: TurnView<'a>) {
    if let Some(frame) = view.slab_frame()
        && let Some(pre_escaped) = pre_escaped_text_atom(frame)
    {
        plan.push_slab_slice(pre_escaped);
        return;
    }
    let escaped = serde_json::to_vec(view.content()).unwrap_or_else(|_| b"\"\"".to_vec());
    plan.push_owned(escaped);
}

/// Build an Anthropic Messages API streaming JSON body via zero-copy `ContentAtomV1`
/// scatter-gather framing, injecting rolling `"cache_control":{"type":"ephemeral"}`
/// dynamically without mutating any `.slab` extent bytes.
///
/// When `ephemeral_btw_question` is `Some(q)`, the cache breakpoint stays pinned at the
/// final prefix turn so `/btw` shares `100%` of the parent's upstream KV-cache prefix!
pub fn build_anthropic_scatter_body<'a>(
    model: &str,
    system_prompt: Option<&str>,
    max_tokens: u64,
    turns: &[TurnView<'a>],
    ephemeral_btw_question: Option<&str>,
    rolling_cache_control: bool,
) -> ScatterWirePlan<'a> {
    let mut plan = ScatterWirePlan::new();
    plan.push_literal(br#"{"model":"#);
    plan.push_owned(serde_json::to_vec(model).unwrap_or_else(|_| b"\"\"".to_vec()));
    plan.push_literal(br#","stream":true,"max_tokens":"#);
    plan.push_owned(max_tokens.to_string().into_bytes());

    if let Some(sys) = system_prompt
        && !sys.is_empty()
    {
        plan.push_literal(br#","system":[{"type":"text","text":"#);
        plan.push_owned(serde_json::to_vec(sys).unwrap_or_else(|_| b"\"\"".to_vec()));
        if rolling_cache_control {
            plan.push_literal(br#","cache_control":{"type":"ephemeral"}"#);
        }
        plan.push_literal(br#"}]"#);
    }

    plan.push_literal(br#","messages":["#);

    // Determine which turn receives the rolling ephemeral cache breakpoint:
    // - Always pin the last non-system turn in `turns` (keeping prefix bit-identical
    //   even when an ephemeral `/btw` question follows!).
    let cache_target_idx = if rolling_cache_control {
        turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, t)| t.role() != TurnRole::System)
            .map(|(idx, _)| idx)
    } else {
        None
    };

    let mut emitted_messages = 0_usize;
    for (idx, &view) in turns.iter().enumerate() {
        if view.role() == TurnRole::System {
            continue;
        }
        if emitted_messages > 0 {
            plan.push_literal(b",");
        }
        emitted_messages += 1;
        let role_str: &'static [u8] = match view.role() {
            TurnRole::Assistant => br#"{"role":"assistant","content":[{"type":"text","text":"#,
            TurnRole::User | TurnRole::Tool | TurnRole::System => {
                br#"{"role":"user","content":[{"type":"text","text":"#
            }
        };
        plan.push_literal(role_str);
        push_turn_json_text(&mut plan, view);
        if cache_target_idx == Some(idx) {
            plan.push_literal(br#","cache_control":{"type":"ephemeral"}"#);
        }
        plan.push_literal(br#"}]}"#);
    }

    if let Some(question) = ephemeral_btw_question {
        if emitted_messages > 0 {
            plan.push_literal(b",");
        }
        plan.push_literal(br#"{"role":"user","content":[{"type":"text","text":"#);
        plan.push_owned(serde_json::to_vec(question).unwrap_or_else(|_| b"\"\"".to_vec()));
        plan.push_literal(br#"}]}"#);
    }

    plan.push_literal(br#"]}"#);
    plan
}

/// Build an OpenAI Responses API streaming JSON body via zero-copy `ContentAtomV1`
/// scatter-gather framing, preserving encrypted reasoning / `native_history` items
/// dynamically without mutating any `.slab` extent bytes.
pub fn build_openai_responses_scatter_body<'a>(
    model: &str,
    instructions: Option<&str>,
    turns: &[TurnView<'a>],
    ephemeral_btw_question: Option<&str>,
    store: bool,
) -> ScatterWirePlan<'a> {
    let mut plan = ScatterWirePlan::new();
    plan.push_literal(br#"{"model":"#);
    plan.push_owned(serde_json::to_vec(model).unwrap_or_else(|_| b"\"\"".to_vec()));
    plan.push_literal(br#","stream":true,"store":"#);
    plan.push_literal(if store { b"true" } else { b"false" });

    if let Some(inst) = instructions
        && !inst.is_empty()
    {
        plan.push_literal(br#","instructions":"#);
        plan.push_owned(serde_json::to_vec(inst).unwrap_or_else(|_| b"\"\"".to_vec()));
    }

    plan.push_literal(br#","input":["#);
    let mut emitted_items = 0_usize;

    for &view in turns {
        if view.role() == TurnRole::System {
            continue;
        }
        // Replay signed encrypted reasoning items from `native_history` before assistant text.
        if view.has_opaque_provider_state()
            && let Some(meta) = view.metadata_cow()
            && let Some(annotations) = meta.get("annotations").and_then(Value::as_array)
        {
            for ann in annotations {
                if ann["type"] == "native_history"
                    && ann["wire"] == "responses"
                    && let Some(items) = ann.get("reasoning_items").and_then(Value::as_array)
                {
                    for item in items {
                        if emitted_items > 0 {
                            plan.push_literal(b",");
                        }
                        emitted_items += 1;
                        plan.push_owned(
                            serde_json::to_vec(item).unwrap_or_else(|_| b"{}".to_vec()),
                        );
                    }
                }
            }
        }
        if emitted_items > 0 {
            plan.push_literal(b",");
        }
        emitted_items += 1;
        match view.role() {
            TurnRole::Assistant => {
                plan.push_literal(
                    br#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"#,
                );
                push_turn_json_text(&mut plan, view);
                plan.push_literal(br#"}]}"#);
            }
            TurnRole::User | TurnRole::Tool | TurnRole::System => {
                plan.push_literal(
                    br#"{"type":"message","role":"user","content":[{"type":"input_text","text":"#,
                );
                push_turn_json_text(&mut plan, view);
                plan.push_literal(br#"}]}"#);
            }
        }
    }

    if let Some(question) = ephemeral_btw_question {
        if emitted_items > 0 {
            plan.push_literal(b",");
        }
        plan.push_literal(
            br#"{"type":"message","role":"user","content":[{"type":"input_text","text":"#,
        );
        plan.push_owned(serde_json::to_vec(question).unwrap_or_else(|_| b"\"\"".to_vec()));
        plan.push_literal(br#"}]}"#);
    }

    plan.push_literal(br#"]}"#);
    plan
}
