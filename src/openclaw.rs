//! OpenClaw's sessions, read from its per-agent SQLite stores and rewritten into the
//! Claude Code records the detectors read.
//!
//! OpenClaw (<https://github.com/openclaw/openclaw>) keeps each agent's sessions in
//! `agents/<agent>/agent/openclaw-agent.sqlite` in its state folder (`~/.openclaw`), as
//! `docs/concepts/session.md` documents. Its `transcript_events` table holds each
//! session's entries in order, one JSON entry a row in `event_json`, or compressed with
//! Zstandard in `event_zstd` (`src/state/openclaw-agent-schema.sql`). The entries take
//! pi's session format (`docs/reference/session-management-compaction/schema.md`), so
//! each is rewritten as [`crate::pi`] rewrites a pi entry. A message a transcript rewrite
//! appended again names the entry it replaced in `supersedesEntryId`; as a copy, it keeps
//! only its time, so its usage and tool calls count once.
//!
//! Only that table is queried, with fixed SQL, and SQLite refuses a read of any other,
//! among them those holding credentials. The file is copied into memory with ordinary
//! reads and checked, and the copy is queried, so that no lock is taken and no file
//! beside it is opened, written or created. A row whose entry is held elsewhere, is
//! larger than [`MAX_EVENT_BYTES`], is not JSON or repeats an id counts as a skipped line.

use std::io::Read;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Value, json};

#[cfg(test)]
#[path = "openclaw_tests.rs"]
mod tests;

/// The table `bigsister` reads. SQLite refuses a read of any other.
const TABLES: [&str; 1] = ["transcript_events"];

/// Maximum byte length of a session id kept.
const MAX_ID_BYTES: usize = 256;

/// The largest entry OpenClaw stores (its schema's own bound), compressed or not.
const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// The line standing for a row that cannot be read: it does not end in `}`, so the scan
/// counts it as a skipped line, and it holds no row content.
const SKIPPED: &str = "(OpenClaw row that cannot be read)";

/// Each agent's store under state folder `root`, with its sessions as Claude Code
/// records, one `Vec` of lines a session, or why the store cannot be read. A folder
/// without one gives none.
pub fn read_root(root: &Path) -> Vec<crate::sqlite_snapshot::Store> {
    let Ok(agents) = std::fs::read_dir(root.join("agents")) else {
        return Vec::new();
    };
    let mut dbs: Vec<PathBuf> = agents
        .flatten()
        .map(|e| e.path().join("agent").join("openclaw-agent.sqlite"))
        .filter(|db| std::fs::symlink_metadata(db).is_ok())
        .collect();
    dbs.sort();
    dbs.into_iter()
        .map(|db| {
            let read = read(&db);
            (db, read)
        })
        .collect()
}

/// The sessions in store `db`, oldest entry first within each.
///
/// # Errors
/// When the database cannot be read, changed whilst it was copied, has a write-ahead log
/// or a journal holding records, fails SQLite's quick check, or lacks the table or
/// columns used. The reason holds no table content.
fn read(db: &Path) -> Result<Vec<Vec<String>>, String> {
    let conn = crate::sqlite_snapshot::open_snapshot(db, &TABLES, "OpenClaw", None)?;
    sessions(&conn).map_err(|e| match e {
        rusqlite::Error::SqliteFailure(_, Some(message)) => message,
        _ => "OpenClaw's tables cannot be read as OpenClaw writes them".to_owned(),
    })
}

fn sessions(conn: &Connection) -> rusqlite::Result<Vec<Vec<String>>> {
    let mut stmt = conn.prepare(
        "SELECT session_id, event_json, event_zstd FROM transcript_events \
         ORDER BY session_id, seq",
    )?;
    let mut rows = stmt.query([])?;
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut current: Option<String> = None;
    let mut tree = crate::pi::Tree::default();
    while let Some(row) = rows.next()? {
        // An id is a key, not content, but a long one is not kept.
        let session = match row.get_ref(0)? {
            ValueRef::Text(t) if t.len() <= MAX_ID_BYTES => String::from_utf8_lossy(t).into_owned(),
            _ => String::new(),
        };
        if current.as_ref() != Some(&session) {
            current = Some(session.clone());
            tree = crate::pi::Tree::default();
            out.push(Vec::new());
        }
        let line = entry(row.get_ref(1)?, row.get_ref(2)?)
            .and_then(|text| line(&mut tree, &text, &session))
            .unwrap_or_else(|| SKIPPED.to_owned());
        if let Some(s) = out.last_mut() {
            s.push(line);
        }
    }
    Ok(out)
}

/// A row's entry as text, from `event_json` or decompressed from `event_zstd`, or `None`
/// for one held elsewhere or larger than [`MAX_EVENT_BYTES`].
fn entry(text: ValueRef<'_>, zstd: ValueRef<'_>) -> Option<String> {
    match (text, zstd) {
        (ValueRef::Text(t), _) if t.len() <= MAX_EVENT_BYTES => String::from_utf8(t.to_vec()).ok(),
        (ValueRef::Null, ValueRef::Blob(b)) if b.len() <= MAX_EVENT_BYTES => {
            let decoder = ruzstd::decoding::StreamingDecoder::new(b).ok()?;
            let mut out = Vec::new();
            decoder
                .take(MAX_EVENT_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .ok()?;
            (out.len() <= MAX_EVENT_BYTES)
                .then(|| String::from_utf8(out).ok())
                .flatten()
        }
        _ => None,
    }
}

/// The Claude Code record for entry `text` of session `session`, or `None` for one to
/// count as skipped. A reply also names its session and, as its message id, its uuid, as
/// a Claude Code reply does, so that `models` prices it.
fn line(tree: &mut crate::pi::Tree, text: &str, session: &str) -> Option<String> {
    let copy = serde_json::from_str::<Value>(text).ok().and_then(|v| {
        v.get("supersedesEntryId")
            .is_some_and(Value::is_string)
            .then(|| v.get("timestamp").cloned().unwrap_or(Value::Null))
    });
    let read = tree.read(text)?;
    if let Some(ts) = copy {
        return Some(json!({"type": "openclaw", "timestamp": ts}).to_string());
    }
    let v: Value = serde_json::from_str(&read.line).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("assistant") {
        return Some(read.line);
    }
    let field = |path: &str| v.pointer(path).cloned().unwrap_or(Value::Null);
    // Written as text: `model` must come first in the message, where the scan looks for a
    // reply's model, and a JSON object would sort its keys.
    Some(format!(
        "{{\"type\":\"assistant\",\"uuid\":{uuid},\"sessionId\":{},\"message\":{{\"model\":{},\"id\":{uuid},\"role\":\"assistant\",\"content\":{},\"usage\":{}}},\"timestamp\":{}}}",
        Value::from(session),
        field("/message/model"),
        field("/message/content"),
        field("/message/usage"),
        field("/timestamp"),
        uuid = field("/uuid"),
    ))
}
