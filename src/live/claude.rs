//! Claude Code live-session tail reader (`~/.claude/projects/<project>/<id>.jsonl`
//! and `<project>/<id>/subagents/agent-<id>.jsonl`).
//!
//! Reads turn state, `cwd`, `entrypoint`, subagent parent and rate-limit stop markers
//! without retaining or printing any message text, tool inputs or tool outputs.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{SCAN_CAP, Session, State, list_jsonl, safe_label, tail};
use crate::scan::Agent;

/// Top-level and subagent transcripts modified at or after `since`.
pub fn find(
    root: &Path,
    since: SystemTime,
    warnings: &mut Vec<String>,
) -> Vec<(PathBuf, SystemTime)> {
    let mut found = Vec::new();
    for project in list_jsonl(root, since, &mut found, warnings) {
        for session in list_jsonl(&project, since, &mut found, warnings) {
            list_jsonl(&session.join("subagents"), since, &mut found, warnings);
        }
    }
    found
}

/// Reads one Claude Code transcript's tail.
pub fn read(path: &Path, modified: SystemTime) -> io::Result<Session> {
    let mut s = Session::new(Agent::Claude, path, modified);
    set_ids(path, &mut s);
    let mut seen_assistant = false;
    let mut seen_user_turn = false;
    tail::lines_back(path, SCAN_CAP, |line| {
        if let Ok(record) = serde_json::from_str::<Value>(line) {
            check_limit_stop(&mut s, &record, &mut seen_assistant, &mut seen_user_turn);
            visit(&mut s, &record);
        }
        !(s.state_event.is_some()
            && s.cwd.is_some()
            && seen_assistant
            && (s.entrypoint.is_some() || s.parent.is_some()))
    })?;
    Ok(s)
}

fn set_ids(path: &Path, s: &mut Session) {
    let stem = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let subagents = path
        .parent()
        .filter(|dir| dir.file_name().is_some_and(|n| n == "subagents"));
    match subagents {
        Some(dir) => {
            s.id = safe_label(stem.strip_prefix("agent-").unwrap_or(stem));
            s.parent = dir
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .map(safe_label);
        }
        None => s.id = safe_label(stem),
    }
}

fn check_limit_stop(
    s: &mut Session,
    record: &Value,
    seen_assistant: &mut bool,
    seen_user_turn: &mut bool,
) {
    if *seen_assistant {
        return;
    }
    match record.get("type").and_then(Value::as_str) {
        Some("user") if user_turn(record).is_some() => *seen_user_turn = true,
        Some("attachment") if has_prompt(record) => *seen_user_turn = true,
        Some("assistant") => {
            *seen_assistant = true;
            if !*seen_user_turn
                && record.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
                && record.get("error").and_then(Value::as_str) == Some("rate_limit")
            {
                s.limit_stop = true;
            }
        }
        _ => {}
    }
}

fn visit(s: &mut Session, record: &Value) {
    if s.cwd.is_none() {
        s.cwd = record.get("cwd").and_then(Value::as_str).map(str::to_owned);
    }
    if s.entrypoint.is_none() {
        s.entrypoint = record
            .get("entrypoint")
            .and_then(Value::as_str)
            .map(safe_label);
    }
    let field = |key| record.get(key).and_then(Value::as_str);
    match field("type") {
        Some("assistant") => {
            let stop = record
                .pointer("/message/stop_reason")
                .and_then(Value::as_str);
            let state = if matches!(stop, None | Some("tool_use" | "pause_turn")) {
                State::Live
            } else {
                State::Idle
            };
            let label = stop.map_or_else(|| "unfinished".to_owned(), safe_label);
            s.decide(state, format!("assistant {label}"), record);
        }
        Some("user") => {
            if let Some((state, event)) = user_turn(record) {
                s.decide(state, event.to_owned(), record);
            }
        }
        Some("system") if field("subtype") == Some("stop_hook_summary") => {
            s.decide(State::Idle, "stop_hook_summary".to_owned(), record);
        }
        _ => {}
    }
}

fn has_tool_result(content: &Value) -> bool {
    content.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|i| i.get("type").and_then(Value::as_str) == Some("tool_result"))
    })
}

fn content_text(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_owned());
    }
    let mut parts = Vec::new();
    for item in content.as_array()? {
        if item.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = item.get("text").and_then(Value::as_str)
        {
            parts.push(t);
        }
    }
    let joined = parts.join(" ");
    (!joined.trim().is_empty()).then_some(joined)
}

fn user_turn(record: &Value) -> Option<(State, &'static str)> {
    let content = record.pointer("/message/content")?;
    if has_tool_result(content) {
        return Some((State::Live, "tool_result"));
    }
    if content_text(content).is_some_and(|t| t.starts_with("[Request interrupted")) {
        return Some((State::Idle, "interrupted"));
    }
    has_prompt(record).then_some((State::Live, "prompt"))
}

fn has_prompt(record: &Value) -> bool {
    let content = match record.get("type").and_then(Value::as_str) {
        Some("attachment") => {
            let Some(a) = record.get("attachment") else {
                return false;
            };
            if a.get("type").and_then(Value::as_str) != Some("queued_command") {
                return false;
            }
            let Some(v) = [a.get("prompt"), a.get("content")]
                .into_iter()
                .flatten()
                .find(|v| !v.is_null() && v.as_str() != Some(""))
            else {
                return false;
            };
            v
        }
        Some("user") => {
            let flag = |key| record.get(key).and_then(Value::as_bool).unwrap_or(false);
            if flag("isMeta") || flag("isCompactSummary") {
                return false;
            }
            let Some(c) = record.pointer("/message/content") else {
                return false;
            };
            c
        }
        _ => return false,
    };
    if has_tool_result(content) {
        return false;
    }
    let Some(raw) = content_text(content) else {
        return false;
    };
    let clean = without_reminders(&raw);
    let text = clean.trim();
    let injected = text.starts_with('<')
        || text.starts_with("Caveat:")
        || text.contains("command-name>")
        || text.starts_with("[Request interrupted");
    !text.is_empty() && !injected
}

fn without_reminders(text: &str) -> String {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let Some(len) = rest[start..].find(CLOSE) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + len + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_lines(tag: &str, name: &str, lines: &[Value]) -> Session {
        let dir = std::env::temp_dir().join(format!("bigsister-cl-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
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
    fn classifies_turns_and_subagents() {
        let sub = read_lines(
            "sub",
            "parent-1/subagents/agent-child1.jsonl",
            &[
                json!({"type": "user", "cwd": "/work/a", "entrypoint": "claude-desktop", "message": {"content": "<system-reminder>x</system-reminder> go <system-reminder>y"}}),
                json!({"type": "assistant", "timestamp": "2026-11-03T07:00:00Z", "message": {"stop_reason": "tool_use"}}),
            ],
        );
        assert_eq!(sub.id, "child1");
        assert_eq!(sub.parent.as_deref(), Some("parent-1"));
        assert_eq!(sub.state, State::Live);
        assert_eq!(sub.state_event.as_deref(), Some("assistant tool_use"));

        let idle = read_lines(
            "idle",
            "s-idle.jsonl",
            &[
                json!({"type": "user", "isMeta": true, "message": {"content": "x"}}),
                json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "ok"}]}}),
                json!({"type": "system", "subtype": "stop_hook_summary", "timestamp": "2026-11-03T08:00:00Z"}),
            ],
        );
        assert_eq!(idle.state, State::Idle);
        assert_eq!(idle.state_event.as_deref(), Some("stop_hook_summary"));
    }

    #[test]
    fn classifies_rate_limit_stops_and_clears_after_user_turn() {
        let limited = read_lines(
            "lim",
            "s-lim.jsonl",
            &[
                json!({"type": "user", "message": {"content": "work"}}),
                json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "message": {"stop_reason": "stop_sequence"}}),
            ],
        );
        assert!(limited.limit_stop);
        assert_eq!(limited.state, State::Idle);

        let cleared = read_lines(
            "clr",
            "s-clr.jsonl",
            &[
                json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "message": {"stop_reason": "stop_sequence"}}),
                json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": "retry"}}),
            ],
        );
        assert!(!cleared.limit_stop);

        let interrupted = read_lines(
            "int",
            "s-int.jsonl",
            &[
                json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "message": {"stop_reason": "stop_sequence"}}),
                json!({"type": "user", "message": {"content": [{"type": "text", "text": "[Request interrupted by user]"}]}}),
            ],
        );
        assert_eq!(interrupted.state, State::Idle);
        assert!(!interrupted.limit_stop);
    }

    #[test]
    fn prompt_filter_handles_attachments_and_non_prompts() {
        assert!(!has_prompt(&json!({"type": "other"})));
        assert!(!has_prompt(&json!({"type": "attachment"})));
        assert!(!has_prompt(
            &json!({"type": "attachment", "attachment": {"type": "other"}})
        ));
        assert!(!has_prompt(
            &json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": ""}})
        ));
        assert!(!has_prompt(&json!({"type": "user"})));
        assert!(!has_prompt(
            &json!({"type": "user", "message": {"content": []}})
        ));
        assert!(!has_prompt(
            &json!({"type": "user", "message": {"content": [{"type": "tool_result"}]}})
        ));
        assert!(!has_prompt(
            &json!({"type": "user", "message": {"content": "<command-name>/clear</command-name>"}})
        ));
        assert!(has_prompt(
            &json!({"type": "user", "message": {"content": "hello"}})
        ));
        assert!(has_prompt(&json!({
            "type": "user",
            "message": {"content": [{"type": "image"}, {"type": "text", "text": "hello"}]}
        })));
    }

    #[test]
    fn read_skips_malformed_lines_and_keeps_newest_cwd_and_entrypoint() {
        let dir = std::env::temp_dir().join(format!("bigsister-cl-edge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s-edge.jsonl");
        let lines = [
            json!({"type": "user", "cwd": "/work/old", "entrypoint": "old-cli", "message": {"content": "first"}}).to_string(),
            "not valid json".to_owned(),
            json!({"type": "user", "cwd": "/work/new", "entrypoint": "new-cli", "message": {"content": "second"}}).to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&file, lines).unwrap();
        let s = read(&file, SystemTime::now()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(s.cwd.as_deref(), Some("/work/new"));
        assert_eq!(s.entrypoint.as_deref(), Some("new-cli"));
        assert_eq!(s.state, State::Live);
    }

    #[test]
    fn find_discovers_main_and_subagent_transcripts() {
        let dir = std::env::temp_dir().join(format!("bigsister-cl-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("proj/main-1/subagents");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("proj/main-1.jsonl"), "{}\n").unwrap();
        std::fs::write(sub.join("agent-sub1.jsonl"), "{}\n").unwrap();
        let mut warnings = Vec::new();
        let found = find(&dir, SystemTime::UNIX_EPOCH, &mut warnings);
        assert_eq!(found.len(), 2);
        assert!(warnings.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
