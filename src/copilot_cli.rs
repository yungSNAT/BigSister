//! Read-only GitHub Copilot CLI JSONL transcript adapter.
//!
//! Rewrites Copilot CLI event logs into Claude-compatible assistant/tool
//! records for BigSister's detectors using O(N) order-independent two-pass
//! reconciliation:
//! - Genuine call IDs and synthetic line IDs live in disjoint namespaces.
//! - Call-to-turn associations are preserved across both per-call and
//!   cumulative records regardless of ordering.
//! - Per-turn and per-session aggregates are precomputed once before emission
//!   (O(N) total) and include overflowed per-call usage when `max_keys` is hit.
//! - Turn cumulative snapshots emit only the residual above per-call usage in
//!   that `(session, turn)`; session cumulative snapshots emit only the
//!   residual above all per-call + turn-residual usage in that session.
//! - Explicitly observed zero counters on cumulative-only scopes are preserved;
//!   absent counters remain omitted, unknown models stay `"unknown"` (unpriced),
//!   and prompts/text/tool arguments are never emitted.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, first_non_empty_str, parse_obj,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum CallKey {
    Explicit(String),
    Line(usize),
}

impl CallKey {
    fn emitted_id(&self) -> String {
        match self {
            Self::Explicit(id) => format!("id:{id}"),
            Self::Line(n) => format!("line:{n}"),
        }
    }
}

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

#[derive(Default)]
struct Aggregates {
    per_call_by_turn: HashMap<(String, String), TokenCounts>,
    session_covered: HashMap<String, TokenCounts>,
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

/// Two-pass Copilot CLI JSONL rewriter with O(N) order-independent reconciliation.
pub struct CopilotCli {
    indexed: usize,
    read: usize,
    max_keys: usize,
    per_call: HashMap<(String, CallKey), (Option<String>, MergedRecord)>,
    call_turn: HashMap<(String, String), String>,
    overflow_session_pc: HashMap<String, TokenCounts>,
    overflow_turn_pc: HashMap<(String, String), TokenCounts>,
    turn_cum: HashMap<(String, String), CumBucket>,
    session_cum: HashMap<String, CumBucket>,
    aggregates: Option<Aggregates>,
}

impl Default for CopilotCli {
    fn default() -> Self {
        Self {
            indexed: 0,
            read: 0,
            max_keys: MAX_TRACKED_KEYS,
            per_call: HashMap::new(),
            call_turn: HashMap::new(),
            overflow_session_pc: HashMap::new(),
            overflow_turn_pc: HashMap::new(),
            turn_cum: HashMap::new(),
            session_cum: HashMap::new(),
            aggregates: None,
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
        let explicit_id = extract_call_id(&v).map(str::to_owned);
        if let (Some(cid), Some(t)) = (&explicit_id, &turn) {
            let ck = (session.clone(), cid.clone());
            if self.call_turn.contains_key(&ck) || self.call_turn.len() < self.max_keys {
                self.call_turn.entry(ck).or_insert_with(|| t.clone());
            }
        }
        let model = extract_model(&v);
        let ts = extract_timestamp(&v);
        let tools = extract_tool_uses(&v, n, "copilot");
        if let Some((snap, true)) = extract_usage_snapshot(&v) {
            self.index_cumulative(n, session, turn, model, ts, snap, tools);
            return;
        }
        self.index_per_call(n, session, turn, explicit_id, model, ts, &v, tools);
    }

    #[allow(clippy::too_many_arguments)]
    fn index_cumulative(
        &mut self,
        n: usize,
        session: String,
        turn: Option<String>,
        model: &str,
        ts: Value,
        snap: TokenCounts,
        tools: Vec<Value>,
    ) {
        if let Some(t) = turn {
            let key = (session, t);
            if self.turn_cum.contains_key(&key) || self.turn_cum.len() < self.max_keys {
                self.turn_cum
                    .entry(key)
                    .or_default()
                    .observe(n, model, ts, snap, tools);
            }
        } else if self.session_cum.contains_key(&session) || self.session_cum.len() < self.max_keys
        {
            self.session_cum
                .entry(session)
                .or_default()
                .observe(n, model, ts, snap, tools);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn index_per_call(
        &mut self,
        n: usize,
        session: String,
        turn: Option<String>,
        explicit_id: Option<String>,
        model: &str,
        ts: Value,
        v: &Value,
        tools: Vec<Value>,
    ) {
        let usage = extract_usage_snapshot(v).map(|(c, _)| c);
        let call_key = explicit_id.map_or(CallKey::Line(n), CallKey::Explicit);
        let key = (session.clone(), call_key);
        if !self.per_call.contains_key(&key) && self.per_call.len() >= self.max_keys {
            if let Some(u) = usage {
                self.overflow_session_pc
                    .entry(session.clone())
                    .or_default()
                    .saturating_add_assign(u);
                if let Some(t) = turn {
                    self.overflow_turn_pc
                        .entry((session, t))
                        .or_default()
                        .saturating_add_assign(u);
                }
            }
            return;
        }
        let entry = self
            .per_call
            .entry(key)
            .or_insert_with(|| (turn.clone(), MergedRecord::default()));
        if entry.0.is_none() {
            entry.0 = turn;
        }
        entry.1.update(n, model, ts, usage, tools);
    }

    fn ensure_aggregates(&mut self) {
        if self.aggregates.is_some() {
            return;
        }
        let mut agg = Aggregates::default();
        for ((s, ck), (t_opt, rec)) in &self.per_call {
            agg.session_covered
                .entry(s.clone())
                .or_default()
                .saturating_add_assign(rec.usage);
            let resolved_turn = t_opt.as_deref().or_else(|| match ck {
                CallKey::Explicit(cid) => self
                    .call_turn
                    .get(&(s.clone(), cid.clone()))
                    .map(String::as_str),
                CallKey::Line(_) => None,
            });
            if let Some(t) = resolved_turn {
                agg.per_call_by_turn
                    .entry((s.clone(), t.to_owned()))
                    .or_default()
                    .saturating_add_assign(rec.usage);
            }
        }
        for (s, u) in &self.overflow_session_pc {
            agg.session_covered
                .entry(s.clone())
                .or_default()
                .saturating_add_assign(*u);
        }
        for (k, u) in &self.overflow_turn_pc {
            agg.per_call_by_turn
                .entry(k.clone())
                .or_default()
                .saturating_add_assign(*u);
        }
        for ((s, turn), b) in &self.turn_cum {
            let turn_pc = agg
                .per_call_by_turn
                .get(&(s.clone(), turn.clone()))
                .copied()
                .unwrap_or_default();
            if let Some(excess) = sub_counts(b.high_water, turn_pc, false) {
                agg.session_covered
                    .entry(s.clone())
                    .or_default()
                    .saturating_add_assign(excess);
            }
        }
        self.aggregates = Some(agg);
    }

    /// Rewrites the file's next line into Claude-compatible records.
    pub fn read(&mut self, line: &str, out: &mut Vec<String>) -> u64 {
        self.ensure_aggregates();
        let n = self.read;
        self.read += 1;
        if n >= self.indexed || line.trim().is_empty() {
            return 0;
        }
        let Some(v) = parse_obj(line) else {
            return 1;
        };
        let session = extract_session(&v);
        if let Some((snap, true)) = extract_usage_snapshot(&v) {
            self.emit_cumulative(&v, n, session, snap, out);
            return 0;
        }
        let call_key = extract_call_id(&v)
            .map(|s| CallKey::Explicit(s.to_owned()))
            .unwrap_or(CallKey::Line(n));
        let key = (session.to_owned(), call_key.clone());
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
                cloned.emit(call_key.emitted_id(), session, out);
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
        single.emit(call_key.emitted_id(), session, out);
        0
    }

    fn emit_cumulative(
        &self,
        v: &Value,
        n: usize,
        session: &str,
        snap: TokenCounts,
        out: &mut Vec<String>,
    ) {
        let agg = self.aggregates.as_ref().expect("prepared");
        if let Some(turn) = extract_turn(v) {
            let key = (session.to_owned(), turn.to_owned());
            let covered = agg.per_call_by_turn.get(&key).copied().unwrap_or_default();
            if let Some(b) = self.turn_cum.get(&key) {
                if b.last_line == n {
                    let delta = sub_counts(b.high_water, covered, covered.is_empty());
                    emit_bucket(b, n, format!("turn:{turn}:{n}"), session, delta, out);
                }
            } else {
                let delta = sub_counts(snap, covered, covered.is_empty());
                let mut rec = MergedRecord::default();
                rec.update(
                    n,
                    extract_model(v),
                    extract_timestamp(v),
                    delta,
                    extract_tool_uses(v, n, "copilot"),
                );
                rec.emit(format!("turn-ovf:{turn}:{n}"), session, out);
            }
            return;
        }
        let covered = agg
            .session_covered
            .get(session)
            .copied()
            .unwrap_or_default();
        if let Some(b) = self.session_cum.get(session) {
            if b.last_line == n {
                let delta = sub_counts(b.high_water, covered, covered.is_empty());
                emit_bucket(b, n, format!("session:{n}"), session, delta, out);
            }
        } else {
            let delta = sub_counts(snap, covered, covered.is_empty());
            let mut rec = MergedRecord::default();
            rec.update(
                n,
                extract_model(v),
                extract_timestamp(v),
                delta,
                extract_tool_uses(v, n, "copilot"),
            );
            rec.emit(format!("session-ovf:{n}"), session, out);
        }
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
#[path = "copilot_cli_tests.rs"]
mod tests;
