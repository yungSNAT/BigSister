//! What loads before the first reply of each main Claude session.

use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{Value, json};

use super::{chars, json_chars};
use crate::programs::Programs;
use crate::report::{Opts, Section, Table, display_path, median};
use crate::scan::{Agent, Detector, Record, Session};
use crate::shell::hook_label;

const FILE_PREFIX: &str = "file: ";

#[derive(Default)]
struct Current {
    pieces: BTreeMap<String, u64>,
    started_in_window: Option<bool>,
    replied: bool,
    /// Input tokens of the first reply's request, as Claude Code recorded them.
    // nosemgrep: codacy.yaml.security.hard-coded-tokens -- a count of model tokens, not a credential
    first_tokens: Option<u64>,
    shape_seen: bool,
    entrypoint: Option<String>,
}

/// Sizes of what a main session loads before its first reply.
#[derive(Default)]
pub struct Startup {
    cur: Current,
    totals: Vec<u64>,
    // nosemgrep: codacy.yaml.security.hard-coded-tokens -- a count of model tokens, not a credential
    first_tokens: Vec<u64>,
    pieces: BTreeMap<String, Vec<u64>>,
    entrypoints: BTreeMap<String, u64>,
    programs: Rc<Programs>,
}

impl Startup {
    pub(super) fn new(programs: Rc<Programs>) -> Self {
        Self {
            programs,
            ..Self::default()
        }
    }
}

impl Detector for Startup {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Claude]
    }

    fn wants(&self, s: &Session, line: &str) -> bool {
        if self.done(s) {
            return false;
        }
        let shape = !self.cur.shape_seen && line.contains("\"type\":\"api-request-shape\"");
        shape || line.contains("\"type\":\"attachment\"") || line.contains("\"assistant\"")
    }

    fn prefilter(&self) -> Option<crate::scan::Prefilter> {
        Some(crate::scan::Prefilter::Superset(|_, line| {
            line.contains("\"type\":\"api-request-shape\"")
                || line.contains("\"type\":\"attachment\"")
                || line.contains("\"assistant\"")
        }))
    }

    fn wants_hints(&self, s: &Session, h: crate::scan::LineHints) -> Option<bool> {
        if self.done(s) {
            return Some(false);
        }
        Some(
            (!self.cur.shape_seen && h.has(crate::scan::LineHints::API_REQUEST_SHAPE))
                || h.has(crate::scan::LineHints::ATTACHMENT)
                || h.has(crate::scan::LineHints::ASSISTANT),
        )
    }

    fn hints_skip_raw(&self, _s: &Session, _h: crate::scan::LineHints) -> bool {
        true
    }

    fn allows_claude_pruning(&self) -> bool {
        true
    }

    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        use crate::scan::claude_bits as b;
        Some((0, b::API_SHAPE_TYPE | b::ATTACHMENT_TYPE | b::ASSISTANT_Q))
    }

    fn done(&self, s: &Session) -> bool {
        s.subagent || self.cur.replied || self.cur.started_in_window == Some(false)
    }

    fn begin(&mut self, _s: &Session) {
        self.cur = Current::default();
    }

    fn record(&mut self, _s: &Session, r: &Record<'_>) {
        let cur = &mut self.cur;
        if cur.started_in_window.is_none() {
            cur.started_in_window = Some(r.in_window);
        }
        // After a start in the window, a record outside it, such as a copy from the
        // session this one resumes, is not part of this session's start.
        if !r.in_window {
            return;
        }
        if cur.entrypoint.is_none() {
            cur.entrypoint = r
                .value
                .get("entrypoint")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        match r.kind() {
            "assistant" if !cur.replied && !synthetic(r.value) => {
                cur.replied = true;
                cur.first_tokens = input_tokens(r.value);
            }
            "attachment" if !cur.replied => {
                if let Some(a) = r.value.get("attachment") {
                    add_attachment(&mut cur.pieces, a, &self.programs);
                }
            }
            "api-request-shape" if !cur.shape_seen => {
                cur.shape_seen = true;
                let loaded = loaded_schema_chars(r.value);
                *cur.pieces
                    .entry("tool schemas (loaded)".to_owned())
                    .or_default() += loaded;
            }
            _ => {}
        }
    }

    fn record_slim(&mut self, _s: &Session, r: &crate::scan::SlimRecord<'_>) {
        let cur = &mut self.cur;
        if cur.started_in_window.is_none() {
            cur.started_in_window = Some(r.in_window);
        }
        if !r.in_window {
            return;
        }
        if cur.entrypoint.is_none()
            && let Some(ep) = r.data.entrypoint.as_ref()
        {
            cur.entrypoint = Some(ep.as_str().to_owned());
        }
        if r.data.is_assistant && !cur.replied {
            let is_synthetic = r
                .data
                .model
                .as_ref()
                .is_some_and(|m| m.as_str() == "<synthetic>");
            if !is_synthetic {
                cur.replied = true;
                cur.first_tokens = r
                    .data
                    .usage
                    .as_ref()
                    .and_then(crate::scan::SlimUsage::input_tokens);
            }
        }
    }

    fn end(&mut self, s: &Session) {
        let cur = std::mem::take(&mut self.cur);
        if s.subagent || cur.started_in_window != Some(true) || !cur.replied {
            return;
        }
        self.totals.push(cur.pieces.values().sum());
        self.first_tokens.extend(cur.first_tokens);
        for (k, v) in cur.pieces {
            self.pieces.entry(k).or_default().push(v);
        }
        *self
            .entrypoints
            .entry(cur.entrypoint.unwrap_or_else(|| "unknown".to_owned()))
            .or_default() += 1;
    }

    fn section(&self, opts: &Opts) -> Section {
        let mut rows: Vec<(u64, Vec<Value>)> = self
            .pieces
            .iter()
            .map(|(k, v)| {
                let name = k.strip_prefix(FILE_PREFIX).map_or_else(
                    || k.clone(),
                    |p| format!("{FILE_PREFIX}{}", display_path(p, opts.home.as_deref())),
                );
                let med = median(v);
                (
                    med * v.len() as u64,
                    vec![
                        json!(name),
                        json!(v.len()),
                        json!(med),
                        json!(v.iter().max()),
                    ],
                )
            })
            .collect();
        rows.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
        let mut table = Table::new(
            "By source",
            vec!["piece", "sessions", "median_chars", "max_chars"],
        );
        table.rows = rows.into_iter().map(|(_, r)| r).collect();
        table.truncate(opts.limit);
        Section {
            name: "startup",
            title: "loaded before the first non-synthetic reply of each main session (Claude)",
            summary: self.summary(),
            tables: vec![table],
            notes: vec![
                "Only sessions whose first attachment, request or reply falls in the window are measured.".to_owned(),
                "First request tokens are the input tokens Claude Code recorded for the first reply, cached or not, over the sessions with request tokens; characters by source are not tokens.".to_owned(),
            ],
        }
    }
}

impl Startup {
    fn summary(&self) -> Vec<(String, Value)> {
        let entry: Vec<String> = self
            .entrypoints
            .iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect();
        let tokens = &self.first_tokens;
        vec![
            ("sessions".to_owned(), json!(self.totals.len())),
            ("entry_points".to_owned(), json!(entry.join(", "))),
            ("median_total_chars".to_owned(), json!(median(&self.totals))),
            (
                "sessions_with_request_tokens".to_owned(),
                json!(tokens.len()),
            ),
            (
                "median_first_request_tokens".to_owned(),
                json!((!tokens.is_empty()).then(|| median(tokens))),
            ),
        ]
    }
}

fn add_attachment(pieces: &mut BTreeMap<String, u64>, a: &Value, programs: &Programs) {
    let kind = a.get("type").and_then(Value::as_str).unwrap_or("unknown");
    let str_field = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
    let field = |k: &str| a.get(k).unwrap_or(&Value::Null);
    let mut add = |k: String, n: u64| *pieces.entry(k).or_default() += n;
    match kind {
        "hook_success" => add(
            format!(
                "hook: {}",
                hook_label(str_field("command"), &mut |w| programs.has(w))
            ),
            chars(str_field("content")),
        ),
        "instructions" => {
            for f in items(field("files")) {
                let path = f.get("path").and_then(Value::as_str).unwrap_or("(unknown)");
                let content = f.get("content").and_then(Value::as_str).unwrap_or("");
                add(format!("{FILE_PREFIX}{path}"), chars(content));
            }
        }
        "mcp_instructions_delta" => {
            for (n, b) in items(field("addedNames")).zip(items(field("addedBlocks"))) {
                let name = super::tools::printed(n.as_str().unwrap_or("?"));
                add(format!("mcp instructions: {name}"), json_chars(b));
            }
        }
        "deferred_tools_delta" => add(
            "deferred tool names".to_owned(),
            line_chars(field("addedLines")),
        ),
        "agent_listing_delta" => add("agent listing".to_owned(), line_chars(field("addedLines"))),
        "skill_listing" => add("skill listing".to_owned(), chars(str_field("content"))),
        "prompt_snapshot" => add(
            "system prompt".to_owned(),
            text_chars(field("systemPrompt")),
        ),
        "session_context" => add("session context".to_owned(), json_chars(field("context"))),
        "environment" => add("environment".to_owned(), json_chars(field("snapshot"))),
        other => add(format!("attachment: {other}"), json_chars(a)),
    }
}

/// True for a reply that Claude Code made up itself, such as an error notice: it has
/// model `<synthetic>` and no request, so it is not the session's first reply.
fn synthetic(reply: &Value) -> bool {
    reply.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
}

#[derive(Clone, Copy)]
pub(super) struct InputUsage {
    pub total: u64,
    pub read: u64,
    pub write: u64,
}

/// The field a transcript reader adds to a `usage` that sums several model calls, or may.
pub(crate) const SUM_OF_CALLS: &str = "sum_of_calls";

/// The size of the prompt a reply read, or none when its usage does not give it: see
/// [`input_usage`]. A sum of several calls' tokens is no one prompt's size.
pub(crate) fn input_tokens(reply: &Value) -> Option<u64> {
    let sum = reply.pointer("/message/usage")?.get(SUM_OF_CALLS).is_some();
    input_usage(reply).filter(|_| !sum).map(|u| u.total)
}

/// A reply's recorded input tokens: new, cache writes and cache reads, or none when
/// `input_tokens` is missing, a field is not a non-negative integer or their sum
/// overflows. A missing or null cache field counts as 0.
pub(super) fn input_usage(reply: &Value) -> Option<InputUsage> {
    let usage = reply.pointer("/message/usage")?;
    let cache = |k: &str| match usage.get(k) {
        None | Some(Value::Null) => Some(0),
        Some(v) => v.as_u64(),
    };
    let read = cache("cache_read_input_tokens")?;
    let write = cache("cache_creation_input_tokens")?;
    let total = usage
        .get("input_tokens")
        .and_then(Value::as_u64)?
        .checked_add(write)?
        .checked_add(read)?;
    Some(InputUsage { total, read, write })
}

/// The elements of a JSON array, or none for any other value.
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn line_chars(lines: &Value) -> u64 {
    items(lines).map(|l| json_chars(l) + 1).sum()
}

fn text_chars(v: &Value) -> u64 {
    match v {
        Value::Array(items) => items.iter().map(json_chars).sum(),
        Value::Null => 0,
        other => json_chars(other),
    }
}

/// Characters of the tool definitions sent without `defer_loading`.
pub fn loaded_schema_chars(shape_record: &Value) -> u64 {
    loaded_tools(shape_record).map(|(_, n)| n).sum()
}

/// Each loaded tool's name and compact JSON size in an `api-request-shape` record.
pub fn loaded_tools(shape_record: &Value) -> impl Iterator<Item = (&str, u64)> {
    shape_record
        .pointer("/shape/tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|t| t.get("defer_loading").and_then(Value::as_bool) != Some(true))
        .map(|t| {
            (
                t.get("name").and_then(Value::as_str).unwrap_or("?"),
                json_chars(t),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_prompt_is_sized_as_text_blocks_text_or_nothing() {
        assert_eq!(text_chars(&json!(["ab", "cde"])), 5);
        assert_eq!(text_chars(&json!("four")), 4);
        assert_eq!(text_chars(&Value::Null), 0);
    }

    #[test]
    fn a_shape_after_the_first_reply_is_not_startup() {
        let s = Session {
            agent: Agent::Claude,
            subagent: false,
        };
        let mut d = Startup::default();
        d.begin(&s);
        for line in [
            r#"{"type":"assistant","timestamp":"2026-11-08T01:00:00Z"}"#,
            r#"{"type":"api-request-shape","timestamp":"2026-11-08T01:00:01Z","shape":{"tools":[{"name":"Read"}]}}"#,
        ] {
            if d.wants(&s, line) {
                let value: Value = serde_json::from_str(line).expect("valid JSON");
                d.record(
                    &s,
                    &Record {
                        value: &value,
                        in_window: true,
                    },
                );
            }
        }
        d.end(&s);
        assert_eq!(d.totals, vec![0]);
        assert!(!d.pieces.contains_key("tool schemas (loaded)"));
    }

    #[test]
    fn request_tokens_come_only_from_a_real_request() {
        let reply = |model: &str, usage: &str| {
            serde_json::from_str::<Value>(&format!(
                r#"{{"type":"assistant","message":{{"model":"{model}","usage":{usage}}}}}"#
            ))
            .expect("valid JSON")
        };
        let full =
            r#"{"input_tokens":2,"cache_creation_input_tokens":30,"cache_read_input_tokens":400}"#;
        assert_eq!(input_tokens(&reply("claude-x", full)), Some(432));
        assert_eq!(
            input_tokens(&reply("claude-x", r#"{"input_tokens":7}"#)),
            Some(7)
        );
        assert_eq!(
            input_tokens(&reply("claude-x", r#"{"output_tokens":7}"#)),
            None
        );
        assert_eq!(
            input_tokens(&reply(
                "claude-x",
                r#"{"input_tokens":7,"cache_creation_input_tokens":null}"#
            )),
            Some(7)
        );
        assert_eq!(
            input_tokens(&reply(
                "claude-x",
                r#"{"input_tokens":7,"cache_creation_input_tokens":"30"}"#
            )),
            None
        );
        for bad in [r#""30""#, "30.0", "30.5", "-30"] {
            assert_eq!(
                input_tokens(&reply(
                    "claude-x",
                    &format!(r#"{{"input_tokens":7,"cache_read_input_tokens":{bad}}}"#)
                )),
                None,
                "cache_read_input_tokens {bad}"
            );
        }
        let max = u64::MAX;
        assert_eq!(
            input_tokens(&reply(
                "claude-x",
                &format!(r#"{{"input_tokens":{max},"cache_creation_input_tokens":1}}"#)
            )),
            None
        );
    }
}
