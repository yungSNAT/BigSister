//! Hermes Agent's and Reformed Agent's token usage, read from their SQLite session
//! stores and rewritten into the Claude Code records the detectors read.
//!
//! Hermes Agent (<https://github.com/NousResearch/hermes-agent>) keeps sessions in
//! `state.db` in its home (`~/.hermes`, or `%LOCALAPPDATA%\hermes` on Windows), and each
//! named profile in `profiles/<name>/state.db`. Its `sessions` table holds each session's
//! model and token totals, with `input_tokens` excluding cached input
//! (`persistence/sqlite/_schema_ddl.py`, `agent/usage_pricing.py`). Reformed Agent
//! (<https://github.com/yungSNAT/reformed-agent>), its Rust rewrite, keeps `sessions.db`
//! with a `request_usage` table holding each model call's usage, with `prompt_tokens`
//! including cached input read and written (`crates/hermes-core/src/types.rs`,
//! `crates/hermes-agent/src/provider/anthropic.rs`), and each profile in
//! `profiles/<name>/sessions.db` (`crates/hermes-cli/src/profiles.rs`,
//! `crates/hermes-agent/src/session_persistence.rs`).
//!
//! A Hermes session becomes one Claude `assistant` record holding its totals, and a
//! Reformed Agent model call one such record; messages are not read, so the records hold
//! no tool calls. Only the usage tables are queried, with fixed SQL, and SQLite refuses a
//! read of any other. The file is copied into memory with ordinary reads and checked, and
//! the copy is queried, so that no lock is taken and no file beside it is opened, written
//! or created. A row whose id is not UTF-8 text of at most [`MAX_ID_BYTES`] bytes, or
//! whose model is neither null (read as `unknown`) nor such text, counts as a skipped
//! line; a token count that is missing, null or negative is left out.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value, json};

use crate::detectors::startup::SUM_OF_CALLS;

#[cfg(test)]
#[path = "hermes_tests.rs"]
mod tests;

/// The tables `bigsister` reads. SQLite refuses a read of any other, among them those
/// holding message text.
const TABLES: [&str; 3] = ["sqlite_master", "sessions", "request_usage"];

/// Maximum byte length of a session id or model name read.
const MAX_ID_BYTES: usize = 256;

/// The line standing for a row that cannot be read: it does not end in `}`, so the scan
/// counts it as a skipped line, and it holds no row content.
const SKIPPED: &str = "(Hermes Agent row that cannot be read)";

/// Each session store under `root`, with its sessions as Claude Code records, one
/// `Vec` of lines a session, or why the store cannot be read. A store not there is left
/// out, so a folder without one gives none. `seen` holds the ids of the Hermes Agent
/// sessions read so far in the scan: one copied into another store, here or in another
/// home, counts in the first store read.
pub fn read_root(root: &Path, seen: &mut HashSet<String>) -> Vec<crate::sqlite_snapshot::Store> {
    let mut homes = vec![root.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(root.join("profiles")) {
        let mut profiles: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        profiles.sort();
        homes.extend(profiles);
    }
    homes
        .iter()
        .flat_map(|home| [home.join("state.db"), home.join("sessions.db")])
        .filter(|db| std::fs::symlink_metadata(db).is_ok())
        .map(|db| {
            let read = read(&db, seen);
            (db, read)
        })
        .collect()
}

/// The sessions in store `db`, leaving out a Hermes Agent store's sessions whose ids are
/// in `seen` and adding the rest's once the whole store reads. A Reformed Agent store is
/// not checked against `seen`: a session imported from Hermes Agent holds there only the
/// calls made after the import.
///
/// # Errors
/// When the database cannot be read, changed whilst it was copied, has a write-ahead log
/// or a journal holding records, fails SQLite's quick check, or cannot be queried, as
/// when it has neither usage table. The reason holds no table content: a query error is
/// named only as such, since SQLite's message can quote a row's value.
fn read(db: &Path, seen: &mut HashSet<String>) -> Result<Vec<Vec<String>>, String> {
    let reformed = db.file_name().is_some_and(|n| n == "sessions.db");
    let product = if reformed {
        "Reformed Agent"
    } else {
        "Hermes Agent"
    };
    let conn = crate::sqlite_snapshot::open_snapshot_limited(db, &TABLES, product)?;
    let none = HashSet::new();
    let (found, ids) = sessions(&conn, if reformed { &none } else { seen })
        .map_err(|_| format!("{product}'s tables cannot be read as {product} writes them"))?;
    if !reformed {
        seen.extend(ids);
    }
    Ok(found)
}

/// The query of the store's usage table and its columns: Reformed Agent's per-call rows,
/// or else Hermes Agent's per-session totals. `SELECT *` and columns found by name let a
/// store with fewer or more columns be read.
fn usage_table(conn: &Connection) -> rusqlite::Result<(&'static str, Columns)> {
    let has = |table: &str| {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |_| Ok(()),
        )
        .is_ok()
    };
    if has("request_usage") {
        Ok((
            "SELECT * FROM request_usage ORDER BY session_id, id",
            Columns::REFORMED,
        ))
    } else if has("sessions") {
        Ok((
            "SELECT * FROM sessions ORDER BY started_at, id",
            Columns::HERMES,
        ))
    } else {
        Err(rusqlite::Error::QueryReturnedNoRows)
    }
}

/// The sessions whose ids are not in `seen`, and their ids.
fn sessions(
    conn: &Connection,
    seen: &HashSet<String>,
) -> rusqlite::Result<(Vec<Vec<String>>, HashSet<String>)> {
    let (sql, columns) = usage_table(conn)?;
    let mut stmt = conn.prepare(sql)?;
    let index = |name: &str| stmt.column_index(name).ok();
    let at = Indexes {
        session: index(columns.session),
        model: index("model"),
        time: index(columns.time),
        row: columns.row.and_then(index),
        tokens: columns.tokens.map(|(column, _)| index(column)),
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut ids = HashSet::new();
    let mut current: Option<String> = None;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let Some((session, line)) = record(row, &at, &columns) else {
            match out.last_mut() {
                Some(s) => s.push(SKIPPED.to_owned()),
                None => out.push(vec![SKIPPED.to_owned()]),
            }
            continue;
        };
        if current.as_deref() != Some(session.as_str()) {
            if seen.contains(&session) || !ids.insert(session.clone()) {
                current = None;
                continue;
            }
            current = Some(session);
            out.push(Vec::new());
        }
        if let Some(s) = out.last_mut() {
            s.push(line);
        }
    }
    Ok((out, ids))
}

/// The column names of one store's usage table.
struct Columns {
    session: &'static str,
    time: &'static str,
    /// The per-call row id, for a table holding several rows a session.
    row: Option<&'static str>,
    /// Each token column and the Claude field it becomes, in Claude's order.
    tokens: [(&'static str, &'static str); 4],
    /// Whether the input count includes cached input, to be taken out.
    input_includes_cache: bool,
}

impl Columns {
    const HERMES: Self = Self {
        session: "id",
        time: "started_at",
        row: None,
        tokens: [
            ("input_tokens", "input_tokens"),
            ("cache_write_tokens", "cache_creation_input_tokens"),
            ("cache_read_tokens", "cache_read_input_tokens"),
            ("output_tokens", "output_tokens"),
        ],
        input_includes_cache: false,
    };
    const REFORMED: Self = Self {
        session: "session_id",
        time: "created_at",
        row: Some("id"),
        tokens: [
            ("prompt_tokens", "input_tokens"),
            ("cache_write_tokens", "cache_creation_input_tokens"),
            ("cache_read_tokens", "cache_read_input_tokens"),
            ("completion_tokens", "output_tokens"),
        ],
        input_includes_cache: true,
    };
}

/// Where each column used sits in a row, when the table has it.
struct Indexes {
    session: Option<usize>,
    model: Option<usize>,
    time: Option<usize>,
    row: Option<usize>,
    tokens: [Option<usize>; 4],
}

/// The session id and Claude `assistant` record of usage row `row`, or `None` for a row
/// whose session id or model cannot be read.
fn record(row: &Row<'_>, at: &Indexes, columns: &Columns) -> Option<(String, String)> {
    let text = |i: Option<usize>| -> Option<Option<String>> {
        match i.map(|i| row.get_ref(i)) {
            None | Some(Ok(ValueRef::Null)) => Some(None),
            Some(Ok(ValueRef::Text(t))) if t.len() <= MAX_ID_BYTES => {
                std::str::from_utf8(t).ok().map(|s| Some(s.to_owned()))
            }
            _ => None,
        }
    };
    let session = text(at.session)??;
    let model = text(at.model)?.unwrap_or_else(|| "unknown".to_owned());
    let count = |i: Option<usize>| {
        i.and_then(|i| row.get_ref(i).ok())
            .and_then(|v| v.as_i64().ok())
            .and_then(|n| u64::try_from(n).ok())
    };
    let mut counts = at.tokens.map(count);
    if columns.input_includes_cache {
        let cached = counts[1].unwrap_or(0) + counts[2].unwrap_or(0);
        counts[0] = counts[0].map(|n| n.saturating_sub(cached));
    }
    let mut usage = Map::new();
    for ((_, claude), n) in columns.tokens.iter().zip(counts) {
        if let Some(n) = n {
            usage.insert((*claude).to_owned(), Value::from(n));
        }
    }
    if columns.row.is_none() {
        usage.insert(SUM_OF_CALLS.to_owned(), Value::Bool(true));
    }
    let uuid = match at.row.and_then(|i| row.get_ref(i).ok()?.as_i64().ok()) {
        Some(id) => format!("{session}#{id}"),
        None => session.clone(),
    };
    let ts = time(at.time.and_then(|i| row.get_ref(i).ok()));
    // Written as text: `model` must come first in the message, where the scan looks for
    // a reply's model, and a JSON object would sort its keys.
    let line = format!(
        "{{\"type\":\"assistant\",\"uuid\":{uuid},\"sessionId\":{},\"message\":{{\"model\":{},\"id\":{uuid},\"role\":\"assistant\",\"content\":[],\"usage\":{}}},\"timestamp\":{ts}}}",
        Value::from(session.as_str()),
        Value::from(model),
        Value::Object(usage),
        uuid = Value::from(uuid),
    );
    Some((session, line))
}

/// An RFC 3339 time from seconds since 1970 or RFC 3339 text, or null for another value.
fn time(v: Option<ValueRef<'_>>) -> Value {
    let t = match v {
        Some(ValueRef::Real(s)) => Timestamp::from_microsecond((s * 1e6) as i64).ok(),
        Some(ValueRef::Integer(s)) => Timestamp::from_second(s).ok(),
        Some(ValueRef::Text(t)) => std::str::from_utf8(t).ok().and_then(|s| s.parse().ok()),
        _ => None,
    };
    t.map_or(Value::Null, |t| json!(format!("{t:.3}")))
}
