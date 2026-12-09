//! Read-only GitHub Copilot CLI JSONL transcript adapter.
//!
//! Rewrites Copilot CLI event logs into Claude-compatible assistant/tool
//! records for BigSister's detectors using order-independent two-pass
//! reconciliation:
//! - Per-call records are merged by `(session, call_id)` and emitted once.
//! - Turn-scoped cumulative snapshots reconcile to their high-water max and
//!   emit only the residual above per-call usage in that `(session, turn)`.
//! - Session-scoped cumulative snapshots reconcile to their high-water max and
//!   emit only the residual above all per-call + turn-residual usage in that
//!   session (preventing double-counting regardless of record ordering).
//! - Explicitly observed zero counters on cumulative-only scopes are preserved;
//!   absent counters remain omitted, unknown models stay `"unknown"` (unpriced),
//!   and prompts/text/tool arguments are never emitted.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, first_non_empty_str, parse_obj,
};

#[derive(Default)]
struct CumBucket {
    last_line: usize,
    model: String,
    timestamp: Value,
    high_water: TokenCounts,
    tools: Vec<Value>,
}

impl CumBucket {
    fn observe(
        &mut self,
        line_idx: usize,
        model: &str,
        ts: Value,
        snap: TokenCounts,
        tools: Vec<Value>,
    ) {
        self.last_line = line_idx;
        if self.model.is_empty() || (self.model == "unknown" && model != "unknown") {
            self.model = model.to_owned();
        }
        if !ts.is_null() {
            self.timestamp = ts;
        }
        max_opt(&mut self.high_water.input, snap.input);
        max_opt(&mut self.high_water.output, snap.output);
        max_opt(&mut self.high_water.cache_read, snap.cache_read);
        max_opt(&mut self.high_water.cache_write, snap.cache_write);
        crate::cursor::merge_tool_uses(&mut self.tools, tools);
    }
}

fn max_opt(dst: &mut Option<u64>, src: Option<u64>) {
    if let Some(v) = src {
        *dst = Some(dst.map_or(v, |cur| cur.max(v)));
    }
}

fn sub_counts(hw: TokenCounts, covered: TokenCounts, allow_zero: bool) -> Option<TokenCounts> {
    let mut grew = false;
    let delta = TokenCounts {
        input: sub_opt(hw.input, covered.input, &mut grew),
        output: sub_opt(hw.output, covered.output, &mut grew),
        cache_read: sub_opt(hw.cache_read, covered.cache_read, &mut grew),
        cache_write: sub_opt(hw.cache_write, covered.cache_write, &mut grew),
    };
    (grew || (allow_zero && !hw.is_empty())).then_some(delta)
}

fn sub_opt(hw: Option<u64>, cov: Option<u64>, grew: &mut bool) -> Option<u64> {
    let v = hw?;
    let c = cov.unwrap_or(0);
    if v > c {
        *grew = true;
        Some(v - c)
    } else {
        Some(0)
    }
}

/// Two-pass Copilot CLI JSONL rewriter with order-independent reconciliation.
pub struct CopilotCli {
    indexed: usize,
    read: usize,
    max_keys: usize,
    /// Merged per-call records keyed by `(session, call_id_or_line)`.
    per_call: HashMap<(String, String), (Option<String>, MergedRecord)>,
    /// Turn-scoped cumulative high-water buckets keyed by `(session, turn_id)`.
    turn_cum: HashMap<(String, String), CumBucket>,
    /// Session-scoped cumulative high-water buckets keyed by `session`.
    session_cum: HashMap<String, CumBucket>,
}

impl Default for CopilotCli {
    fn default() -> Self {
        Self {
            indexed: 0,
            read: 0,
            max_keys: MAX_TRACKED_KEYS,
            per_call: HashMap::new(),
            turn_cum: HashMap::new(),
            session_cum: HashMap::new(),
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
        let session = extract_session(&v).to_owned();
        let turn = extract_turn(&v).map(str::to_owned);
        let model = extract_model(&v);
        let ts = extract_timestamp(&v);
        let tools = extract_tool_uses(&v, n, "copilot");
        if let Some((snap, true)) = extract_usage_snapshot(&v) {
            if let Some(t) = turn {
                let key = (session, t);
                if self.turn_cum.contains_key(&key) || self.turn_cum.len() < self.max_keys {
                    self.turn_cum
                        .entry(key)
                        .or_default()
                        .observe(n, model, ts, snap, tools);
                }
            } else if self.session_cum.contains_key(&session)
                || self.session_cum.len() < self.max_keys
            {
                self.session_cum
                    .entry(session)
                    .or_default()
                    .observe(n, model, ts, snap, tools);
            }
            return;
        }
        let id = extract_call_id(&v)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("copilot-cli-{n}"));
        let key = (session, id);
        if !self.per_call.contains_key(&key) && self.per_call.len() >= self.max_keys {
            return;
        }
        let usage = extract_usage_snapshot(&v).map(|(c, _)| c);
        let entry = self
            .per_call
            .entry(key)
            .or_insert_with(|| (turn.clone(), MergedRecord::default()));
        if entry.0.is_none() {
            entry.0 = turn;
        }
        entry.1.update(n, model, ts, usage, tools);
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
        let session = extract_session(&v);
        if extract_usage_snapshot(&v).is_some_and(|(_, is_cum)| is_cum) {
            self.emit_cumulative(&v, n, session, out);
            return 0;
        }
        let id = extract_call_id(&v)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("copilot-cli-{n}"));
        let key = (session.to_owned(), id.clone());
        if let Some((_, rec)) = self.per_call.get(&key) {
            if rec.last_line == n {
                let mut cloned = MergedRecord::default();
                cloned.update(
                    n,
                    &rec.model,
                    rec.timestamp.clone(),
                    Some(rec.usage),
                    rec.tool_uses.clone(),
                );
                cloned.emit(id, session, out);
            }
            return 0;
        }
        let mut single = MergedRecord::default();
        let usage = extract_usage_snapshot(&v).map(|(c, _)| c);
        single.update(
            n,
            extract_model(&v),
            extract_timestamp(&v),
            usage,
            extract_tool_uses(&v, n, "copilot"),
        );
        single.emit(id, session, out);
        0
    }

    fn emit_cumulative(&mut self, v: &Value, n: usize, session: &str, out: &mut Vec<String>) {
        if let Some(turn) = extract_turn(v) {
            let key = (session.to_owned(), turn.to_owned());
            if self.turn_cum.get(&key).is_some_and(|b| b.last_line == n) {
                let covered = self.per_call_sum_for(session, Some(turn));
                let b = self.turn_cum.get(&key).expect("checked");
                let delta = sub_counts(b.high_water, covered, covered.is_empty());
                emit_bucket(
                    b,
                    n,
                    format!("copilot-turn-{turn}-{n}"),
                    session,
                    delta,
                    out,
                );
            }
            return;
        }
        if self
            .session_cum
            .get(session)
            .is_some_and(|b| b.last_line == n)
        {
            let covered = self.session_covered_total(session);
            let b = self.session_cum.get(session).expect("checked");
            let delta = sub_counts(b.high_water, covered, covered.is_empty());
            emit_bucket(b, n, format!("copilot-session-{n}"), session, delta, out);
        }
    }

    fn per_call_sum_for(&self, session: &str, turn: Option<&str>) -> TokenCounts {
        let mut total = TokenCounts::default();
        for ((s, _), (t, rec)) in &self.per_call {
            if s == session && (turn.is_none() || t.as_deref() == turn) {
                total.saturating_add_assign(rec.usage);
            }
        }
        total
    }

    fn session_covered_total(&self, session: &str) -> TokenCounts {
        let mut total = self.per_call_sum_for(session, None);
        for ((s, turn), b) in &self.turn_cum {
            if s == session {
                let turn_pc = self.per_call_sum_for(session, Some(turn));
                if let Some(excess) = sub_counts(b.high_water, turn_pc, false) {
                    total.saturating_add_assign(excess);
                }
            }
        }
        total
    }
}

fn emit_bucket(
    b: &CumBucket,
    n: usize,
    id: String,
    session: &str,
    delta: Option<TokenCounts>,
    out: &mut Vec<String>,
) {
    if delta.is_none() && b.tools.is_empty() {
        return;
    }
    let mut rec = MergedRecord::default();
    rec.update(n, &b.model, b.timestamp.clone(), delta, b.tools.clone());
    rec.emit(id, session, out);
}

fn extract_turn(v: &Value) -> Option<&str> {
    first_non_empty_str(v, &["turnId", "turn_id"])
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
    fn order_independent_mixed_mode_turn_session_overlap_and_non_monotonic_reconcile() {
        let lines = [
            // Cumulative BEFORE per-call in s1: 300 cum + (100 + 200 per-call) = 300 (NOT 600).
            r#"{"sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gpt-5","cumulativeUsage":{"inputTokens":300,"outputTokens":0}}"#,
            r#"{"callId":"c1","sessionId":"s1","timestamp":"2026-12-05T00:00:02Z","model":"gpt-5","usage":{"inputTokens":100,"outputTokens":0}}"#,
            r#"{"callId":"c2","sessionId":"s1","timestamp":"2026-12-05T00:00:03Z","model":"gpt-5","usage":{"inputTokens":200,"outputTokens":0}}"#,
            // Turn + session overlap in s2: per-call 100 + turn cum 150 + session cum 200 = 200.
            r#"{"callId":"tc1","sessionId":"s2","turnId":"t1","usage":{"inputTokens":100}}"#,
            r#"{"sessionId":"s2","turnId":"t1","totalUsage":{"inputTokens":150}}"#,
            r#"{"sessionId":"s2","cumulativeUsage":{"inputTokens":200}}"#,
            // Non-monotonic same callId in s3: 1k -> 5k -> 3k = 5,000.
            r#"{"callId":"r1","sessionId":"s3","cumulativeUsage":{"inputTokens":1000}}"#,
            r#"{"callId":"r1","sessionId":"s3","cumulativeUsage":{"inputTokens":5000}}"#,
            r#"{"callId":"r1","sessionId":"s3","cumulativeUsage":{"inputTokens":3000}}"#,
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
        assert_eq!(sum_input(&out, "s1"), 300);
        assert_eq!(sum_input(&out, "s2"), 200);
        assert_eq!(sum_input(&out, "s3"), 5000);
    }

    #[test]
    fn explicit_zero_cumulative_nested_payload_dedup_and_max_keys_cap_work() {
        let lines = [
            r#"{"sessionId":"z","cumulativeUsage":{"inputTokens":0,"outputTokens":0}}"#,
            r#"{"callId":"dup","usage":{"inputTokens":10}}"#,
            r#"{"callId":"dup","turnId":"t9","status":"finished"}"#,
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
        let z = out
            .iter()
            .find(|s| s.contains("\"sessionId\":\"z\""))
            .expect("zero record emitted");
        let zv: Value = serde_json::from_str(z).expect("json");
        assert_eq!(zv["message"]["usage"]["input_tokens"], json!(0));
        assert_eq!(sum_input(&out, "copilot-cli-session"), 25);

        let mut capped = CopilotCli::with_max_keys(1);
        let cap_lines = [
            r#"{"sessionId":"a","callId":"c1","usage":{"inputTokens":5}}"#,
            r#"{"sessionId":"a","callId":"c2","usage":{"inputTokens":6}}"#,
        ];
        for l in cap_lines {
            capped.index(l);
        }
        let mut cap_out = Vec::new();
        for l in cap_lines {
            assert_eq!(capped.read(l, &mut cap_out), 0);
        }
        assert_eq!(cap_out.len(), 2);
    }
}
