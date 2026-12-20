//! Antigravity desktop and CLI live-session reader.
//!
//! Uses modification times of `brain/<id>/.system_generated/logs/transcript_full.jsonl`
//! (falling back to `transcript.jsonl`) and sibling `conversations/<id>.db-wal` without
//! opening transcript contents, and resolves parent relationships through BigSister's
//! bounded `crate::antigravity::metadata` resolver.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;

use super::{Session, State, safe_label};
use crate::antigravity::metadata::{
    is_safe_conversation_id, read_subagent_json_fallback, resolve_metadata,
};
use crate::report::rfc3339;
use crate::scan::Agent;

/// How recently a transcript or WAL write marks an Antigravity conversation live.
pub const LIVE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Transcripts under an Antigravity `brain` root whose effective mtime is at or after
/// `since`, taking the later of the transcript and `../conversations/<id>.db-wal`.
pub fn find(
    brain_root: &Path,
    since: SystemTime,
    warnings: &mut Vec<String>,
) -> Vec<(PathBuf, SystemTime)> {
    let entries = match fs::read_dir(brain_root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            warnings.push(format!("cannot read Antigravity folder: {e}"));
            return Vec::new();
        }
    };
    let conv_dir = brain_root.parent().map(|p| p.join("conversations"));
    let mut found = Vec::new();
    for entry in entries.flatten() {
        if !entry
            .file_type()
            .is_ok_and(|t| t.is_dir() && !t.is_symlink())
        {
            continue;
        }
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|s| is_safe_conversation_id(s)) else {
            continue;
        };
        let logs = entry.path().join(".system_generated").join("logs");
        let full = logs.join("transcript_full.jsonl");
        let transcript = if fs::symlink_metadata(&full).is_ok_and(|m| m.is_file()) {
            full
        } else {
            logs.join("transcript.jsonl")
        };
        let Some(mut modified) = fs::symlink_metadata(&transcript)
            .ok()
            .filter(fs::Metadata::is_file)
            .and_then(|m| m.modified().ok())
        else {
            continue;
        };
        if let Some(dir) = &conv_dir
            && let Ok(wal_t) =
                fs::metadata(dir.join(format!("{id}.db-wal"))).and_then(|m| m.modified())
        {
            modified = modified.max(wal_t);
        }
        if modified >= since {
            found.push((transcript, modified));
        }
    }
    found
}

/// Conversation id (directory name 3 levels above `transcript*.jsonl`).
pub fn conversation_id(path: &Path) -> Option<&str> {
    path.ancestors()
        .nth(3)?
        .file_name()?
        .to_str()
        .filter(|s| is_safe_conversation_id(s))
}

/// Builds a content-free Antigravity session from its path and mtime alone.
pub fn read(agent: Agent, path: &Path, modified: SystemTime) -> Session {
    let mut s = Session::new(agent, path, modified);
    s.id = conversation_id(path).map_or_else(|| "(other)".to_owned(), safe_label);
    s
}

/// Resolves parent relationships from `brain_root` and marks conversations live when
/// written (or when a descendant was written) within `LIVE_WINDOW`.
pub fn annotate(brain_root: &Path, agent: Agent, sessions: &mut [Session], now: SystemTime) {
    let json_map = read_subagent_json_fallback(brain_root);
    let mut parents: HashMap<String, String> = HashMap::new();
    for s in sessions.iter_mut().filter(|s| s.agent == agent) {
        let meta = resolve_metadata(brain_root, &s.id, &json_map);
        if let Some(p) = meta.parent_conversation_id {
            let safe_p = safe_label(&p);
            s.parent = Some(safe_p.clone());
            parents.insert(s.id.clone(), safe_p);
        }
    }
    let newest_child = newest_child_writes(sessions, agent, &parents);
    let minutes = LIVE_WINDOW.as_secs() / 60;
    for s in sessions.iter_mut().filter(|s| s.agent == agent) {
        let own = now.duration_since(s.modified).unwrap_or_default() <= LIVE_WINDOW;
        let child = newest_child
            .get(&s.id)
            .is_some_and(|&t| now.duration_since(t).unwrap_or_default() <= LIVE_WINDOW);
        let (state, event) = if own {
            (State::Live, format!("write within {minutes} minutes"))
        } else if child {
            (
                State::Live,
                format!("active child within {minutes} minutes"),
            )
        } else {
            (State::Idle, format!("no write for {minutes} minutes"))
        };
        s.state = state;
        s.state_event = Some(event);
        s.state_at = Timestamp::try_from(s.modified).ok().map(rfc3339);
    }
}

fn newest_child_writes(
    sessions: &[Session],
    agent: Agent,
    parents: &HashMap<String, String>,
) -> HashMap<String, SystemTime> {
    let mut newest: HashMap<String, SystemTime> = HashMap::new();
    for s in sessions.iter().filter(|s| s.agent == agent) {
        let mut cur = s.parent.as_deref();
        for _ in 0..4 {
            let Some(pid) = cur.filter(|&p| p != s.id) else {
                break;
            };
            newest
                .entry(pid.to_owned())
                .and_modify(|t| *t = (*t).max(s.modified))
                .or_insert(s.modified);
            cur = parents.get(pid).map(String::as_str);
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_wal_and_propagates_active_child_recency() {
        let base = std::env::temp_dir().join(format!("bigsister-ag-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let brain = base.join("brain");
        let convs = base.join("conversations");
        fs::create_dir_all(brain.join("parent-1/.system_generated/logs")).unwrap();
        fs::create_dir_all(brain.join("parent-1/.system_generated/subagents")).unwrap();
        fs::create_dir_all(brain.join("child-1/.system_generated/logs")).unwrap();
        fs::create_dir_all(&convs).unwrap();

        let p_log = brain.join("parent-1/.system_generated/logs/transcript.jsonl");
        let c_log = brain.join("child-1/.system_generated/logs/transcript_full.jsonl");
        fs::write(&p_log, "{}\n").unwrap();
        fs::write(&c_log, "{}\n").unwrap();
        fs::write(convs.join("child-1.db-wal"), b"wal").unwrap();
        fs::write(
            brain.join("parent-1/.system_generated/subagents/child-1.json"),
            r#"{"conversationId":"child-1","subagentType":"worker"}"#,
        )
        .unwrap();

        let mut warnings = Vec::new();
        let found = find(&brain, SystemTime::UNIX_EPOCH, &mut warnings);
        assert_eq!(found.len(), 2);
        assert!(warnings.is_empty());

        let now = SystemTime::now();
        let old = now - Duration::from_secs(3600);
        let mut sessions = vec![
            read(Agent::Antigravity, &p_log, old),
            read(Agent::Antigravity, &c_log, now),
        ];
        annotate(&brain, Agent::Antigravity, &mut sessions, now);
        assert_eq!(sessions[0].state, State::Live);
        assert_eq!(
            sessions[0].state_event.as_deref(),
            Some("active child within 10 minutes")
        );
        assert_eq!(sessions[1].parent.as_deref(), Some("parent-1"));
        assert_eq!(sessions[1].state, State::Live);

        // Missing root yields empty without warning; future cutoff screens old logs.
        assert!(find(&base.join("missing"), SystemTime::UNIX_EPOCH, &mut warnings).is_empty());
        assert!(find(&brain, now + Duration::from_secs(3600), &mut warnings).is_empty());
        assert_eq!(conversation_id(Path::new("/a/b/transcript.jsonl")), None);
        assert_eq!(conversation_id(Path::new("transcript.jsonl")), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn find_handles_errors_invalid_ids_idle_and_sibling_children() {
        let base = std::env::temp_dir().join(format!("bigsister-ag-edge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let brain = base.join("brain");
        fs::create_dir_all(brain.join("bad dir/.system_generated/logs")).unwrap();
        fs::write(brain.join("stray.txt"), "x").unwrap();
        fs::create_dir_all(brain.join("empty-conv")).unwrap();
        fs::create_dir_all(brain.join("p1/.system_generated/logs")).unwrap();
        fs::create_dir_all(brain.join("p1/.system_generated/subagents")).unwrap();
        fs::create_dir_all(brain.join("c1/.system_generated/logs")).unwrap();
        fs::create_dir_all(brain.join("c2/.system_generated/logs")).unwrap();
        fs::create_dir_all(brain.join("idle-1/.system_generated/logs")).unwrap();

        let p1 = brain.join("p1/.system_generated/logs/transcript.jsonl");
        let c1 = brain.join("c1/.system_generated/logs/transcript.jsonl");
        let c2 = brain.join("c2/.system_generated/logs/transcript.jsonl");
        let idle = brain.join("idle-1/.system_generated/logs/transcript.jsonl");
        for f in [&p1, &c1, &c2, &idle] {
            fs::write(f, "{}\n").unwrap();
        }
        fs::write(
            brain.join("p1/.system_generated/subagents/c1.json"),
            r#"{"conversationId":"c1"}"#,
        )
        .unwrap();
        fs::write(
            brain.join("p1/.system_generated/subagents/c2.json"),
            r#"{"conversationId":"c2"}"#,
        )
        .unwrap();

        let mut warnings = Vec::new();
        assert!(find(&p1, SystemTime::UNIX_EPOCH, &mut warnings).is_empty());
        assert_eq!(warnings.len(), 1);
        assert_eq!(find(&brain, SystemTime::UNIX_EPOCH, &mut warnings).len(), 4);

        let now = SystemTime::now();
        let old = now - Duration::from_secs(3600);
        let mid = now - Duration::from_secs(1200);
        let mut sessions = vec![
            read(Agent::Antigravity, &p1, old),
            read(Agent::Antigravity, &c1, mid),
            read(Agent::Antigravity, &c2, now),
            read(Agent::Antigravity, &idle, old),
        ];
        annotate(&brain, Agent::Antigravity, &mut sessions, now);
        assert_eq!(sessions[0].state, State::Live);
        assert_eq!(sessions[3].state, State::Idle);
        let _ = fs::remove_dir_all(&base);
    }
}
