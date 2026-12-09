//! Read-only Cursor project transcript adapter (`~/.cursor/projects`).
//!
//! Rewrites Cursor JSONL session records into Claude-compatible assistant/tool
//! records for BigSister's detectors. Reconciles duplicate call/message IDs by
//! keeping the final snapshot per ID (two-pass indexing), keeps unknown model
//! attribution as `"unknown"` (unpriced), omits usage when token counters are
//! absent (never fabricating observed zero usage), and never emits message text,
//! prompts or tool arguments/outputs.

use std::collections::HashMap;

use serde_json::{Value, json};

/// Two-pass Cursor JSONL rewriter.
#[derive(Default)]
pub struct Cursor {
    indexed: usize,
    read: usize,
    /// Last line index seen for each non-empty message/turn id.
    last_line_for_id: HashMap<String, usize>,
}

impl Cursor {
    /// Notes the file's next line in the first pass.
    pub fn index(&mut self, line: &str) {
        let n = self.indexed;
        self.indexed += 1;
        if let Some(v) = parse_obj(line)
            && let Some(id) = extract_id(&v)
        {
            self.last_line_for_id.insert(id.to_owned(), n);
        }
    }

    /// Rewrites the file's next line into zero or more Claude-format records.
    pub fn read(&mut self, line: &str, out: &mut Vec<String>) -> u64 {
        let n = self.read;
        self.read += 1;
        if n >= self.indexed || line.trim().is_empty() {
            return 0;
        }
        let Some(v) = parse_obj(line) else {
            return 1;
        };
        if let Some(id) = extract_id(&v)
            && self.last_line_for_id.get(id).copied() != Some(n)
        {
            // Earlier snapshot superseded by a later record for the same call/message id.
            return 0;
        }
        emit_cursor_record(&v, n, out);
        0
    }
}

pub(crate) fn parse_obj(line: &str) -> Option<Value> {
    let trimmed = line.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    v.is_object().then_some(v)
}

fn extract_id(v: &Value) -> Option<&str> {
    for key in ["id", "requestId", "messageId", "turnId", "callId"] {
        if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(s);
        }
    }
    v.get("message")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn extract_timestamp(v: &Value) -> Value {
    for key in ["timestamp", "createdAt", "created_at", "ts"] {
        if let Some(ts) = v.get(key)
            && !ts.is_null()
        {
            return ts.clone();
        }
    }
    Value::Null
}

pub(crate) fn extract_model(v: &Value) -> &str {
    for candidate in [
        v.get("model"),
        v.get("modelId"),
        v.get("message").and_then(|m| m.get("model")),
    ] {
        if let Some(s) = candidate
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return s;
        }
    }
    "unknown"
}

fn extract_session(v: &Value) -> &str {
    for key in ["sessionId", "session_id", "conversationId", "composerId"] {
        if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return s;
        }
    }
    "cursor-session"
}

fn extract_usage(v: &Value) -> Option<Value> {
    let u = v
        .get("usage")
        .or_else(|| v.get("tokenUsage"))
        .or_else(|| v.get("message").and_then(|m| m.get("usage")))?
        .as_object()?;
    let input = first_u64(
        u,
        &[
            "input_tokens",
            "inputTokens",
            "prompt_tokens",
            "promptTokens",
        ],
    );
    let output = first_u64(
        u,
        &[
            "output_tokens",
            "outputTokens",
            "completion_tokens",
            "completionTokens",
        ],
    );
    let cache_read = first_u64(
        u,
        &[
            "cache_read_input_tokens",
            "cacheReadInputTokens",
            "cache_read_tokens",
            "cached_tokens",
        ],
    );
    let cache_write = first_u64(
        u,
        &[
            "cache_creation_input_tokens",
            "cacheCreationInputTokens",
            "cache_write_tokens",
        ],
    );
    // Missing token counters must never be fabricated as observed zero usage.
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        return None;
    }
    Some(json!({
        "input_tokens": input.unwrap_or(0),
        "output_tokens": output.unwrap_or(0),
        "cache_read_input_tokens": cache_read.unwrap_or(0),
        "cache_creation_input_tokens": cache_write.unwrap_or(0),
    }))
}

pub(crate) fn first_u64(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|k| map.get(*k).and_then(Value::as_u64))
}

pub(crate) fn extract_tool_uses(v: &Value, line_idx: usize, prefix: &str) -> Vec<Value> {
    let Some(calls) = v
        .get("toolCalls")
        .or_else(|| v.get("tool_calls"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    calls
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let name = c
                .get("name")
                .or_else(|| c.get("tool"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let id = c
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{prefix}-call-{line_idx}-{i}"));
            Some(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": {},
            }))
        })
        .collect()
}

fn emit_cursor_record(v: &Value, line_idx: usize, out: &mut Vec<String>) {
    let usage = extract_usage(v);
    let tool_uses = extract_tool_uses(v, line_idx, "cursor");
    if usage.is_none() && tool_uses.is_empty() {
        return;
    }
    let id = extract_id(v)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("cursor-msg-{line_idx}"));
    let ts = extract_timestamp(v);
    let mut msg = json!({
        "id": id,
        "model": extract_model(v),
        "content": tool_uses,
    });
    if let Some(u) = usage {
        msg["usage"] = u;
    }
    out.push(
        json!({
            "type": "assistant",
            "timestamp": ts,
            "sessionId": extract_session(v),
            "message": msg,
        })
        .to_string(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_reconciles_duplicate_ids_and_preserves_unknown_model_and_missing_usage() {
        let lines = [
            r#"{"id":"m1","timestamp":"2026-12-05T00:00:01Z","model":"claude-sonnet-4","usage":{"inputTokens":100,"outputTokens":20}}"#,
            r#"{"id":"m1","timestamp":"2026-12-05T00:00:02Z","model":"claude-sonnet-4","usage":{"inputTokens":150,"outputTokens":40}}"#,
            r#"{"id":"m2","timestamp":"2026-12-05T00:00:03Z","usage":{"input_tokens":50,"output_tokens":10}}"#,
            r#"{"id":"m3","timestamp":"2026-12-05T00:00:04Z","usage":{}}"#,
            r#"{"id":"m4","timestamp":"2026-12-05T00:00:05Z","toolCalls":[{"name":"Read"}]}"#,
            "not-json",
            "",
        ];
        let mut c = Cursor::default();
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        let mut bad = 0;
        for l in lines {
            bad += c.read(l, &mut out);
        }
        assert_eq!(bad, 1);
        assert_eq!(out.len(), 3, "{out:?}");
        let v0: Value = serde_json::from_str(&out[0]).expect("json");
        assert_eq!(v0["message"]["usage"]["input_tokens"], json!(150));
        let v1: Value = serde_json::from_str(&out[1]).expect("json");
        assert_eq!(v1["message"]["model"], json!("unknown"));
        let v2: Value = serde_json::from_str(&out[2]).expect("json");
        assert!(v2["message"].get("usage").is_none());
        assert_eq!(v2["message"]["content"][0]["name"], json!("Read"));
    }

    #[test]
    fn cursor_handles_nested_message_id_session_id_and_missing_timestamp() {
        let lines = [
            r#"{"sessionId":"sess-1","message":{"id":"nested-1","model":"gpt-5","usage":{"inputTokens":25}}}"#,
            r#"{"usage":{"inputTokens":10}}"#,
        ];
        let mut c = Cursor::default();
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        for l in lines {
            assert_eq!(c.read(l, &mut out), 0);
        }
        assert_eq!(out.len(), 2);
        let v0: Value = serde_json::from_str(&out[0]).expect("json");
        assert_eq!(v0["sessionId"], json!("sess-1"));
        assert_eq!(v0["message"]["id"], json!("nested-1"));
        assert!(v0["timestamp"].is_null());
        let v1: Value = serde_json::from_str(&out[1]).expect("json");
        assert_eq!(v1["message"]["id"], json!("cursor-msg-1"));
    }
}
