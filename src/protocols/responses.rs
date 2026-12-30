//! Responses request encoding and bounded SSE/JSON response decoding.
use crate::backend::{
    AttachmentKind, BackendError, Completion, CompletionRequest, MALFORMED_TOOL_CALL_ANNOTATION,
    MAX_RESPONSE_BYTES, ProviderEvent, RequestAttachment, StopReason, Usage,
};
use crate::core::{Turn, TurnRole};
use crate::tools::ToolCall;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

use super::content::{
    attachment_source, attachment_turn_matches, attachments_for_context, strip_internal_turn_ids,
};
use super::{
    emit_completion_events, extract_annotations, is_recv_body_poll_timeout, parse_tool_call,
    parse_usage, read_bounded_json_body,
};

#[derive(Clone, Copy)]
pub(super) struct ResponsesRouteContext<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub identity_scope: &'a str,
    pub codex: bool,
    pub deepseek: bool,
    pub reasoning_model: bool,
}

const MAX_RESPONSES_REASONING_ITEMS: usize = 256;
const MAX_RESPONSES_REASONING_BYTES: usize = 768 * 1024;
const MAX_DISPLAY_REASONING_BYTES: usize = 64 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponsesReasoningHistory {
    #[serde(rename = "type")]
    kind: String,
    wire: String,
    provider: String,
    model: String,
    identity_scope: String,
    reasoning_items: Vec<Value>,
    signature: String,
}

fn reasoning_history_digest(
    provider: &str,
    model: &str,
    identity_scope: &str,
    items: &[Value],
) -> Result<String, BackendError> {
    let mut hasher = super::blob_store::HashWriter::new();
    serde_json::to_writer(
        &mut hasher,
        &(
            "responses_reasoning_v1",
            provider,
            "responses",
            model,
            identity_scope,
            items,
        ),
    )
    .map_err(|_| BackendError::InvalidResponse("Responses reasoning encoding failed".into()))?;
    Ok(hasher.finalize_hex())
}

fn validate_reasoning_items_bounded(items: &[Value]) -> Result<(), BackendError> {
    if items.len() > MAX_RESPONSES_REASONING_ITEMS {
        return Err(BackendError::InvalidResponse(
            "Responses reasoning history exceeds item bound".into(),
        ));
    }
    let mut counter = super::blob_store::ByteCountWriter::new();
    serde_json::to_writer(&mut counter, items).map_err(|_| {
        BackendError::InvalidResponse("Responses reasoning history encoding failed".into())
    })?;
    if counter.bytes() > MAX_RESPONSES_REASONING_BYTES {
        return Err(BackendError::InvalidResponse(
            "Responses reasoning history exceeds byte bound".into(),
        ));
    }
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("reasoning") {
            return Err(BackendError::InvalidResponse(
                "Responses reasoning history contains non-reasoning item".into(),
            ));
        }
    }
    Ok(())
}

fn reasoning_summary_text(items: &[Value]) -> String {
    let mut out = Vec::new();
    for item in items {
        if let Some(summary) = item.get("summary").and_then(Value::as_array) {
            for part in summary {
                if let Some(text) = part.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    out.push(text.to_owned());
                }
            }
        }
    }
    out.join("\n")
}

fn annotate_reasoning_history(
    ctx: ResponsesRouteContext<'_>,
    items: Vec<Value>,
    annotations: &mut Vec<Value>,
) -> Result<(), BackendError> {
    if annotations.iter().any(|a| a["type"] == "native_history") {
        return Err(BackendError::InvalidResponse(
            "provider supplied reserved Responses history annotation".into(),
        ));
    }
    if items.is_empty() || ctx.deepseek {
        return Ok(());
    }
    for item in &items {
        if item.get("type").and_then(Value::as_str) != Some("reasoning") {
            return Err(BackendError::InvalidResponse(
                "Responses reasoning history contains non-reasoning item".into(),
            ));
        }
    }
    let summary = reasoning_summary_text(&items);
    if !summary.is_empty() {
        let mut end = summary.len().min(MAX_DISPLAY_REASONING_BYTES);
        while end > 0 && !summary.is_char_boundary(end) {
            end -= 1;
        }
        annotations.push(json!({"type": "reasoning", "text": &summary[..end]}));
    }
    let has_encrypted = items
        .iter()
        .any(|item| item.get("encrypted_content").is_some_and(|v| !v.is_null()));
    // Attach signed `native_history` only when bounded for session-record safety;
    // on extreme max-effort turns that exceed 256 items / 768 KiB of encrypted
    // reasoning ciphertext, gracefully omit the opaque replay blob for this turn
    // rather than aborting the session (Issue #27). Replay validation in
    // `validate_and_extract_reasoning_history` remains strictly fail-closed.
    if has_encrypted && validate_reasoning_items_bounded(&items).is_ok() {
        let signature =
            reasoning_history_digest(ctx.provider, ctx.model, ctx.identity_scope, &items)?;
        annotations.push(json!({
            "type": "native_history",
            "wire": "responses",
            "provider": ctx.provider,
            "model": ctx.model,
            "identity_scope": ctx.identity_scope,
            "reasoning_items": items,
            "signature": signature,
        }));
    }
    Ok(())
}

/// Build a zero-copy `ContentAtomV1` scatter-gather OpenAI Responses body (`ZPP-016`).
pub(crate) fn build_scatter_body<'a>(
    model: &str,
    instructions: Option<&str>,
    turns: &[crate::session::TurnView<'a>],
    ephemeral_btw_question: Option<&str>,
    store: bool,
) -> super::scatter::ScatterWirePlan<'a> {
    super::scatter::build_openai_responses_scatter_body(
        model,
        instructions,
        turns,
        ephemeral_btw_question,
        store,
    )
}

/// Validate any Responses opaque reasoning annotation on `turn` against `ctx`.
/// Unsigned, unscoped, tampered, DeepSeek, or wrong-scope opaque history fails
/// closed with `"Responses opaque history requires a verified identity scope"`.
pub(super) fn validate_and_extract_reasoning_history(
    turn: &Turn,
    ctx: ResponsesRouteContext<'_>,
) -> Result<Vec<Value>, BackendError> {
    let rejected = || {
        BackendError::Configuration(
            "Responses opaque history requires a verified identity scope".into(),
        )
    };
    let Some(metadata) = turn.metadata.as_ref() else {
        return Ok(Vec::new());
    };
    if metadata.get("encrypted_content").is_some() {
        return Err(rejected());
    }
    let Some(annotations) = metadata.get("annotations").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut found: Option<Vec<Value>> = None;
    for annotation in annotations {
        let is_opaque =
            annotation["type"] == "native_history" || annotation.get("encrypted_content").is_some();
        if !is_opaque {
            continue;
        }
        if ctx.deepseek || turn.role != TurnRole::Assistant || found.is_some() {
            return Err(rejected());
        }
        let saved: ResponsesReasoningHistory =
            serde_json::from_value(annotation.clone()).map_err(|_| rejected())?;
        if saved.kind != "native_history"
            || saved.wire != "responses"
            || saved.provider != ctx.provider
            || saved.model != ctx.model
            || saved.identity_scope != ctx.identity_scope
        {
            return Err(rejected());
        }
        validate_reasoning_items_bounded(&saved.reasoning_items).map_err(|_| rejected())?;
        let expected = reasoning_history_digest(
            ctx.provider,
            ctx.model,
            ctx.identity_scope,
            &saved.reasoning_items,
        )
        .map_err(|_| rejected())?;
        if saved.signature != expected {
            return Err(rejected());
        }
        found = Some(saved.reasoning_items);
    }
    Ok(found.unwrap_or_default())
}

pub(super) fn encode_request(
    request: &CompletionRequest<'_>,
    model: &str,
    reasoning_effort: Option<&str>,
    verbosity: Option<&str>,
) -> Result<Value, BackendError> {
    encode_request_inner(request, model, reasoning_effort, verbosity, None)
}

pub(super) fn encode_request_for_route(
    request: &CompletionRequest<'_>,
    model: &str,
    reasoning_effort: Option<&str>,
    verbosity: Option<&str>,
    route_ctx: ResponsesRouteContext<'_>,
) -> Result<Value, BackendError> {
    encode_request_inner(request, model, reasoning_effort, verbosity, Some(route_ctx))
}

fn encode_request_inner(
    request: &CompletionRequest<'_>,
    model: &str,
    reasoning_effort: Option<&str>,
    verbosity: Option<&str>,
    route_ctx: Option<ResponsesRouteContext<'_>>,
) -> Result<Value, BackendError> {
    let attachments = attachments_for_context(request.turns, request.attachments);
    let mut hoisted_instructions = Vec::new();
    let mut consumed_tool_attachments = BTreeSet::new();
    let mut input = if let Some(ctx) = route_ctx {
        checked_input(
            request.turns,
            &attachments,
            ctx,
            &mut hoisted_instructions,
            &mut consumed_tool_attachments,
        )?
    } else {
        legacy_input(request.turns, &attachments, &mut consumed_tool_attachments)?
    };
    let user_attachments: Vec<&RequestAttachment> = attachments
        .iter()
        .enumerate()
        .filter(|(idx, _)| !consumed_tool_attachments.contains(idx))
        .map(|(_, attachment)| *attachment)
        .collect();
    apply_responses_attachments(&mut input, &user_attachments)?;
    strip_internal_turn_ids(&mut input);
    let mut body = json!({
        "model": model,
        "input": input,
        "stream": true,
        "store": false,
    });
    let enable_encrypted_reasoning = route_ctx.is_some_and(|ctx| !ctx.deepseek);
    if let Some(effort) = reasoning_effort {
        if enable_encrypted_reasoning && effort != "none" {
            body["reasoning"] = json!({"effort": effort, "summary": "auto"});
            body["include"] = json!(["reasoning.encrypted_content"]);
        } else {
            body["reasoning"] = json!({"effort": effort});
        }
    } else if route_ctx.is_some_and(|ctx| ctx.codex) {
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    if let Some(verbosity) = verbosity {
        body["text"] = json!({"verbosity": verbosity});
    } else if route_ctx.is_some_and(|ctx| ctx.codex) {
        body["text"] = json!({"verbosity": "low"});
    }
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "name": tool.name,
                        "description": super::sanitize_str(&tool.description),
                        "parameters": super::sanitize_tool_schema(&tool.input_schema),
                        "strict": false,
                    })
                })
                .collect(),
        );
        body["tool_choice"] = json!("auto");
        if route_ctx.is_some_and(|ctx| !ctx.deepseek) {
            body["parallel_tool_calls"] = json!(true);
        }
    }
    let mut combined_instructions = request
        .instructions
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    if !hoisted_instructions.is_empty() {
        let joined = hoisted_instructions.join("\n\n");
        combined_instructions = Some(match combined_instructions {
            Some(existing) => format!("{existing}\n\n{joined}"),
            None => joined,
        });
    }
    if let Some(instructions) = combined_instructions {
        body["instructions"] = json!(super::sanitize_str(&instructions));
    }
    if let Some(metadata) = request.metadata {
        body["metadata"] = metadata.clone();
    }
    Ok(body)
}

fn tool_output_value(
    turn: &Turn,
    attachments: &[&RequestAttachment],
    consumed: &mut BTreeSet<usize>,
) -> Result<Value, BackendError> {
    let (output, _) = super::tool_result_text(turn);
    let output = super::sanitize_str(&output);
    let mut parts = Vec::new();
    for (idx, attachment) in attachments.iter().enumerate() {
        if attachment.turn_id != turn.id {
            continue;
        }
        attachment.input.validate()?;
        if attachment.input.kind != AttachmentKind::Image {
            return Err(BackendError::Configuration(
                "Responses tool results only support image attachments".into(),
            ));
        }
        consumed.insert(idx);
        parts.push(json!({
            "type": "input_image",
            "image_url": attachment_source(attachment)?,
            "detail": "auto",
        }));
    }
    if parts.is_empty() {
        Ok(Value::String(output.into_owned()))
    } else {
        let mut all = Vec::with_capacity(parts.len() + 1);
        if !output.is_empty() {
            all.push(json!({"type": "input_text", "text": output}));
        }
        all.extend(parts);
        Ok(Value::Array(all))
    }
}

fn legacy_input(
    turns: &[Turn],
    attachments: &[&RequestAttachment],
    consumed: &mut BTreeSet<usize>,
) -> Result<Vec<Value>, BackendError> {
    let mut input = Vec::new();
    for turn in turns {
        if turn.role == TurnRole::Tool {
            let call_id = turn
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("tool_call_id"))
                .and_then(Value::as_str)
                .unwrap_or(&turn.id);
            let output = tool_output_value(turn, attachments, consumed)?;
            input.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output,
            }));
        } else {
            input.extend(responses_input_items(turn, "system"));
        }
    }
    Ok(input)
}

fn checked_input(
    turns: &[Turn],
    attachments: &[&RequestAttachment],
    ctx: ResponsesRouteContext<'_>,
    hoisted_instructions: &mut Vec<String>,
    consumed: &mut BTreeSet<usize>,
) -> Result<Vec<Value>, BackendError> {
    let invalid =
        || BackendError::Configuration("invalid or unpaired Responses tool history".into());
    let mut input = Vec::new();
    let mut pending = BTreeSet::new();
    let mut ids = BTreeMap::new();
    let mut wire_ids = BTreeMap::new();
    let system_role = if !ctx.codex && !ctx.deepseek && ctx.reasoning_model {
        "developer"
    } else {
        "system"
    };
    for turn in turns {
        if turn.role == TurnRole::Tool {
            let id = turn
                .metadata
                .as_ref()
                .and_then(|m| m["tool_call_id"].as_str())
                .ok_or_else(invalid)?;
            if !pending.remove(id) {
                return Err(invalid());
            }
            let output = tool_output_value(turn, attachments, consumed)?;
            input.push(json!({"type":"function_call_output", "call_id":ids.get(id).ok_or_else(invalid)?, "output":output}));
            continue;
        }
        if !pending.is_empty() {
            return Err(invalid());
        }
        if turn.role == TurnRole::System && ctx.codex {
            if !turn.content.trim().is_empty() {
                hoisted_instructions.push(super::sanitize_str(&turn.content).into_owned());
            }
            continue;
        }
        if turn.role == TurnRole::Assistant {
            let reasoning_items = validate_and_extract_reasoning_history(turn, ctx)?;
            input.extend(reasoning_items);
        }
        let calls = turn.metadata.as_ref().and_then(|m| m.get("tool_calls"));
        if calls.is_some() && turn.role != TurnRole::Assistant {
            return Err(invalid());
        }
        if let Some(calls) = calls {
            let calls = calls.as_array().ok_or_else(invalid)?;
            if calls.is_empty() || calls.len() > 128 {
                return Err(invalid());
            }
            if !turn.content.is_empty() {
                input.push(
                    json!({"role":"assistant", "content":super::sanitize_str(&turn.content)}),
                );
            }
            for call in calls {
                let id = call["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 4096)
                    .ok_or_else(invalid)?;
                let name = call["name"]
                    .as_str()
                    .filter(|name| {
                        !name.is_empty()
                            && name.len() <= 64
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
                    .ok_or_else(invalid)?;
                let arguments = call
                    .get("arguments")
                    .filter(|value| value.is_object())
                    .ok_or_else(invalid)?;
                if ids.contains_key(id) {
                    return Err(invalid());
                }
                let wire_id = if ctx.codex || !is_valid_responses_call_id(id) {
                    codex_call_id(id)
                } else {
                    id.to_owned()
                };
                if wire_ids.insert(wire_id.clone(), id.to_owned()).is_some() {
                    return Err(BackendError::Configuration(
                        "Responses tool ID mapping collision".into(),
                    ));
                }
                ids.insert(id.to_owned(), wire_id.clone());
                pending.insert(id.to_owned());
                input.push(json!({"type":"function_call", "call_id":wire_id, "name":name, "arguments":arguments.to_string()}));
            }
        } else {
            input.extend(responses_input_items(turn, system_role));
        }
    }
    if !pending.is_empty() {
        return Err(invalid());
    }
    Ok(input)
}

fn is_valid_responses_call_id(id: &str) -> bool {
    id.len() <= 64
        && !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn codex_call_id(id: &str) -> String {
    if is_valid_responses_call_id(id) {
        id.to_owned()
    } else {
        let digest = format!("{:x}", Sha256::digest(id.as_bytes()));
        format!("zpi1_{}", &digest[..59])
    }
}

pub(super) fn read_response(
    body: &mut ureq::Body,
    streaming: bool,
    strict_terminal: bool,
    cancelled: &dyn Fn() -> bool,
    sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
) -> Result<Completion, BackendError> {
    if !streaming {
        let mut payload = read_bounded_json_body(body, cancelled)?;
        let truncated = validate_responses_terminal(&mut payload, true)?;
        let completion = completion_from_responses_json(&payload, truncated)?;
        emit_completion_events(&completion, sink)?;
        Ok(completion)
    } else {
        read_responses_stream(body, strict_terminal, false, None, cancelled, sink)
    }
}

pub(super) fn read_response_for_route(
    body: &mut ureq::Body,
    streaming: bool,
    route_ctx: ResponsesRouteContext<'_>,
    cancelled: &dyn Fn() -> bool,
    sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
) -> Result<Completion, BackendError> {
    let sink = &mut |event| {
        if cancelled() {
            return Err(BackendError::Cancelled);
        }
        sink(event)
    };
    if streaming {
        read_responses_stream(body, true, true, Some(route_ctx), cancelled, sink)
    } else {
        let mut payload = read_bounded_json_body(body, cancelled)?;
        let truncated = validate_responses_terminal(&mut payload, true)?;
        let mut reasoning_items = Vec::new();
        validate_strict_output(&mut payload, !route_ctx.deepseek, &mut reasoning_items)?;
        let mut completion = completion_from_responses_json(&payload, truncated)?;
        annotate_reasoning_history(route_ctx, reasoning_items, &mut completion.annotations)?;
        emit_completion_events(&completion, &mut |event| {
            if cancelled() {
                return Err(BackendError::Cancelled);
            }
            sink(event)
        })?;
        Ok(completion)
    }
}

fn push_unique_reasoning_item(items: &mut Vec<Value>, item: Value) {
    if let Some(id) = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        if let Some(existing) = items
            .iter_mut()
            .find(|existing| existing.get("id").and_then(Value::as_str) == Some(id))
        {
            *existing = item;
            return;
        }
    } else if items.iter().any(|existing| existing == &item) {
        return;
    }
    items.push(item);
}

fn validate_strict_output(
    payload: &mut Value,
    allow_encrypted_reasoning: bool,
    reasoning_items: &mut Vec<Value>,
) -> Result<(), BackendError> {
    if payload.get("error").is_some_and(|value| !value.is_null()) {
        return Err(BackendError::InvalidResponse(
            "Responses returned an error".into(),
        ));
    }
    let output = payload
        .get_mut("output")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            BackendError::InvalidResponse("Responses terminal output is missing".into())
        })?;
    let mut ids = BTreeSet::new();
    for item in output.iter() {
        match item["type"].as_str() {
            Some("message") => (),
            Some("function_call") => {
                if item["call_id"].as_str().is_none() || item["arguments"].as_str().is_none() {
                    return Err(BackendError::InvalidResponse(
                        "incomplete Responses function call".into(),
                    ));
                }
                let mut ignored = Vec::new();
                let (call, _) = parse_response_function_call_checked(item, &mut ignored)
                    .ok_or_else(|| {
                        BackendError::InvalidResponse("incomplete Responses function call".into())
                    })?;
                validate_checked_call(&call)?;
                if !ids.insert(call.id) {
                    return Err(BackendError::InvalidResponse(
                        "duplicate Responses function call".into(),
                    ));
                }
            }
            Some("reasoning") if item.get("encrypted_content").is_none_or(Value::is_null) => {
                push_unique_reasoning_item(reasoning_items, item.clone());
            }
            Some("reasoning") if allow_encrypted_reasoning => {
                push_unique_reasoning_item(reasoning_items, item.clone());
            }
            Some("reasoning") => {
                return Err(BackendError::InvalidResponse(
                    "opaque Responses reasoning requires a verified history scope".into(),
                ));
            }
            // Forward-compatible non-tool server-managed items returned by
            // modern OpenAI Responses / Codex endpoints.
            Some(
                "web_search_call"
                | "compaction"
                | "item_reference"
                | "file_search_call"
                | "code_interpreter_call"
                | "image_generation_call",
            ) => (),
            _ => {
                return Err(BackendError::InvalidResponse(
                    "unsupported Responses output item".into(),
                ));
            }
        }
    }
    // Reasoning and server-managed items are never assistant answer text.
    output.retain(|item| matches!(item["type"].as_str(), Some("message" | "function_call")));
    Ok(())
}

fn apply_responses_attachments(
    input: &mut [Value],
    attachments: &[&RequestAttachment],
) -> Result<(), BackendError> {
    for attachment in attachments {
        attachment.input.validate()?;
        let message = input
            .iter_mut()
            .rev()
            .find(|item| {
                item.get("role").and_then(Value::as_str) == Some("user")
                    && attachment_turn_matches(item, &attachment.turn_id)
                    && item.get("content").is_some()
            })
            .ok_or_else(|| {
                BackendError::InvalidResponse("attachment has no corresponding user message".into())
            })?;
        let text = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let content = message
            .get_mut("content")
            .ok_or_else(|| BackendError::InvalidResponse("message content missing".into()))?;
        let parts = if let Value::Array(parts) = content {
            parts
        } else {
            *content = Value::Array(vec![json!({"type":"input_text", "text": text})]);
            content.as_array_mut().ok_or_else(|| {
                BackendError::InvalidResponse("message content is not an array".into())
            })?
        };
        match attachment.input.kind {
            AttachmentKind::Image => parts.push(json!({
                "type": "input_image",
                "image_url": attachment_source(attachment)?,
                "detail": "auto",
            })),
            AttachmentKind::File => {
                let mut part = json!({ "type": "input_file" });
                if let Some(file_id) = &attachment.input.file_id {
                    part["file_id"] = json!(file_id);
                } else if attachment.data.is_some() || attachment.sha256.is_some() {
                    part["file_data"] = json!(attachment_source(attachment)?);
                    if let Some(filename) = &attachment.filename {
                        part["filename"] = json!(filename);
                    }
                } else {
                    return Err(BackendError::Configuration(
                        "file attachment requires workspace bytes or provider file_id".into(),
                    ));
                }
                parts.push(part);
            }
        }
    }
    Ok(())
}

fn responses_input_items(turn: &Turn, system_role: &str) -> Vec<Value> {
    if turn.role == TurnRole::Tool {
        let call_id = turn
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("tool_call_id"))
            .and_then(Value::as_str)
            .unwrap_or(&turn.id);
        let (output, _) = super::tool_result_text(turn);
        return vec![json!({
            "type": "function_call_output",
            "call_id": call_id,
            "output": super::sanitize_str(&output),
        })];
    }
    if turn.role == TurnRole::Assistant
        && let Some(calls) = turn
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("tool_calls"))
            .and_then(Value::as_array)
    {
        return calls
            .iter()
            .filter_map(|item| {
                Some(json!({
                    "type": "function_call",
                    "call_id": item.get("id")?.as_str()?,
                    "name": item.get("name")?.as_str()?,
                    "arguments": item.get("arguments")?.to_string(),
                }))
            })
            .collect();
    }
    let role = match turn.role {
        TurnRole::System => system_role,
        TurnRole::User => "user",
        TurnRole::Assistant => "assistant",
        TurnRole::Tool => unreachable!(),
    };
    // ZE-210: an empty final answer carries nothing to replay; omit it rather
    // than send an empty assistant message some providers reject.
    if turn.role == TurnRole::Assistant && turn.content.is_empty() {
        return Vec::new();
    }
    vec![json!({
        "role": role,
        "content": super::sanitize_str(&turn.content),
        "_zenpi_turn_id": turn.id,
    })]
}

fn extract_responses_refusal(payload: &Value) -> Option<String> {
    if let Some(refusal) = payload.get("refusal").and_then(Value::as_str) {
        return Some(refusal.to_owned());
    }
    payload
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("message"))
        .flat_map(|item| item.get("content").and_then(Value::as_array))
        .flatten()
        .find_map(|part| {
            if part.get("type").and_then(Value::as_str) == Some("refusal") {
                part.get("refusal")
                    .or_else(|| part.get("text"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            } else {
                None
            }
        })
}

fn extract_responses_content(payload: &Value) -> Result<String, BackendError> {
    if let Some(text) = payload.get("output_text").and_then(Value::as_str) {
        return Ok(text.to_owned());
    }
    let output = payload
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| BackendError::InvalidResponse("missing output".into()))?;
    let mut text = String::new();
    for item in output {
        let Some(content) = item.get("content") else {
            continue;
        };
        match content {
            Value::String(value) => text.push_str(value),
            Value::Array(parts) => {
                for part in parts {
                    if let Some(value) = part.get("text").and_then(Value::as_str) {
                        text.push_str(value);
                    }
                }
            }
            other => {
                return Err(BackendError::InvalidResponse(format!(
                    "response content must be a string or text parts, got {other}"
                )));
            }
        }
    }
    // ZE-210: an output list with no text (e.g. reasoning only) is a valid,
    // empty answer; only a missing or malformed output is rejected.
    Ok(text)
}

fn read_responses_stream(
    body: &mut ureq::Body,
    strict_terminal: bool,
    strict_stream: bool,
    route_ctx: Option<ResponsesRouteContext<'_>>,
    cancelled: &dyn Fn() -> bool,
    sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
) -> Result<Completion, BackendError> {
    use std::io::Read;

    let configured = body.with_config().limit(MAX_RESPONSE_BYTES as u64).reader();
    let mut reader = configured;
    // Some OpenAI-compatible proxies ignore `stream:true` and return a
    // regular Responses JSON object. Accept that shape as a compatibility
    // fallback while keeping the normal path event-aware.
    let mut content = String::new();
    let mut usage = None;
    let mut model = None;
    let mut saw_completed = false;
    let mut truncated = false;
    let mut tool_calls = Vec::new();
    let mut malformed_calls = Vec::new();
    let mut response_id: Option<String> = None;
    let mut refusal: Option<String> = None;
    let mut annotations = Vec::new();
    let mut reasoning_items = Vec::new();
    let mut saw_any_bytes = false;
    let mut pending = Vec::new();
    let mut frame = Vec::new();
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        if cancelled() {
            return Err(BackendError::Cancelled);
        }
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                saw_any_bytes = true;
                read
            }
            Err(error) if is_recv_body_poll_timeout(&error) => {
                if cancelled() {
                    return Err(BackendError::Cancelled);
                }
                // This timeout is intentionally a cancellation poll, not a
                // provider failure. ureq retains the body handler and its
                // global deadline, so a later chunk can continue the same SSE
                // frame without opening a second request.
                continue;
            }
            Err(error) if saw_any_bytes => {
                return Err(BackendError::ResponseStreamError(error.to_string()));
            }
            Err(error) => return Err(BackendError::Transport(error.to_string())),
        };
        pending.extend_from_slice(&chunk[..read]);
        while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
            let line = pending.drain(..=newline).collect::<Vec<_>>();
            let line = if strict_stream {
                let Some(line) = response_frame_line(&line, &mut frame)? else {
                    continue;
                };
                line
            } else {
                line
            };
            process_responses_line(
                strict_terminal,
                strict_stream,
                route_ctx,
                &line,
                &mut content,
                &mut usage,
                &mut model,
                (&mut saw_completed, &mut truncated),
                &mut tool_calls,
                &mut malformed_calls,
                &mut response_id,
                &mut refusal,
                &mut annotations,
                &mut reasoning_items,
                sink,
            )?;
        }
    }
    if !pending.is_empty() {
        if strict_stream {
            return Err(BackendError::InvalidResponse(
                "unterminated Responses SSE frame".into(),
            ));
        }
        process_responses_line(
            strict_terminal,
            strict_stream,
            route_ctx,
            &pending,
            &mut content,
            &mut usage,
            &mut model,
            (&mut saw_completed, &mut truncated),
            &mut tool_calls,
            &mut malformed_calls,
            &mut response_id,
            &mut refusal,
            &mut annotations,
            &mut reasoning_items,
            sink,
        )?;
    }
    if strict_stream && !frame.is_empty() {
        return Err(BackendError::InvalidResponse(
            "unterminated Responses SSE frame".into(),
        ));
    }
    if cancelled() {
        return Err(BackendError::Cancelled);
    }
    if !saw_completed {
        return Err(BackendError::InvalidResponse(
            "Responses stream ended without response.completed".into(),
        ));
    }
    if let Some(ctx) = route_ctx {
        annotate_reasoning_history(ctx, reasoning_items, &mut annotations)?;
    }
    // ZE-210: response.completed with no text is a valid empty answer; the
    // core decides whether an empty answer may end the turn.
    let mut completion = Completion {
        content,
        usage,
        model,
        tool_calls,
        response_id,
        refusal,
        annotations,
        stop_reason: StopReason::Stop,
    };
    completion.stop_reason = super::stop_reason(truncated, &completion);
    Ok(completion)
}

fn response_frame_line(line: &[u8], frame: &mut Vec<u8>) -> Result<Option<Vec<u8>>, BackendError> {
    let line = std::str::from_utf8(line)
        .map_err(|_| BackendError::InvalidResponse("invalid Responses SSE UTF-8".into()))?;
    let line =
        line.trim_matches(|character: char| character == '\0' || character.is_ascii_whitespace());
    if line.is_empty() {
        if frame.is_empty() {
            return Ok(None);
        }
        let mut data = b"data:".to_vec();
        data.append(frame);
        return Ok(Some(data));
    }
    if let Some(data) = line.strip_prefix("data:") {
        let data = data.strip_prefix(' ').unwrap_or(data);
        if frame.len().saturating_add(data.len()).saturating_add(1) > MAX_RESPONSE_BYTES {
            return Err(BackendError::InvalidResponse(
                "Responses SSE frame exceeds bound".into(),
            ));
        }
        if !frame.is_empty() {
            frame.push(b'\n');
        }
        frame.extend_from_slice(data.as_bytes());
    } else if !line.starts_with(':')
        && !line.starts_with("event:")
        && !line.starts_with("id:")
        && !line.starts_with("retry:")
    {
        return Err(BackendError::InvalidResponse(
            "invalid Responses SSE field".into(),
        ));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn process_responses_line(
    strict_terminal: bool,
    strict_stream: bool,
    route_ctx: Option<ResponsesRouteContext<'_>>,
    line: &[u8],
    content: &mut String,
    usage: &mut Option<Usage>,
    model: &mut Option<String>,
    (saw_completed, truncated): (&mut bool, &mut bool),
    tool_calls: &mut Vec<ToolCall>,
    malformed_calls: &mut Vec<MalformedResponsesCall>,
    response_id: &mut Option<String>,
    refusal: &mut Option<String>,
    annotations: &mut Vec<Value>,
    reasoning_items: &mut Vec<Value>,
    sink: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
) -> Result<(), BackendError> {
    let allow_encrypted_reasoning = route_ctx.is_some_and(|ctx| !ctx.deepseek);
    let line = std::str::from_utf8(line).map_err(|error| {
        BackendError::InvalidResponse(format!("Responses stream is not valid UTF-8: {error}"))
    })?;
    let clean_line =
        line.trim_matches(|character: char| character == '\0' || character.is_ascii_whitespace());
    if clean_line.starts_with('{') && !clean_line.contains("data:") {
        let mut payload: Value = serde_json::from_str(clean_line).map_err(|error| {
            BackendError::InvalidResponse(format!("invalid Responses JSON: {error}"))
        })?;
        *truncated = validate_responses_terminal(&mut payload, strict_terminal)?;
        let completion = completion_from_responses_json(&payload, *truncated)?;
        emit_completion_events(&completion, sink)?;
        *content = completion.content;
        *usage = completion.usage;
        *model = completion.model;
        *tool_calls = completion.tool_calls;
        *response_id = completion.response_id;
        *refusal = completion.refusal;
        *annotations = completion.annotations;
        *saw_completed = true;
        return Ok(());
    }
    let Some(data) = clean_line.strip_prefix("data:") else {
        return Ok(());
    };
    // Some compatible gateways pad SSE frames with NUL bytes between
    // events. They are transport padding, not part of the JSON payload.
    let data =
        data.trim_matches(|character: char| character == '\0' || character.is_ascii_whitespace());
    if data.is_empty() || data == "[DONE]" {
        if strict_stream && data == "[DONE]" && !*saw_completed {
            return Err(BackendError::InvalidResponse(
                "Responses does not use a DONE terminator".into(),
            ));
        }
        return Ok(());
    }
    if strict_stream && *saw_completed {
        return Err(BackendError::InvalidResponse(
            "Responses data after completed terminal".into(),
        ));
    }
    let event: Value = serde_json::from_str(data)
        .map_err(|error| BackendError::InvalidResponse(format!("invalid SSE event: {error}")))?;
    match event.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => {
            if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                content.push_str(delta);
                sink(ProviderEvent::TextDelta {
                    delta: delta.to_owned(),
                })?;
            }
        }
        Some("response.output_text.done") => {
            if let Some(value) = event.get("text").and_then(Value::as_str) {
                if content.is_empty() {
                    content.push_str(value);
                }
                sink(ProviderEvent::TextDone {
                    text: value.to_owned(),
                })?;
            }
        }
        Some("response.reasoning_text.delta" | "response.reasoning_summary_text.delta") => {
            if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                sink(ProviderEvent::ReasoningDelta {
                    delta: delta.to_owned(),
                })?;
            } else if strict_stream {
                return Err(BackendError::InvalidResponse(
                    "invalid Responses reasoning delta".into(),
                ));
            }
        }
        Some("response.created") => {
            let response = event.get("response").unwrap_or(&event);
            *response_id = response
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            *model = response
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            sink(ProviderEvent::ResponseCreated {
                response_id: response_id.clone(),
                model: model.clone(),
            })?;
        }
        Some("response.output_item.done") => {
            if strict_stream {
                let mut output = json!({"output":[event["item"].clone()]});
                validate_strict_output(&mut output, allow_encrypted_reasoning, reasoning_items)?;
            }
            if let Some(item) = event.get("item")
                && item.get("type").and_then(Value::as_str) == Some("function_call")
                && let Some((call, is_malformed)) =
                    parse_response_function_call_checked(item, malformed_calls)
            {
                if strict_stream {
                    if push_checked_tool_call(tool_calls, call.clone())? && !is_malformed {
                        sink(ProviderEvent::ToolCallDone { call })?;
                    }
                } else {
                    push_unique_tool_call(tool_calls, call);
                    if !is_malformed && let Some(call) = tool_calls.last().cloned() {
                        sink(ProviderEvent::ToolCallDone { call })?;
                    }
                }
            }
        }
        Some("response.function_call_arguments.delta") => {
            sink(ProviderEvent::ToolCallDelta {
                call_id: event
                    .get("call_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                name: event.get("name").and_then(Value::as_str).map(str::to_owned),
                arguments_delta: event
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })?;
        }
        Some("response.function_call_arguments.done") => {
            if strict_stream && event.get("arguments").and_then(Value::as_str).is_none() {
                return Err(BackendError::InvalidResponse(
                    "incomplete Responses function arguments".into(),
                ));
            }
            if let Some(call_id) = event.get("call_id").and_then(Value::as_str)
                && let Some(name) = event.get("name").and_then(Value::as_str)
            {
                let arguments = event
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                let (call, is_malformed) = parse_responses_tool_call_or_malformed(
                    call_id,
                    name,
                    arguments,
                    malformed_calls,
                )?;
                if strict_stream {
                    if push_checked_tool_call(tool_calls, call.clone())? && !is_malformed {
                        sink(ProviderEvent::ToolCallDone { call })?;
                    }
                } else {
                    push_unique_tool_call(tool_calls, call.clone());
                    if !is_malformed {
                        sink(ProviderEvent::ToolCallDone { call })?;
                    }
                }
            }
        }
        Some(kind @ ("response.completed" | "response.done" | "response.incomplete")) => {
            let mut checked = event.get("response").unwrap_or(&event).clone();
            let incomplete = kind == "response.incomplete";
            *truncated = validate_responses_terminal(&mut checked, strict_terminal || incomplete)?;
            if incomplete && !*truncated {
                return Err(BackendError::InvalidResponse(
                    "Responses incomplete terminal".into(),
                ));
            }
            if strict_stream {
                validate_strict_output(&mut checked, allow_encrypted_reasoning, reasoning_items)?;
                let calls = extract_responses_tool_calls_checked(&checked, malformed_calls)?;
                for call in tool_calls.iter() {
                    if !calls.contains(call) {
                        return Err(BackendError::InvalidResponse(
                            "Responses terminal tool calls conflict with stream".into(),
                        ));
                    }
                }
                for call in calls {
                    let is_malformed = malformed_calls.iter().any(|m| m.id == call.id);
                    if push_checked_tool_call(tool_calls, call.clone())? && !is_malformed {
                        sink(ProviderEvent::ToolCallDone { call })?;
                    }
                }
                if let Ok(text) = extract_responses_content(&checked) {
                    // An empty terminal output means "text arrived only as deltas"
                    // (Codex sends `output: []`), not a conflicting answer.
                    if !content.is_empty() && !text.is_empty() && *content != text {
                        return Err(BackendError::InvalidResponse(
                            "Responses terminal text conflicts with stream".into(),
                        ));
                    }
                    if content.is_empty() {
                        if !text.is_empty() {
                            sink(ProviderEvent::TextDone { text: text.clone() })?;
                        }
                        *content = text;
                    }
                }
            } else if content.is_empty()
                && let Ok(text) = extract_responses_content(&checked)
                && !text.is_empty()
            {
                sink(ProviderEvent::TextDone { text: text.clone() })?;
                *content = text;
            }
            let response = &checked;
            *saw_completed = true;
            *usage = response.get("usage").and_then(parse_usage);
            *model = response
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            *response_id = response
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| response_id.clone());
            *refusal = extract_responses_refusal(response);
            *annotations = extract_annotations(response);
            push_malformed_annotations(annotations, malformed_calls)?;
            if let Some(usage_value) = response.get("usage")
                && let Some(parsed) = parse_usage(usage_value)
            {
                sink(ProviderEvent::Usage { usage: parsed })?;
            }
            sink(ProviderEvent::Completed {
                response_id: response_id.clone(),
                model: model.clone(),
            })?;
        }
        Some("response.refusal.delta") | Some("response.refusal.done") => {
            if let Some(value) = event
                .get("delta")
                .or_else(|| event.get("text"))
                .and_then(Value::as_str)
            {
                refusal.get_or_insert_with(String::new).push_str(value);
                sink(ProviderEvent::Refusal {
                    text: value.to_owned(),
                })?;
            }
        }
        Some("response.failed") | Some("error") => {
            let error = BackendError::provider_error("Responses", &extract_responses_error(&event));
            let _ = sink(ProviderEvent::Failed {
                message: error.to_string(),
                retryable: error.is_retryable(),
            });
            return Err(error);
        }
        _ => {}
    }
    Ok(())
}

fn push_checked_tool_call(calls: &mut Vec<ToolCall>, call: ToolCall) -> Result<bool, BackendError> {
    validate_checked_call(&call)?;
    if let Some(existing) = calls.iter().find(|existing| existing.id == call.id) {
        if existing != &call {
            return Err(BackendError::InvalidResponse(
                "conflicting Responses function call".into(),
            ));
        }
        Ok(false)
    } else {
        if calls.len() >= 128 {
            return Err(BackendError::InvalidResponse(
                "too many Responses function calls".into(),
            ));
        }
        calls.push(call);
        Ok(true)
    }
}

fn validate_checked_call(call: &ToolCall) -> Result<(), BackendError> {
    if !call.arguments.is_object()
        || call.id.is_empty()
        || call.id.len() > 4096
        || call.id.chars().any(char::is_control)
        || call.name.is_empty()
        || call.name.len() > 64
        || !call
            .name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(BackendError::InvalidResponse(
            "invalid Responses function call".into(),
        ));
    }
    Ok(())
}

struct MalformedResponsesCall {
    id: String,
    name: String,
    error: String,
}

fn record_malformed_call(
    malformed: &mut Vec<MalformedResponsesCall>,
    id: &str,
    name: &str,
    error: String,
) {
    if !malformed.iter().any(|item| item.id == id) {
        malformed.push(MalformedResponsesCall {
            id: id.to_owned(),
            name: name.to_owned(),
            error,
        });
    }
}

fn push_malformed_annotations(
    annotations: &mut Vec<Value>,
    malformed: &[MalformedResponsesCall],
) -> Result<(), BackendError> {
    if annotations.iter().any(|annotation| {
        annotation.get("type").and_then(Value::as_str) == Some(MALFORMED_TOOL_CALL_ANNOTATION)
    }) {
        return Err(BackendError::InvalidResponse(
            "provider supplied reserved malformed_tool_call annotation".into(),
        ));
    }
    for item in malformed {
        annotations.push(json!({
            "type": MALFORMED_TOOL_CALL_ANNOTATION,
            "call_id": item.id,
            "name": item.name,
            "error": item.error,
        }));
    }
    Ok(())
}

fn parse_responses_tool_call_or_malformed(
    id: &str,
    name: &str,
    arguments: &str,
    malformed: &mut Vec<MalformedResponsesCall>,
) -> Result<(ToolCall, bool), BackendError> {
    let valid_id = !id.is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control);
    let valid_name = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if !valid_id || !valid_name {
        return Err(BackendError::InvalidResponse(
            "invalid Responses function call".into(),
        ));
    }
    match parse_tool_call(id, name, arguments) {
        Ok(call) if call.arguments.is_object() => Ok((call, false)),
        Ok(_) => {
            record_malformed_call(
                malformed,
                id,
                name,
                "tool call arguments must be a JSON object".into(),
            );
            Ok((
                ToolCall {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    arguments: Value::Object(serde_json::Map::new()),
                },
                true,
            ))
        }
        Err(BackendError::InvalidResponse(error)) => {
            record_malformed_call(malformed, id, name, error);
            Ok((
                ToolCall {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    arguments: Value::Object(serde_json::Map::new()),
                },
                true,
            ))
        }
        Err(error) => Err(error),
    }
}

fn completion_from_responses_json(
    payload: &Value,
    truncated: bool,
) -> Result<Completion, BackendError> {
    let mut malformed = Vec::new();
    let tool_calls = extract_responses_tool_calls_checked(payload, &mut malformed)?;
    let content = extract_responses_content(payload).or_else(|error| {
        if tool_calls.is_empty() && !truncated {
            Err(error)
        } else {
            Ok(String::new())
        }
    })?;
    let mut annotations = extract_annotations(payload);
    push_malformed_annotations(&mut annotations, &malformed)?;
    let mut completion = Completion {
        content,
        usage: payload.get("usage").and_then(parse_usage),
        model: payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        tool_calls,
        response_id: payload.get("id").and_then(Value::as_str).map(str::to_owned),
        refusal: extract_responses_refusal(payload),
        annotations,
        stop_reason: StopReason::Stop,
    };
    completion.stop_reason = super::stop_reason(truncated, &completion);
    Ok(completion)
}

fn push_unique_tool_call(calls: &mut Vec<ToolCall>, call: ToolCall) {
    if !calls.iter().any(|existing| existing.id == call.id) {
        calls.push(call);
    }
}

fn extract_responses_tool_calls_checked(
    payload: &Value,
    malformed: &mut Vec<MalformedResponsesCall>,
) -> Result<Vec<ToolCall>, BackendError> {
    let Some(output) = payload.get("output").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut calls = Vec::new();
    for item in output
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
    {
        let (call, _) = parse_response_function_call_checked(item, malformed).ok_or_else(|| {
            BackendError::InvalidResponse("response function call is incomplete".into())
        })?;
        calls.push(call);
    }
    Ok(calls)
}

fn parse_response_function_call_checked(
    item: &Value,
    malformed: &mut Vec<MalformedResponsesCall>,
) -> Option<(ToolCall, bool)> {
    if item
        .get("status")
        .is_some_and(|status| status != "completed")
    {
        return None;
    }
    let id = item
        .get("call_id")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)?;
    let name = item.get("name").and_then(Value::as_str)?;
    let arguments = item
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    parse_responses_tool_call_or_malformed(id, name, arguments, malformed).ok()
}

fn extract_responses_error(event: &Value) -> String {
    let error = event.get("error").or_else(|| {
        event
            .get("response")
            .and_then(|response| response.get("error"))
    });
    match error {
        Some(error @ (Value::String(_) | Value::Object(_))) => super::error_value_text(error),
        _ => "Responses stream failed".to_owned(),
    }
}

/// Accepts a completed terminal, or an incomplete one cut by
/// `max_output_tokens` (returns `true`). A truncated terminal drops function
/// calls that never completed: they have no arguments to report.
fn validate_responses_terminal(payload: &mut Value, strict: bool) -> Result<bool, BackendError> {
    if payload["status"] == "incomplete"
        && payload["incomplete_details"]["reason"] == "max_output_tokens"
    {
        if let Some(output) = payload.get_mut("output").and_then(Value::as_array_mut) {
            output.retain(|item| {
                item["type"] != "function_call"
                    || item
                        .get("status")
                        .is_none_or(|status| status == "completed")
            });
        }
        return Ok(true);
    }
    if payload
        .get("status")
        .is_some_and(|status| status != "completed")
        || (strict && payload["status"] != "completed")
        || payload
            .get("incomplete_details")
            .is_some_and(|details| !details.is_null())
    {
        return Err(BackendError::InvalidResponse(
            "Responses missing or incomplete terminal status".into(),
        ));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::{encode_request, extract_responses_content};
    use crate::{
        backend::{AttachmentKind, CompletionRequest, InputAttachment, RequestAttachment},
        core::{Turn, TurnRole},
    };
    use serde_json::json;
    use sha2::Digest;

    #[test]
    fn responses_output_text_variants_are_extracted() {
        assert_eq!(
            extract_responses_content(&json!({"output_text":"top-level"})).unwrap(),
            "top-level"
        );
        assert_eq!(
            extract_responses_content(&json!({
                "output": [
                    {"type":"reasoning","summary":[]},
                    {"type":"message","content":[
                        {"type":"output_text","text":"first"},
                        {"type":"output_text","text":" second"}
                    ]}
                ]
            }))
            .unwrap(),
            "first second"
        );
    }

    #[test]
    fn host_selected_template_fixture_expands_literal_arguments_into_exact_responses_text() {
        let root = tempfile::tempdir().unwrap();
        let template = "---\ndescription: Stage2 selected template\n---\nSTAGE2_HOST_TEMPLATE_BODY\n$ARGUMENTS\n";
        let command =
            "/zz-stage2-review STAGE2_HEADLESS_ANDROID_SECOND literal $1 $(touch never-created)";
        let path = root.path().join("zz-stage2-review.md");
        std::fs::write(&path, template).unwrap();
        let templates = crate::prompt_templates::PromptTemplates::load(
            &root.path().join("empty"),
            root.path(),
            &[],
            || false,
        )
        .unwrap();
        let expansion = templates.expand(command, || false).unwrap().unwrap();
        assert_eq!(expansion.name, "zz-stage2-review");
        assert_eq!(
            expansion.source_hash,
            format!("{:x}", sha2::Sha256::digest(template.as_bytes()))
        );
        let turns = vec![Turn::new("second", TurnRole::User, expansion.content)];
        let wire = encode_request(
            &CompletionRequest::new("second", &turns, None, &[]),
            "gpt-5.2-2025-12-11",
            Some("low"),
            None,
        )
        .unwrap();
        assert_eq!(
            wire["input"][0]["content"],
            "STAGE2_HOST_TEMPLATE_BODY\nSTAGE2_HEADLESS_ANDROID_SECOND literal $1 $(touch never-created)"
        );
        assert!(!wire.to_string().contains("/zz-stage2-review"));
        assert!(!wire.to_string().contains("input_file"));
        assert_eq!(wire["model"], "gpt-5.2-2025-12-11");
        assert_eq!(wire["reasoning"], json!({"effort":"low"}));
        assert!(!root.path().join("never-created").exists());
    }

    #[test]
    fn host_file_picker_wire_is_exact_and_does_not_attach_to_the_next_text_turn() {
        let text = "STAGE2_HEADLESS_ANDROID_FIRST @\"documents/fixture note.txt\"";
        let bytes = b"STAGE2_HOST_ATTACHMENT_PAYLOAD\n";
        let turns = vec![Turn::new("first", TurnRole::User, text)];
        let attachments = vec![RequestAttachment {
            turn_id: "first".into(),
            input: InputAttachment {
                kind: AttachmentKind::File,
                mime_type: "text/plain".into(),
                path: Some("documents/fixture note.txt".into()),
                url: None,
                file_id: None,
            },
            filename: Some("fixture note.txt".into()),
            data: Some(bytes.to_vec()),
            size_bytes: Some(bytes.len() as u64),
            sha256: None,
        }];
        let first = encode_request(
            &CompletionRequest::new("first", &turns, None, &[]).with_attachments(&attachments),
            "gpt-5.2",
            Some("high"),
            None,
        )
        .unwrap();
        assert_eq!(
            first["input"][0]["content"],
            json!([
                {"type":"input_text","text":text},
                {"type":"input_file","filename":"fixture note.txt","file_data":"data:text/plain;base64,U1RBR0UyX0hPU1RfQVRUQUNITUVOVF9QQVlMT0FECg=="}
            ])
        );
        assert_eq!(first["model"], "gpt-5.2");
        assert_eq!(first["reasoning"], json!({"effort":"high"}));
        let mut history = turns;
        history.push(Turn::new(
            "answer",
            TurnRole::Assistant,
            "STAGE2_HEADLESS_ANDROID_FIRST_DONE",
        ));
        history.push(Turn::new(
            "second",
            TurnRole::User,
            "STAGE2_HEADLESS_ANDROID_SECOND",
        ));
        let second = encode_request(
            &CompletionRequest::new("second", &history, None, &[]),
            "fixture",
            None,
            None,
        )
        .unwrap();
        assert!(!second.to_string().contains("input_file"));
        assert_eq!(
            second["input"][2]["content"],
            "STAGE2_HEADLESS_ANDROID_SECOND"
        );
    }
}
