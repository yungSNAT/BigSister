//! Read-only Cursor project transcript adapter (`~/.cursor/projects`).
//!
//! Rewrites Cursor JSONL session records into Claude-compatible assistant/tool
//! records for BigSister's detectors. Reconciles duplicate message IDs within a
//! session by merging observed fields (preserving prior usage, model and tool
//! calls across partial or metadata-only updates), keeps unknown models as
//! `"unknown"` (unpriced), emits only observed token counters (never fabricating
//! zeros for absent counters), and never emits message text, prompts or tool
//! arguments/outputs.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::detectors::startup::SUM_OF_CALLS;

pub(crate) const MAX_TRACKED_KEYS: usize = 65_536;

/// Presence-aware token counters (absent counters remain `None`, never `0`).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TokenCounts {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
}

impl TokenCounts {
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
    }

    pub fn merge_latest(&mut self, next: Self) {
        if next.input.is_some() {
            self.input = next.input;
        }
        if next.output.is_some() {
            self.output = next.output;
        }
        if next.cache_read.is_some() {
            self.cache_read = next.cache_read;
        }
        if next.cache_write.is_some() {
            self.cache_write = next.cache_write;
        }
    }

    pub fn saturating_add_assign(&mut self, other: Self) {
        add_opt(&mut self.input, other.input);
        add_opt(&mut self.output, other.output);
        add_opt(&mut self.cache_read, other.cache_read);
        add_opt(&mut self.cache_write, other.cache_write);
    }

    pub fn to_usage_json(self) -> Option<Value> {
        if self.is_empty() {
            return None;
        }
        let mut map = Map::new();
        insert_opt(&mut map, "input_tokens", self.input);
        insert_opt(&mut map, "output_tokens", self.output);
        // `detectors::cache::read_usage` requires both cache fields on every emitted
        // usage object (matching `otlp.rs` and `cline.rs`); `input_tokens` and
        // `output_tokens` are emitted only when actually observed.
        map.insert(
            "cache_read_input_tokens".to_owned(),
            json!(self.cache_read.unwrap_or(0)),
        );
        map.insert(
            "cache_creation_input_tokens".to_owned(),
            json!(self.cache_write.unwrap_or(0)),
        );
        Some(Value::Object(map))
    }
}

fn add_opt(dst: &mut Option<u64>, src: Option<u64>) {
    if let Some(v) = src {
        *dst = Some(dst.unwrap_or(0).saturating_add(v));
    }
}

fn insert_opt(map: &mut Map<String, Value>, key: &str, val: Option<u64>) {
    if let Some(v) = val {
        map.insert(key.to_owned(), json!(v));
    }
}

#[derive(Default, Clone)]
pub(crate) struct MergedRecord {
    pub last_line: usize,
    pub model: String,
    pub timestamp: Value,
    pub usage: TokenCounts,
    /// Whether `usage` may sum several model calls.
    pub sum_of_calls: bool,
    pub tool_uses: Vec<Value>,
}

impl MergedRecord {
    pub fn update(
        &mut self,
        line_idx: usize,
        model: &str,
        ts: Value,
        usage: Option<TokenCounts>,
        tools: Vec<Value>,
    ) {
        self.last_line = line_idx;
        if self.model.is_empty() || (self.model == "unknown" && model != "unknown") {
            self.model = model.to_owned();
        }
        if !ts.is_null() {
            self.timestamp = ts;
        }
        if let Some(u) = usage {
            self.usage.merge_latest(u);
        }
        merge_tool_uses(&mut self.tool_uses, tools);
    }

    pub fn emit(self, id: String, session: &str, out: &mut Vec<String>) {
        let mut usage = self.usage.to_usage_json();
        if self.sum_of_calls
            && let Some(usage) = &mut usage
        {
            usage[SUM_OF_CALLS] = json!(true);
        }
        if usage.is_none() && self.tool_uses.is_empty() {
            return;
        }
        let scoped_id = format!("{}:{session}:{id}", session.len());
        let ts = serde_json::to_string(&self.timestamp).expect("timestamp json");
        let sess = serde_json::to_string(session).expect("session json");
        let model = serde_json::to_string(&self.model).expect("model json");
        let id_json = serde_json::to_string(&scoped_id).expect("id json");
        let content = serde_json::to_string(&self.tool_uses).expect("content json");
        let usage_part = usage.map_or_else(String::new, |u| format!(",\"usage\":{u}"));
        // Keep `"model"` first inside `"message"`: `scan::feed::claude_model_name` reads it unparsed.
        out.push(format!(
            "{{\"type\":\"assistant\",\"timestamp\":{ts},\"sessionId\":{sess},\"message\":{{\"model\":{model},\"id\":{id_json},\"content\":{content}{usage_part}}}}}"
        ));
    }
}

/// Two-pass Cursor JSONL rewriter.
pub struct Cursor {
    indexed: usize,
    read: usize,
    max_keys: usize,
    /// Session-scoped merged state per canonical message ID.
    merged: HashMap<(String, String), MergedRecord>,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            indexed: 0,
            read: 0,
            max_keys: MAX_TRACKED_KEYS,
            merged: HashMap::new(),
        }
    }
}

impl Cursor {
    #[cfg(test)]
    fn with_max_keys(max_keys: usize) -> Self {
        Self {
            max_keys,
            ..Self::default()
        }
    }

    /// Notes the file's next line in the first pass.
    pub fn index(&mut self, line: &str) {
        let n = self.indexed;
        self.indexed += 1;
        let Some(v) = parse_obj(line) else {
            return;
        };
        let Some(id) = extract_id(&v) else {
            return;
        };
        let key = (extract_session(&v).to_owned(), id.to_owned());
        if !self.merged.contains_key(&key) && self.merged.len() >= self.max_keys {
            return;
        }
        let rec = self.merged.entry(key).or_default();
        rec.update(
            n,
            extract_model(&v),
            extract_timestamp(&v),
            extract_usage(&v),
            extract_tool_uses(&v, n, "cursor"),
        );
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
        let session = extract_session(&v);
        if let Some(id) = extract_id(&v) {
            let key = (session.to_owned(), id.to_owned());
            if let Some(rec) = self.merged.get(&key) {
                if rec.last_line != n {
                    return 0;
                }
                if let Some(done) = self.merged.remove(&key) {
                    done.emit(id.to_owned(), session, out);
                }
                return 0;
            }
        }
        let mut single = MergedRecord::default();
        single.update(
            n,
            extract_model(&v),
            extract_timestamp(&v),
            extract_usage(&v),
            extract_tool_uses(&v, n, "cursor"),
        );
        single.emit(format!("cursor-msg-{n}"), session, out);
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
    if let Some(s) = first_non_empty_str(v, &["messageId", "message_id"]) {
        return Some(s);
    }
    if let Some(s) = v
        .get("message")
        .and_then(|m| first_non_empty_str(m, &["id", "messageId"]))
    {
        return Some(s);
    }
    first_non_empty_str(v, &["turnId", "callId", "requestId", "id"])
}

pub(crate) fn first_non_empty_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| {
        v.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    })
}

pub(crate) fn normalize_epoch_i64(i: i64) -> Option<String> {
    let parsed = if i.unsigned_abs() >= 100_000_000_000 {
        jiff::Timestamp::from_millisecond(i)
    } else {
        jiff::Timestamp::from_second(i)
    };
    parsed.ok().map(|t| t.to_string())
}

pub(crate) fn extract_timestamp(v: &Value) -> Value {
    for key in ["timestamp", "createdAt", "created_at", "ts"] {
        let Some(ts) = v.get(key) else { continue };
        if let Some(s) = ts.as_str().map(str::trim)
            && s.len() <= 64
            && s.parse::<jiff::Timestamp>().is_ok()
        {
            return Value::String(s.to_owned());
        }
        if let Some(i) = ts.as_i64()
            && let Some(rfc) = normalize_epoch_i64(i)
        {
            return Value::String(rfc);
        }
    }
    Value::Null
}

pub(crate) fn extract_model(v: &Value) -> &str {
    for candidate in [
        v.get("model"),
        v.get("modelId"),
        v.get("message").and_then(|m| m.get("model")),
        v.get("data").and_then(|d| d.get("model")),
    ] {
        if let Some(s) = candidate
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        {
            return s;
        }
    }
    "unknown"
}

fn extract_session(v: &Value) -> &str {
    first_non_empty_str(
        v,
        &["sessionId", "session_id", "conversationId", "composerId"],
    )
    .unwrap_or("cursor-session")
}

pub(crate) fn extract_counts_from_obj(u: &Map<String, Value>) -> Option<TokenCounts> {
    let counts = TokenCounts {
        input: first_u64(
            u,
            &[
                "input_tokens",
                "inputTokens",
                "prompt_tokens",
                "promptTokens",
            ],
        ),
        output: first_u64(
            u,
            &[
                "output_tokens",
                "outputTokens",
                "completion_tokens",
                "completionTokens",
            ],
        ),
        cache_read: first_u64(
            u,
            &[
                "cache_read_input_tokens",
                "cacheReadInputTokens",
                "cache_read_tokens",
                "cacheReadTokens",
                "cached_tokens",
                "cachedTokens",
            ],
        ),
        cache_write: first_u64(
            u,
            &[
                "cache_creation_input_tokens",
                "cacheCreationInputTokens",
                "cache_write_tokens",
                "cacheWriteTokens",
            ],
        ),
    };
    (!counts.is_empty()).then_some(counts)
}

fn extract_usage(v: &Value) -> Option<TokenCounts> {
    let candidates = [
        v.get("usage"),
        v.get("tokenUsage"),
        v.get("message").and_then(|m| m.get("usage")),
        v.get("data").and_then(|d| d.get("usage")),
    ];
    candidates
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .find_map(extract_counts_from_obj)
}

pub(crate) fn first_u64(map: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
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
            let name = first_non_empty_str(c, &["name", "tool"])?;
            let id = first_non_empty_str(c, &["id"])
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

pub(crate) fn merge_tool_uses(dst: &mut Vec<Value>, incoming: Vec<Value>) {
    for item in incoming {
        let id = item.get("id").and_then(Value::as_str);
        if !dst
            .iter()
            .any(|e| e.get("id").and_then(Value::as_str) == id)
        {
            dst.push(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_merges_partial_updates_omits_absent_counters_and_scopes_by_session() {
        let lines = [
            r#"{"sessionId":"s1","id":"ev1","messageId":"m1","timestamp":"2026-12-05T00:00:01Z","model":"claude-sonnet-4","usage":{"inputTokens":100},"toolCalls":[{"id":"tc1","name":"Read"}]}"#,
            r#"{"sessionId":"s1","id":"ev2","messageId":"m1","timestamp":"NOT_A_TIMESTAMP_SECRET","status":"done"}"#,
            r#"{"sessionId":"s2","messageId":"","id":"m1","timestamp":1733356803,"usage":{},"message":{"usage":{"inputTokens":50}}}"#,
            r#"{"id":"m3","timestamp":{"secret":"DO_NOT_LEAK"},"usage":{}}"#,
            "not-json",
            "",
        ];
        let mut c = Cursor::default();
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        let bad: u64 = lines.iter().map(|l| c.read(l, &mut out)).sum();
        assert_eq!(bad, 1);
        assert_eq!(out.len(), 2, "{out:?}");
        let v0: Value = serde_json::from_str(&out[0]).expect("json");
        assert_eq!(v0["timestamp"], json!("2026-12-05T00:00:01Z"));
        assert_eq!(v0["message"]["id"], json!("2:s1:m1"));
        assert_eq!(v0["message"]["usage"]["input_tokens"], json!(100));
        assert!(v0["message"]["usage"].get("output_tokens").is_none());
        assert_eq!(v0["message"]["content"][0]["name"], json!("Read"));
        let v1: Value = serde_json::from_str(&out[1]).expect("json");
        assert_eq!(v1["sessionId"], json!("s2"));
        assert_eq!(v1["timestamp"], json!("2024-12-05T00:00:03Z"));
        assert_eq!(v1["message"]["usage"]["input_tokens"], json!(50));
        assert!(v1["message"]["usage"].get("output_tokens").is_none());
        assert_eq!(v1["message"]["model"], json!("unknown"));
    }

    #[test]
    fn cursor_handles_nested_message_id_fallback_and_unidentified_lines() {
        let lines = [
            r#"{"sessionId":"sess-1","message":{"id":"nested-1","model":"gpt-5","usage":{"inputTokens":25,"outputTokens":5,"cacheReadInputTokens":4,"cacheCreationInputTokens":2}}}"#,
            r#"{"usage":{"inputTokens":10}}"#,
            r#"{"toolCalls":[{"name":"Read"}]}"#,
        ];
        let mut c = Cursor::with_max_keys(1);
        for l in lines {
            c.index(l);
        }
        c.index(r#"{"id":"over-cap","usage":{"inputTokens":7}}"#);
        let mut out = Vec::new();
        for l in lines {
            assert_eq!(c.read(l, &mut out), 0);
        }
        assert_eq!(
            c.read(r#"{"id":"over-cap","usage":{"inputTokens":7}}"#, &mut out),
            0
        );
        assert_eq!(out.len(), 4);
        let v0: Value = serde_json::from_str(&out[0]).expect("json");
        assert_eq!(v0["message"]["id"], json!("6:sess-1:nested-1"));
        assert!(v0["timestamp"].is_null());
        let v1: Value = serde_json::from_str(&out[1]).expect("json");
        assert_eq!(v1["message"]["id"], json!("14:cursor-session:cursor-msg-1"));
        assert_eq!(v1["message"]["usage"]["input_tokens"], json!(10));
        assert!(v1["message"]["usage"].get("output_tokens").is_none());
        assert!(extract_timestamp(&json!({"timestamp": i64::MAX})).is_null());
        assert!(extract_timestamp(&json!({"timestamp": i64::MIN})).is_null());
    }
}
