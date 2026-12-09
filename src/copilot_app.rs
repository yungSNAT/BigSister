//! Read-only GitHub Copilot App SQLite transcript adapter.
//!
//! Uses [`crate::sqlite_snapshot::open_snapshot`] so no lock is taken and no
//! WAL/SHM file is created beside a live Copilot App database. Performs
//! read-only schema detection via `sqlite_master`, executes fixed queries with
//! bound parameters and pre-allocation byte limits, reconciles repeated
//! cumulative snapshots per `(session_id, turn_id)` across all databases under
//! a root, keeps unknown models as `"unknown"`, and omits absent token counters.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, normalize_epoch_i64,
};
use crate::sqlite_snapshot::{MAX_SQLITE_BYTES, open_snapshot};

#[cfg(test)]
#[path = "copilot_app_tests.rs"]
mod tests;

/// Maximum per-row JSON payload size processed from SQLite (1 MiB).
const MAX_ROW_BYTES: usize = 1024 * 1024;
/// Maximum byte length for `session_id` and `turn_id` columns.
const MAX_ID_BYTES: usize = 256;
/// Maximum rows queried per database before failing closed on truncation.
const MAX_ROWS_PER_DB: usize = 65_536;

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

#[derive(Default)]
struct CounterStamps {
    record: Option<Timestamp>,
    input: Option<Timestamp>,
    output: Option<Timestamp>,
    cache_read: Option<Timestamp>,
    cache_write: Option<Timestamp>,
}

#[derive(Default)]
struct ReconcileState {
    merged: HashMap<(String, String), (CounterStamps, MergedRecord)>,
    order: Vec<(String, String)>,
    skipped: u64,
    seq: usize,
}

impl ReconcileState {
    fn finish(mut self) -> AppSession {
        let mut lines = Vec::new();
        for key in self.order {
            if let Some((_, rec)) = self.merged.remove(&key) {
                rec.emit(key.1, &key.0, &mut lines);
            }
        }
        AppSession {
            lines,
            skipped: self.skipped,
        }
    }
}

struct QueryCaps {
    max_row_bytes: usize,
    max_rows: usize,
    max_keys: usize,
}

/// Discovers and reads all SQLite databases under `root`, reconciling repeated
/// `(session_id, turn_id)` snapshots across databases whilst isolating per-DB errors.
pub fn read_root(root: &Path) -> Vec<Result<AppSession, String>> {
    let mut dbs = Vec::new();
    collect_db_files(root, 0, &mut dbs);
    dbs.sort();
    let mut state = ReconcileState::default();
    let mut results = Vec::new();
    let mut any_ok = false;
    let caps = QueryCaps {
        max_row_bytes: MAX_ROW_BYTES,
        max_rows: MAX_ROWS_PER_DB,
        max_keys: MAX_TRACKED_KEYS,
    };
    for db in dbs {
        match fold_db(&db, &mut state, &caps) {
            Ok(()) => any_ok = true,
            Err(e) => results.push(Err(e)),
        }
    }
    if any_ok {
        results.push(Ok(state.finish()));
    }
    results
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
    let mut state = ReconcileState::default();
    let caps = QueryCaps {
        max_row_bytes: MAX_ROW_BYTES,
        max_rows: MAX_ROWS_PER_DB,
        max_keys: MAX_TRACKED_KEYS,
    };
    fold_db(db, &mut state, &caps)?;
    Ok(state.finish())
}

fn fold_db(db: &Path, state: &mut ReconcileState, caps: &QueryCaps) -> Result<(), String> {
    let conn = open_snapshot(db, &ALLOWED_TABLES, "Copilot App", Some(MAX_SQLITE_BYTES))?;
    let tables = detect_tables(&conn)?;
    let sql = if tables.contains("chat_turns") {
        "SELECT session_id, turn_id, created_at, data FROM chat_turns \
         ORDER BY created_at, turn_id LIMIT ?1"
    } else if tables.contains("messages") {
        "SELECT session_id, id, created_at, data FROM messages \
         ORDER BY created_at, id LIMIT ?1"
    } else {
        return Err(
            "Copilot App database has no supported chat_turns or messages table".to_owned(),
        );
    };
    query_turns_capped(&conn, sql, state, caps)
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

fn bounded_text(val: ValueRef<'_>, limit: usize) -> Result<Option<String>, rusqlite::Error> {
    match val {
        ValueRef::Text(bytes) if bytes.len() <= limit => {
            Ok(std::str::from_utf8(bytes).ok().map(str::to_owned))
        }
        _ => Ok(None),
    }
}

fn query_turns_capped(
    conn: &Connection,
    sql: &str,
    state: &mut ReconcileState,
    caps: &QueryCaps,
) -> Result<(), String> {
    let mut stmt = conn.prepare(sql).map_err(|_| {
        "Copilot App database schema is incompatible with supported columns".to_owned()
    })?;
    let limit_param = i64::try_from(caps.max_rows.saturating_add(1)).unwrap_or(i64::MAX);
    let mut rows = stmt
        .query(params![limit_param])
        .map_err(|_| "Copilot App query failed on table schema".to_owned())?;
    let mut seen = 0usize;
    let mut staged = Vec::new();
    let mut local_skipped = 0u64;
    while let Some(row) = rows
        .next()
        .map_err(|_| "Copilot App query failed on table schema".to_owned())?
    {
        seen += 1;
        if seen > caps.max_rows {
            return Err(
                "Copilot App database exceeds the row safety cap; results would be truncated"
                    .to_owned(),
            );
        }
        let sid = bounded_text(row.get_ref_unwrap(0), MAX_ID_BYTES).unwrap_or(None);
        let tid = bounded_text(row.get_ref_unwrap(1), MAX_ID_BYTES).unwrap_or(None);
        let created_at = row.get::<_, Option<i64>>(2).ok().flatten();
        let data = bounded_text(row.get_ref_unwrap(3), caps.max_row_bytes).unwrap_or(None);
        let (Some(session_id), Some(turn_id), Some(data)) = (sid, tid, data) else {
            local_skipped += 1;
            continue;
        };
        staged.push((session_id, turn_id, created_at, data));
    }
    state.skipped += local_skipped;
    for (session_id, turn_id, created_at, data) in staged {
        state.skipped += fold_row(
            &session_id,
            &turn_id,
            created_at,
            &data,
            caps.max_keys,
            state,
        );
    }
    Ok(())
}

fn fold_row(
    session_id: &str,
    turn_id: &str,
    created_at: Option<i64>,
    data: &str,
    max_keys: usize,
    state: &mut ReconcileState,
) -> u64 {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(data) else {
        return 1;
    };
    let v = Value::Object(map);
    let idx = state.seq;
    state.seq += 1;
    let key = (session_id.to_owned(), turn_id.to_owned());
    if !state.merged.contains_key(&key) {
        if state.merged.len() >= max_keys {
            return 1;
        }
        state.order.push(key.clone());
        state.merged.insert(
            key.clone(),
            (CounterStamps::default(), MergedRecord::default()),
        );
    }
    let model = extract_model(&v);
    let ts = row_timestamp(&v, created_at);
    let parsed_ts = ts.as_str().and_then(|s| s.parse::<Timestamp>().ok());
    let usage = extract_row_usage(&v);
    let tools = extract_tool_uses(&v, idx, "copilot_app");
    let (stamps, rec) = state.merged.get_mut(&key).expect("inserted");
    let is_older = matches!((stamps.record, parsed_ts), (Some(p), Some(n)) if n < p);
    let rec_ts = if is_older {
        Value::Null
    } else {
        if parsed_ts.is_some() {
            stamps.record = parsed_ts;
        }
        ts
    };
    rec.update(idx, model, rec_ts, None, tools);
    if let Some(u) = usage {
        merge_usage(&mut rec.usage, stamps, u, parsed_ts);
    }
    0
}

fn merge_usage(
    dst: &mut TokenCounts,
    stamps: &mut CounterStamps,
    u: TokenCounts,
    ts: Option<Timestamp>,
) {
    merge_counter(&mut dst.input, &mut stamps.input, u.input, ts);
    merge_counter(&mut dst.output, &mut stamps.output, u.output, ts);
    merge_counter(
        &mut dst.cache_read,
        &mut stamps.cache_read,
        u.cache_read,
        ts,
    );
    merge_counter(
        &mut dst.cache_write,
        &mut stamps.cache_write,
        u.cache_write,
        ts,
    );
}

fn merge_counter(
    slot: &mut Option<u64>,
    slot_ts: &mut Option<Timestamp>,
    val: Option<u64>,
    ts: Option<Timestamp>,
) {
    let Some(v) = val else {
        return;
    };
    let stale = matches!((*slot_ts, ts), (Some(p), Some(n)) if n < p)
        || (slot_ts.is_some() && ts.is_none());
    if slot.is_none() || !stale {
        *slot = Some(v);
        if ts.is_some() {
            *slot_ts = ts;
        }
    }
}

fn row_timestamp(v: &Value, created_at: Option<i64>) -> Value {
    let ts = extract_timestamp(v);
    if !ts.is_null() {
        return ts;
    }
    created_at
        .and_then(normalize_epoch_i64)
        .map_or(Value::Null, Value::String)
}

fn extract_row_usage(v: &Value) -> Option<TokenCounts> {
    let mut merged = TokenCounts::default();
    if let Some(top) = v.as_object().and_then(extract_counts_from_obj) {
        merged.merge_latest(top);
    }
    if let Some(u) = v
        .get("usage")
        .and_then(Value::as_object)
        .and_then(extract_counts_from_obj)
    {
        merged.merge_latest(u);
    }
    (!merged.is_empty()).then_some(merged)
}
