//! Read-only GitHub Copilot App SQLite transcript adapter.
//!
//! Uses [`crate::sqlite_snapshot::open_snapshot`] so no lock is taken and no
//! WAL/SHM file is created beside a live Copilot App database. Performs
//! read-only schema detection via `sqlite_master`, executes fixed queries with
//! bound parameters and per-record size limits, reconciles repeated cumulative
//! snapshots per `(session_id, turn_id)`, keeps unknown models as `"unknown"`,
//! and omits absent token counters.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses,
};
use crate::sqlite_snapshot::open_snapshot;

#[cfg(test)]
#[path = "copilot_app_tests.rs"]
mod tests;

/// Maximum per-row JSON payload size processed from SQLite (1 MiB).
const MAX_ROW_BYTES: usize = 1024 * 1024;
/// Maximum rows queried per database to bound memory and runtime.
const MAX_ROWS_PER_DB: i64 = 65_536;

/// Strictly allowlisted tables permitted by the SQLite authorizer.
const ALLOWED_TABLES: [&str; 5] = [
    "sqlite_master",
    "chat_sessions",
    "chat_turns",
    "sessions",
    "messages",
];

/// Reconciled Copilot App database result.
pub struct AppSession {
    pub lines: Vec<String>,
    pub skipped: u64,
}

/// Discovers and reads all SQLite databases directly or nested under `root`.
/// Failures are isolated per database so one unavailable DB never aborts others.
pub fn read_root(root: &Path) -> Vec<Result<AppSession, String>> {
    let mut dbs = Vec::new();
    collect_db_files(root, 0, &mut dbs);
    dbs.sort();
    dbs.into_iter().map(|p| read_db(&p)).collect()
}

fn collect_db_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(meta) = std::fs::symlink_metadata(&path)
            .ok()
            .filter(|m| !m.file_type().is_symlink())
        else {
            continue;
        };
        if meta.is_dir() {
            collect_db_files(&path, depth + 1, out);
        } else if meta.is_file() && is_sqlite_file(&path) {
            out.push(path);
        }
    }
}

fn is_sqlite_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("db") || e.eq_ignore_ascii_case("sqlite"))
}

/// Reads and reconciles one Copilot App SQLite database using an in-memory snapshot.
pub fn read_db(db: &Path) -> Result<AppSession, String> {
    let conn = open_snapshot(db, &ALLOWED_TABLES, "Copilot App")?;
    let tables = detect_tables(&conn)?;
    if tables.contains("chat_turns") {
        query_turns(
            &conn,
            "SELECT session_id, turn_id, created_at, data FROM chat_turns \
             ORDER BY created_at, turn_id LIMIT ?1",
        )
    } else if tables.contains("messages") {
        query_turns(
            &conn,
            "SELECT session_id, id, created_at, data FROM messages \
             ORDER BY created_at, id LIMIT ?1",
        )
    } else {
        Err("Copilot App database has no supported chat_turns or messages table".to_owned())
    }
}

fn detect_tables(conn: &Connection) -> Result<HashSet<String>, String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut out = HashSet::new();
    for r in rows {
        out.insert(r.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

fn query_turns(conn: &Connection, sql: &str) -> Result<AppSession, String> {
    query_turns_capped(conn, sql, MAX_ROW_BYTES, MAX_TRACKED_KEYS)
}

fn query_turns_capped(
    conn: &Connection,
    sql: &str,
    max_row_bytes: usize,
    max_keys: usize,
) -> Result<AppSession, String> {
    let mut stmt = conn.prepare(sql).map_err(|_| {
        "Copilot App database schema is incompatible with supported columns".to_owned()
    })?;
    let rows = stmt
        .query_map(params![MAX_ROWS_PER_DB], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|_| "Copilot App query failed on table schema".to_owned())?;

    let mut merged: HashMap<(String, String), MergedRecord> = HashMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    let mut skipped = 0u64;
    for (idx, row) in rows.enumerate() {
        let Ok((session_id, turn_id, created_at, data)) = row else {
            skipped += 1;
            continue;
        };
        if data.len() > max_row_bytes {
            skipped += 1;
            continue;
        }
        skipped += fold_row(
            idx,
            &session_id,
            &turn_id,
            created_at,
            &data,
            max_keys,
            &mut merged,
            &mut order,
        );
    }
    let mut lines = Vec::new();
    for key in order {
        if let Some(rec) = merged.remove(&key) {
            rec.emit(key.1, &key.0, &mut lines);
        }
    }
    Ok(AppSession { lines, skipped })
}

#[allow(clippy::too_many_arguments)]
fn fold_row(
    idx: usize,
    session_id: &str,
    turn_id: &str,
    created_at: Option<i64>,
    data: &str,
    max_keys: usize,
    merged: &mut HashMap<(String, String), MergedRecord>,
    order: &mut Vec<(String, String)>,
) -> u64 {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(data) else {
        return 1;
    };
    let v = Value::Object(map);
    let key = (session_id.to_owned(), turn_id.to_owned());
    if !merged.contains_key(&key) {
        if merged.len() >= max_keys {
            return 1;
        }
        order.push(key.clone());
        merged.insert(key.clone(), MergedRecord::default());
    }
    let model = extract_model(&v);
    let ts = row_timestamp(&v, created_at);
    let usage = extract_row_usage(&v);
    let tools = extract_tool_uses(&v, idx, "copilot_app");
    merged
        .get_mut(&key)
        .expect("inserted")
        .update(idx, model, ts, usage, tools);
    0
}

fn row_timestamp(v: &Value, created_at: Option<i64>) -> Value {
    let ts = extract_timestamp(v);
    if !ts.is_null() {
        return ts;
    }
    if let Some(ms) = created_at
        && let Ok(t) = Timestamp::from_millisecond(ms)
    {
        return json!(t.to_string());
    }
    Value::Null
}

fn extract_row_usage(v: &Value) -> Option<TokenCounts> {
    if let Some(u) = v.get("usage").and_then(Value::as_object)
        && let Some(c) = extract_counts_from_obj(u)
    {
        return Some(c);
    }
    v.as_object().and_then(extract_counts_from_obj)
}
