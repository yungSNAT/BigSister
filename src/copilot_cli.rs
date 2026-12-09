//! Read-only GitHub Copilot CLI JSONL transcript adapter.
//!
//! Rewrites Copilot CLI event logs into Claude-compatible assistant/tool
//! records for BigSister's detectors. Reconciles cumulative snapshots
//! (`1k -> 3k -> 5k = 5,000`, `1k -> 5k -> 3k = 5,000`) per explicit scope
//! (turn or session), deduplicates per-call records by `(session, call_id)`
//! via field merging without suppressing cumulative high-water observations,
//! reconciles mixed per-call + cumulative records in the same session to avoid
//! double-counting, emits only observed token counters, keeps unknown models as
//! `"unknown"` (unpriced), and never emits prompts, text or tool arguments.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, first_non_empty_str, parse_obj,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum CumScope {
    Session(String),
    Turn(String, String),
}

/// Two-pass Copilot CLI JSONL rewriter with scope-aware snapshot reconciliation.
pub struct CopilotCli {
    indexed: usize,
    read: usize,
    max_keys: usize,
    /// Session-scoped merged state for non-cumulative per-call records.
    per_call: HashMap<(String, String), MergedRecord>,
    /// Presence-aware high-water marks per cumulative scope.
    high_water: HashMap<CumScope, TokenCounts>,
}

impl Default for CopilotCli {
    fn default() -> Self {
        Self {
            indexed: 0,
            read: 0,
            max_keys: MAX_TRACKED_KEYS,
            per_call: HashMap::new(),
            high_water: HashMap::new(),
        }
    }
}

impl CopilotCli {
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
        if select_usage_object(&v).is_some_and(|(_, is_cum)| is_cum) {
            return;
        }
        let Some(call_id) = extract_call_id(&v) else {
            return;
        };
        let key = (extract_session(&v).to_owned(), call_id.to_owned());
        if !self.per_call.contains_key(&key) && self.per_call.len() >= self.max_keys {
            return;
        }
        let rec = self.per_call.entry(key).or_default();
        let usage = extract_usage_snapshot(&v).map(|(c, _)| c);
        rec.update(
            n,
            extract_model(&v),
            extract_timestamp(&v),
            usage,
            extract_tool_uses(&v, n, "copilot"),
        );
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
        if let Some((snap, true)) = extract_usage_snapshot(&v) {
            self.emit_cumulative(&v, n, snap, out);
            return 0;
        }
        self.emit_per_call(&v, n, out);
        0
    }

    fn emit_cumulative(
        &mut self,
        v: &Value,
        line_idx: usize,
        snap: TokenCounts,
        out: &mut Vec<String>,
    ) {
        let session = extract_session(v);
        let scope = extract_scope(v, session);
        let delta = self.advance_high_water(scope, snap);
        let tools = extract_tool_uses(v, line_idx, "copilot");
        if delta.is_none() && tools.is_empty() {
            return;
        }
        let mut rec = MergedRecord::default();
        rec.update(
            line_idx,
            extract_model(v),
            extract_timestamp(v),
            delta,
            tools,
        );
        rec.emit(format!("copilot-cli-cum-{line_idx}"), session, out);
    }

    fn emit_per_call(&mut self, v: &Value, line_idx: usize, out: &mut Vec<String>) {
        let session = extract_session(v);
        if let Some(call_id) = extract_call_id(v) {
            let key = (session.to_owned(), call_id.to_owned());
            if let Some(rec) = self.per_call.get(&key) {
                if rec.last_line != line_idx {
                    return;
                }
                if let Some(done) = self.per_call.remove(&key) {
                    self.record_per_call_in_session(session, done.usage);
                    done.emit(call_id.to_owned(), session, out);
                }
                return;
            }
        }
        let usage = extract_usage_snapshot(v).map(|(c, _)| c);
        if let Some(u) = usage {
            self.record_per_call_in_session(session, u);
        }
        let mut single = MergedRecord::default();
        single.update(
            line_idx,
            extract_model(v),
            extract_timestamp(v),
            usage,
            extract_tool_uses(v, line_idx, "copilot"),
        );
        single.emit(format!("copilot-cli-{line_idx}"), session, out);
    }

    fn record_per_call_in_session(&mut self, session: &str, usage: TokenCounts) {
        if usage.is_empty() {
            return;
        }
        let scope = CumScope::Session(session.to_owned());
        if !self.high_water.contains_key(&scope) && self.high_water.len() >= self.max_keys {
            return;
        }
        self.high_water
            .entry(scope)
            .or_default()
            .saturating_add_assign(usage);
    }

    fn advance_high_water(&mut self, scope: CumScope, snap: TokenCounts) -> Option<TokenCounts> {
        if !self.high_water.contains_key(&scope) && self.high_water.len() >= self.max_keys {
            return Some(snap);
        }
        let hw = self.high_water.entry(scope).or_default();
        let mut grew = false;
        let delta = TokenCounts {
            input: advance_counter(&mut hw.input, snap.input, &mut grew),
            output: advance_counter(&mut hw.output, snap.output, &mut grew),
            cache_read: advance_counter(&mut hw.cache_read, snap.cache_read, &mut grew),
            cache_write: advance_counter(&mut hw.cache_write, snap.cache_write, &mut grew),
        };
        grew.then_some(delta)
    }
}

fn advance_counter(hw: &mut Option<u64>, obs: Option<u64>, grew: &mut bool) -> Option<u64> {
    let val = obs?;
    let prev = hw.unwrap_or(0);
    if val > prev {
        *hw = Some(val);
        *grew = true;
        Some(val - prev)
    } else {
        if hw.is_none() {
            *hw = Some(val);
        }
        Some(0)
    }
}

fn extract_scope(v: &Value, session: &str) -> CumScope {
    if let Some(turn) = first_non_empty_str(v, &["turnId", "turn_id"]) {
        CumScope::Turn(session.to_owned(), turn.to_owned())
    } else {
        CumScope::Session(session.to_owned())
    }
}

fn extract_call_id(v: &Value) -> Option<&str> {
    first_non_empty_str(v, &["callId", "requestId", "messageId", "id"])
}

fn extract_session(v: &Value) -> &str {
    first_non_empty_str(v, &["sessionId", "session_id", "conversationId"])
        .unwrap_or("copilot-cli-session")
}

fn select_usage_object(v: &Value) -> Option<(&Map<String, Value>, bool)> {
    let is_cum_flag = v
        .get("usageMode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.eq_ignore_ascii_case("cumulative"))
        || v.get("cumulative")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let candidates = [
        (v.get("cumulativeUsage"), true),
        (v.get("totalUsage"), true),
        (v.get("data").and_then(|d| d.get("cumulativeUsage")), true),
        (v.get("data").and_then(|d| d.get("totalUsage")), true),
        (v.get("usage"), is_cum_flag),
        (v.get("data").and_then(|d| d.get("usage")), is_cum_flag),
    ];
    for (cand, is_cum) in candidates {
        if let Some(obj) = cand.and_then(Value::as_object)
            && extract_counts_from_obj(obj).is_some()
        {
            return Some((obj, is_cum));
        }
    }
    None
}

fn extract_usage_snapshot(v: &Value) -> Option<(TokenCounts, bool)> {
    let (obj, cumulative) = select_usage_object(v)?;
    let counts = extract_counts_from_obj(obj)?;
    Some((counts, cumulative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sum_input(out: &[String], session: &str) -> u64 {
        out.iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v["sessionId"] == session)
            .map(|v| v["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0))
            .sum()
    }

    #[test]
    fn cumulative_snapshots_reconcile_non_monotonic_same_id_and_mixed_per_call() {
        let lines = [
            r#"{"callId":"r1","sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gpt-5","cumulativeUsage":{"inputTokens":1000}}"#,
            r#"{"callId":"r1","sessionId":"s1","timestamp":"2026-12-05T00:00:02Z","model":"gpt-5","cumulativeUsage":{"inputTokens":5000}}"#,
            r#"{"callId":"r1","sessionId":"s1","timestamp":"2026-12-05T00:00:03Z","model":"gpt-5","cumulativeUsage":{"inputTokens":3000}}"#,
            r#"{"callId":"c1","sessionId":"s2","timestamp":"2026-12-05T00:00:04Z","model":"gpt-5","usage":{"inputTokens":100}}"#,
            r#"{"callId":"c2","sessionId":"s2","timestamp":"2026-12-05T00:00:05Z","model":"gpt-5","usage":{"inputTokens":200}}"#,
            r#"{"sessionId":"s2","timestamp":"2026-12-05T00:00:06Z","model":"gpt-5","cumulativeUsage":{"inputTokens":300}}"#,
            r#"{"sessionId":"s2","timestamp":"2026-12-05T00:00:07Z","model":"gpt-5","cumulativeUsage":{"inputTokens":450}}"#,
            "bad-json",
            "",
        ];
        let mut c = CopilotCli::default();
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        let bad: u64 = lines.iter().map(|l| c.read(l, &mut out)).sum();
        assert_eq!(bad, 1);
        assert_eq!(sum_input(&out, "s1"), 5000);
        assert_eq!(sum_input(&out, "s2"), 450);
    }

    #[test]
    fn turn_scopes_per_call_dedup_nested_payload_and_absent_counters_work() {
        let lines = [
            r#"{"sessionId":"s3","turnId":"t1","totalUsage":{"inputTokens":40}}"#,
            r#"{"sessionId":"s3","turnId":"t2","totalUsage":{"inputTokens":60}}"#,
            r#"{"callId":"dup","usage":{"inputTokens":10}}"#,
            r#"{"callId":"dup","status":"finished"}"#,
            r#"{"data":{"usage":{"inputTokens":15}}}"#,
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
        assert_eq!(sum_input(&out, "s3"), 100);
        assert_eq!(sum_input(&out, "copilot-cli-session"), 25);
        let first: Value = serde_json::from_str(&out[0]).expect("json");
        assert_eq!(first["message"]["usage"]["input_tokens"], json!(40));
        assert!(first["message"]["usage"].get("output_tokens").is_none());
    }

    #[test]
    fn max_keys_cap_and_tool_only_per_call_records_stay_bounded() {
        let lines = [
            r#"{"sessionId":"a","callId":"c1","toolCalls":[{"name":"Read"}]}"#,
            r#"{"sessionId":"a","callId":"c2","usage":{"inputTokens":12}}"#,
            r#"{"sessionId":"b","callId":"c3","usage":{"inputTokens":8}}"#,
            r#"{"sessionId":"c","cumulativeUsage":{"inputTokens":20}}"#,
        ];
        let mut c = CopilotCli::with_max_keys(1);
        for l in lines {
            c.index(l);
        }
        let mut out = Vec::new();
        for l in lines {
            assert_eq!(c.read(l, &mut out), 0);
        }
        assert_eq!(out.len(), 4);
    }
}
