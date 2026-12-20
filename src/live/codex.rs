//! Codex rollout live-session reader (`~/.codex/sessions/<yyyy>/<mm>/<dd>/*.jsonl`).
//!
//! Reads the `session_meta` header for thread id, `cwd` and subagent parent, then scans
//! the tail for `task_started`, `task_complete`, `turn_aborted` and the latest turn-local
//! `token_count` `rate_limits.primary`. Never retains or prints message text.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jiff::Timestamp;
use serde_json::Value;

use super::{CodexLimit, SCAN_CAP, Session, State, list_jsonl, safe_label, tail};
use crate::scan::Agent;
use crate::time::parse_ts;

/// Longest first line read for `session_meta`, which holds base instructions.
const META_CAP: u64 = 4 << 20;

/// Maximum directory depth searched under a Codex sessions root (`yyyy/mm/dd` is 3).
const MAX_DEPTH: usize = 6;

/// Rollouts in every nested date folder modified at or after `since`.
pub fn find(
    root: &Path,
    since: SystemTime,
    warnings: &mut Vec<String>,
) -> Vec<(PathBuf, SystemTime)> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        let subdirs = list_jsonl(&dir, since, &mut found, warnings);
        if depth < MAX_DEPTH {
            pending.extend(subdirs.into_iter().map(|d| (d, depth + 1)));
        }
    }
    found
}

/// Reads one Codex rollout's first line and tail.
pub fn read(path: &Path, modified: SystemTime) -> io::Result<Session> {
    let mut s = Session::new(Agent::Codex, path, modified);
    read_meta(path, &mut s)?;
    let mut past_latest_turn = false;
    tail::lines_back(path, SCAN_CAP, |line| {
        let wanted = [
            "\"task_started\"",
            "\"task_complete\"",
            "\"turn_aborted\"",
            "\"token_count\"",
        ]
        .iter()
        .any(|k| line.contains(k));
        if wanted && let Ok(record) = serde_json::from_str::<Value>(line) {
            visit(&mut s, &record, &mut past_latest_turn);
        }
        !(s.state_event.is_some() && (s.codex_limit.is_some() || past_latest_turn))
    })?;
    Ok(s)
}

fn read_meta(path: &Path, s: &mut Session) -> io::Result<()> {
    let mut line = Vec::new();
    BufReader::new(File::open(path)?)
        .take(META_CAP)
        .read_until(b'\n', &mut line)?;
    let record: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
    let payload = record
        .get("payload")
        .filter(|_| record.get("type").and_then(Value::as_str) == Some("session_meta"));
    let text = |pointer: &str| {
        payload
            .and_then(|p| p.pointer(pointer))
            .and_then(Value::as_str)
    };
    s.cwd = text("/cwd").map(str::to_owned);
    s.parent = text("/source/subagent/thread_spawn/parent_thread_id")
        .or_else(|| text("/parent_thread_id"))
        .map(safe_label);
    let fallback_id = || {
        let stem = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        stem.get(stem.len().saturating_sub(36)..).unwrap_or(stem)
    };
    s.id = safe_label(text("/id").unwrap_or_else(fallback_id));
    Ok(())
}

fn visit(s: &mut Session, record: &Value, past_latest_turn: &mut bool) {
    let payload = record.get("payload").unwrap_or(&Value::Null);
    let kind = payload.get("type").and_then(Value::as_str);
    match (record.get("type").and_then(Value::as_str), kind) {
        (Some("event_msg"), Some(event @ "task_started")) => {
            *past_latest_turn = true;
            s.decide(State::Live, event.to_owned(), record);
        }
        (Some("event_msg"), Some(event @ ("task_complete" | "turn_aborted"))) => {
            if s.state_event.is_some() {
                *past_latest_turn = true;
            }
            s.decide(State::Idle, event.to_owned(), record);
        }
        (Some("event_msg"), Some("token_count"))
            if s.codex_limit.is_none() && !*past_latest_turn =>
        {
            s.codex_limit = parse_limit(payload, record);
        }
        _ => {}
    }
}

fn parse_limit(payload: &Value, record: &Value) -> Option<CodexLimit> {
    let primary = payload.pointer("/rate_limits/primary")?;
    let used_percent = primary.get("used_percent")?.as_f64()?;
    let resets_at = primary
        .get("resets_at")
        .and_then(Value::as_i64)
        .and_then(|secs| Timestamp::from_second(secs).ok());
    let at = record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_ts);
    Some(CodexLimit {
        used_percent,
        window_minutes: primary.get("window_minutes").and_then(Value::as_i64),
        resets_at,
        at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_lines(tag: &str, lines: &[Value]) -> Session {
        let dir = std::env::temp_dir().join(format!("bigsister-cx-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout-2026-11-28T00-00-00-thread-1.jsonl");
        let body = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&file, body).unwrap();
        let s = read(&file, SystemTime::now()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        s
    }

    #[test]
    fn turn_local_rate_limit_and_state_classification() {
        let meta = json!({"timestamp": "2026-11-28T00:00:00Z", "type": "session_meta",
                          "payload": {"id": "thread-1", "cwd": "/work/x",
                                      "source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent-0"}}}}});
        let lim = json!({"timestamp": "2026-11-28T00:01:00Z", "type": "event_msg",
                         "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 53.5, "window_minutes": 10080, "resets_at": 1796000000}}}});

        let same = read_lines(
            "same",
            &[
                meta.clone(),
                json!({"timestamp": "2026-11-28T00:00:50Z", "type": "event_msg", "payload": {"type": "task_started"}}),
                lim.clone(),
                json!({"timestamp": "2026-11-28T00:01:05Z", "type": "event_msg", "payload": {"type": "turn_aborted"}}),
            ],
        );
        assert_eq!(same.id, "thread-1");
        assert_eq!(same.parent.as_deref(), Some("parent-0"));
        assert_eq!(same.state, State::Idle);
        assert_eq!(
            same.codex_limit.as_ref().map(|l| l.used_percent),
            Some(53.5)
        );

        let next = read_lines(
            "next",
            &[
                meta,
                json!({"timestamp": "2026-11-28T00:00:50Z", "type": "event_msg", "payload": {"type": "task_started"}}),
                lim,
                json!({"timestamp": "2026-11-28T00:01:05Z", "type": "event_msg", "payload": {"type": "turn_aborted"}}),
                json!({"timestamp": "2026-11-28T00:01:30Z", "type": "event_msg", "payload": {"type": "task_started"}}),
                json!({"timestamp": "2026-11-28T00:01:40Z", "type": "event_msg", "payload": {"type": "task_complete"}}),
            ],
        );
        assert_eq!(next.state, State::Idle);
        assert!(next.codex_limit.is_none());

        let fallback = read_lines(
            "fb",
            &[
                json!({"timestamp": "2026-11-28T00:01:30Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            ],
        );
        assert_eq!(fallback.state, State::Live);
        assert!(!fallback.id.is_empty());
    }

    #[test]
    fn live_turn_ignores_prior_turn_rate_limit_and_noise() {
        let crashed_prev = read_lines(
            "crashed-prev",
            &[
                json!({"timestamp": "2026-11-28T00:00:50Z", "type": "event_msg", "payload": {"type": "task_started"}}),
                json!({"timestamp": "2026-11-28T00:01:00Z", "type": "event_msg",
                       "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 99.0}}}}),
                json!({"timestamp": "2026-11-28T00:01:30Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            ],
        );
        assert_eq!(crashed_prev.state, State::Live);
        assert!(crashed_prev.codex_limit.is_none());

        let double_done = read_lines(
            "double-done",
            &[
                json!({"timestamp": "2026-11-28T00:01:00Z", "type": "event_msg",
                       "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 99.0}}}}),
                json!({"timestamp": "2026-11-28T00:01:10Z", "type": "event_msg", "payload": {"type": "turn_aborted"}}),
                json!({"timestamp": "2026-11-28T00:01:20Z", "type": "response_item", "payload": {"type": "task_started"}}),
                json!({"timestamp": "2026-11-28T00:01:30Z", "type": "event_msg", "payload": {"type": "task_complete"}}),
            ],
        );
        assert_eq!(double_done.state, State::Idle);
        assert!(double_done.codex_limit.is_none());

        let deep = std::env::temp_dir().join(format!("bigsister-cx-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&deep);
        let nested = deep.join("a/b/c/d/e/f/g");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("too-deep.jsonl"), "{}\n").unwrap();
        let mut warnings = Vec::new();
        assert!(find(&deep, SystemTime::UNIX_EPOCH, &mut warnings).is_empty());
        let _ = std::fs::remove_dir_all(&deep);
    }
}
