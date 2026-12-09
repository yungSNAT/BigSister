//! Read-only Copilot CLI JSONL adapter (`~/.copilot/session-state`).
//!
//! Handles both per-call usage events and cumulative session/turn usage
//! snapshots without double-counting:
//! - Cumulative snapshots (`1k -> 3k -> 5k`) emit reconciled incremental deltas
//!   so total observed usage is `5,000` (never summed to `9,000`).
//! - Repeated updates for the same call/request ID keep only the final snapshot
//!   (two-pass indexing).
//! - Independent calls with distinct IDs and identical token counts or
//!   timestamps each count separately.
//! - Unknown model attribution stays `"unknown"` (unpriced); missing token
//!   counters are omitted rather than fabricated as observed zero usage.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::cursor::{extract_model, extract_timestamp, extract_tool_uses, first_u64, parse_obj};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct TokenSnapshot {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl TokenSnapshot {
    fn delta_from(self, prev: Self) -> Self {
        Self {
            input: self.input.saturating_sub(prev.input),
            output: self.output.saturating_sub(prev.output),
            cache_read: self.cache_read.saturating_sub(prev.cache_read),
            cache_write: self.cache_write.saturating_sub(prev.cache_write),
        }
    }

    fn is_zero(self) -> bool {
        self.input == 0 && self.output == 0 && self.cache_read == 0 && self.cache_write == 0
    }
}

/// Two-pass Copilot CLI JSONL rewriter with per-call & cumulative snapshot reconciliation.
#[derive(Default)]
pub struct CopilotCli {
    indexed: usize,
    read: usize,
    /// Last line index seen for each explicit call/request id.
    last_line_for_call: HashMap<String, usize>,
    /// High-water cumulative usage per `(session_id, model)` scope.
    cumulative_high_water: HashMap<(String, String), TokenSnapshot>,
}

impl CopilotCli {
    /// Notes the file's next line in the first pass.
    pub fn index(&mut self, line: &str) {
        let n = self.indexed;
        self.indexed += 1;
        if let Some(v) = parse_obj(line)
            && let Some(id) = extract_call_id(&v)
        {
            self.last_line_for_call.insert(id.to_owned(), n);
        }
    }

    /// Rewrites the file's next line into Claude-compatible records.
    pub fn read(&mut self, line: &str, out: &mut Vec<String>) -> u64 {
        let n = self.read;
        self.read += 1;
        if n >= self.indexed || line.trim().is_empty() {
            return 0;
        }
        let Some(v) = parse_obj(line) else {
            return 1;
        };
        if let Some(id) = extract_call_id(&v)
            && self.last_line_for_call.get(id).copied() != Some(n)
        {
            return 0;
        }
        self.emit_record(&v, n, out);
        0
    }

    fn emit_record(&mut self, v: &Value, line_idx: usize, out: &mut Vec<String>) {
        let session = extract_session(v);
        let model = extract_model(v);
        let reconciled = self.reconcile_usage(v, session, model);
        let tool_uses = extract_tool_uses(v, line_idx, "copilot");
        if reconciled.is_none() && tool_uses.is_empty() {
            return;
        }
        let id = extract_call_id(v)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("copilot-cli-{line_idx}"));
        let mut msg = json!({
            "id": id,
            "model": model,
            "content": tool_uses,
        });
        if let Some(u) = reconciled {
            msg["usage"] = json!({
                "input_tokens": u.input,
                "output_tokens": u.output,
                "cache_read_input_tokens": u.cache_read,
                "cache_creation_input_tokens": u.cache_write,
            });
        }
        out.push(
            json!({
                "type": "assistant",
                "timestamp": extract_timestamp(v),
                "sessionId": session,
                "message": msg,
            })
            .to_string(),
        );
    }

    fn reconcile_usage(&mut self, v: &Value, session: &str, model: &str) -> Option<TokenSnapshot> {
        let (snap, is_cumulative) = extract_usage_snapshot(v)?;
        if !is_cumulative {
            return Some(snap);
        }
        let key = (session.to_owned(), model.to_owned());
        let prev = self
            .cumulative_high_water
            .get(&key)
            .copied()
            .unwrap_or_default();
        let delta = snap.delta_from(prev);
        let next_hw = TokenSnapshot {
            input: prev.input.max(snap.input),
            output: prev.output.max(snap.output),
            cache_read: prev.cache_read.max(snap.cache_read),
            cache_write: prev.cache_write.max(snap.cache_write),
        };
        self.cumulative_high_water.insert(key, next_hw);
        (!delta.is_zero()).then_some(delta)
    }
}

fn extract_call_id(v: &Value) -> Option<&str> {
    for key in ["callId", "requestId", "messageId", "id"] {
        if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(s);
        }
    }
    None
}

fn extract_session(v: &Value) -> &str {
    for key in ["sessionId", "session_id", "conversationId"] {
        if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return s;
        }
    }
    "copilot-cli-session"
}

fn select_usage_object(v: &Value) -> Option<(&Map<String, Value>, bool)> {
    if let Some(u) = v.get("cumulativeUsage").and_then(Value::as_object) {
        return Some((u, true));
    }
    if let Some(u) = v.get("totalUsage").and_then(Value::as_object) {
        return Some((u, true));
    }
    let u = v.get("usage").and_then(Value::as_object)?;
    let is_cum = v
        .get("usageMode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.eq_ignore_ascii_case("cumulative"))
        || v.get("cumulative")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    Some((u, is_cum))
}

fn extract_usage_snapshot(v: &Value) -> Option<(TokenSnapshot, bool)> {
    let (obj, cumulative) = select_usage_object(v)?;
    let input = first_u64(
        obj,
        &[
            "input_tokens",
            "inputTokens",
            "prompt_tokens",
            "promptTokens",
        ],
    );
    let output = first_u64(
        obj,
        &[
            "output_tokens",
            "outputTokens",
            "completion_tokens",
            "completionTokens",
        ],
    );
    let cache_read = first_u64(
        obj,
        &[
            "cache_read_input_tokens",
            "cacheReadInputTokens",
            "cached_tokens",
        ],
    );
    let cache_write = first_u64(
        obj,
        &["cache_creation_input_tokens", "cacheCreationInputTokens"],
    );
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        return None;
    }
    Some((
        TokenSnapshot {
            input: input.unwrap_or(0),
            output: output.unwrap_or(0),
            cache_read: cache_read.unwrap_or(0),
            cache_write: cache_write.unwrap_or(0),
        },
        cumulative,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_snapshots_1k_3k_5k_reconcile_to_5000_and_independent_calls_count_separately() {
        let lines = [
            r#"{"sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gpt-5","cumulativeUsage":{"inputTokens":1000,"outputTokens":0}}"#,
            r#"{"sessionId":"s1","timestamp":"2026-12-05T00:00:02Z","model":"gpt-5","cumulativeUsage":{"inputTokens":3000,"outputTokens":0}}"#,
            r#"{"sessionId":"s1","timestamp":"2026-12-05T00:00:03Z","model":"gpt-5","cumulativeUsage":{"inputTokens":5000,"outputTokens":0}}"#,
            r#"{"sessionId":"s1","timestamp":"2026-12-05T00:00:04Z","model":"gpt-5","cumulativeUsage":{"inputTokens":5000,"outputTokens":0}}"#,
            r#"{"callId":"c1","sessionId":"s2","timestamp":"2026-12-05T00:00:05Z","model":"gpt-5","usage":{"inputTokens":200,"outputTokens":50}}"#,
            r#"{"callId":"c2","sessionId":"s2","timestamp":"2026-12-05T00:00:05Z","model":"gpt-5","usage":{"inputTokens":200,"outputTokens":50}}"#,
            "bad-json",
            "",
        ];
        let mut c = CopilotCli::default();
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        let mut bad = 0;
        for l in lines {
            bad += c.read(l, &mut out);
        }
        assert_eq!(bad, 1);
        let s1_total: u64 = out
            .iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v["sessionId"] == "s1")
            .map(|v| v["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0))
            .sum();
        assert_eq!(
            s1_total, 5000,
            "1k->3k->5k must reconcile to 5,000, not 9,000"
        );
        let s2_count = out
            .iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v["sessionId"] == "s2")
            .count();
        assert_eq!(s2_count, 2, "distinct independent calls must both count");
    }

    #[test]
    fn duplicate_call_ids_total_usage_default_session_and_empty_usage_are_handled() {
        let lines = [
            r#"{"callId":"dup","usage":{"inputTokens":10}}"#,
            r#"{"callId":"dup","usage":{"inputTokens":30}}"#,
            r#"{"totalUsage":{"inputTokens":40,"outputTokens":5}}"#,
            r#"{"usage":{}}"#,
        ];
        let mut c = CopilotCli::default();
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        for l in lines {
            assert_eq!(c.read(l, &mut out), 0);
        }
        assert_eq!(out.len(), 2, "{out:?}");
        let v0: Value = serde_json::from_str(&out[0]).expect("json");
        assert_eq!(v0["sessionId"], json!("copilot-cli-session"));
        assert_eq!(v0["message"]["usage"]["input_tokens"], json!(30));
        let v1: Value = serde_json::from_str(&out[1]).expect("json");
        assert_eq!(v1["message"]["usage"]["input_tokens"], json!(40));
    }
}
