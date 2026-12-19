use std::path::PathBuf;
use std::time::SystemTime;

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::*;

/// A fresh, empty temporary folder for test `tag`.
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-hermes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

/// A Hermes Agent `state.db` with sessions table `schema` and synthetic `rows`.
fn hermes_db(path: &Path, schema: &str, rows: &str) {
    let c = Connection::open(path).expect("open");
    c.execute_batch(&format!(
        "{schema}; CREATE TABLE messages (session_id TEXT, content TEXT);
         INSERT INTO messages VALUES ('s1', 'SENTINEL_MESSAGE'); {rows}"
    ))
    .expect("seed");
}

const SESSIONS: &str = "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, model TEXT, \
     system_prompt TEXT, title TEXT, started_at REAL NOT NULL, input_tokens INTEGER DEFAULT 0, \
     output_tokens INTEGER DEFAULT 0, cache_read_tokens INTEGER DEFAULT 0, \
     cache_write_tokens INTEGER DEFAULT 0, reasoning_tokens INTEGER DEFAULT 0)";

fn parsed(line: &str) -> Value {
    serde_json::from_str(line).expect("JSON record")
}

fn only_ok(root: &Path) -> Vec<Vec<String>> {
    let mut read = read_root(root);
    assert_eq!(read.len(), 1, "one store");
    read.remove(0).1.expect("readable")
}

#[test]
fn a_hermes_session_becomes_one_reply_with_its_totals() {
    let dir = temp_dir("normal");
    hermes_db(
        &dir.join("state.db"),
        SESSIONS,
        "INSERT INTO sessions VALUES ('s1', 'cli', 'claude-haiku-5-5', 'SENTINEL_PROMPT', \
         'SENTINEL_TITLE', 1765000000.5, 100, 20, 300, 40, 7);
         INSERT INTO sessions VALUES ('s2', 'cli', NULL, NULL, NULL, 1765000100, 1, 2, 0, 0, 0);",
    );
    let sessions = only_ok(&dir);
    assert_eq!(sessions.len(), 2);
    let first = &sessions[0][0];
    assert!(first.contains("\"message\":{\"model\":\"claude-haiku-5-5\""));
    let v = parsed(first);
    assert_eq!(v["type"], "assistant");
    assert_eq!(v["sessionId"], "s1");
    assert_eq!(v["timestamp"], "2025-12-06T05:46:40.500Z");
    assert_eq!(
        v["message"]["usage"],
        json!({"input_tokens": 100, "cache_creation_input_tokens": 40,
               "cache_read_input_tokens": 300, "output_tokens": 20})
    );
    assert_eq!(v["message"]["content"], json!([]));
    assert_eq!(parsed(&sessions[1][0])["message"]["model"], "unknown");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_empty_store_gives_no_sessions() {
    let dir = temp_dir("empty");
    hermes_db(&dir.join("state.db"), SESSIONS, "");
    assert!(only_ok(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unreadable_row_counts_as_a_skipped_line() {
    let dir = temp_dir("malformed");
    let long_model = "m".repeat(MAX_ID_BYTES + 1);
    hermes_db(&dir.join("state.db"), SESSIONS, "");
    let c = Connection::open(dir.join("state.db")).expect("open");
    for (id, model, at) in [
        (Value::Null, "m", 0.5),
        (Value::from("s1"), "m", 1.0),
        (Value::Null, "m", 2.0),
        (Value::from("s3"), long_model.as_str(), 3.0),
    ] {
        c.execute(
            "INSERT INTO sessions (id, model, started_at, input_tokens) VALUES (?1, ?2, ?3, 5)",
            params![id.as_str(), model, at],
        )
        .expect("insert");
    }
    c.execute(
        "INSERT INTO sessions (id, model, started_at) VALUES (X'00FF', 'm', 4.0)",
        [],
    )
    .expect("blob id");
    drop(c);
    let sessions = only_ok(&dir);
    // A first row that cannot be read stands alone.
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0], [SKIPPED.to_owned()]);
    assert!(sessions[1][0].ends_with('}'));
    assert_eq!(
        sessions[1][1..],
        [SKIPPED.to_owned(), SKIPPED.to_owned(), SKIPPED.to_owned()]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_or_null_token_count_is_left_out() {
    let dir = temp_dir("optional");
    // An older store without the cache-write column, a null output count, a start time in
    // whole seconds and one that is not a time.
    hermes_db(
        &dir.join("state.db"),
        "CREATE TABLE sessions (id TEXT, model TEXT, started_at INTEGER, input_tokens INTEGER, \
         output_tokens INTEGER, cache_read_tokens INTEGER, extra_unknown TEXT)",
        "INSERT INTO sessions VALUES ('s1', 'm', 1765000000, 10, NULL, -3, 'x');
         INSERT INTO sessions VALUES ('s2', 'm', X'01', 1, 1, 1, 'x');",
    );
    let sessions = only_ok(&dir);
    let first = parsed(&sessions[0][0]);
    assert_eq!(first["message"]["usage"], json!({"input_tokens": 10}));
    assert_eq!(first["timestamp"], "2025-12-06T05:46:40.000Z");
    assert_eq!(parsed(&sessions[1][0])["timestamp"], Value::Null);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_finds_nothing_in_an_empty_or_missing_folder() {
    let dir = temp_dir("nothing");
    assert!(read_root(&dir).is_empty());
    std::fs::create_dir_all(dir.join("profiles/p")).expect("profile");
    assert!(read_root(&dir).is_empty());
    assert!(read_root(&dir.join("missing")).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reformed_calls_take_cached_input_out_and_a_copied_session_counts_once() {
    let dir = temp_dir("reformed");
    hermes_db(
        &dir.join("state.db"),
        SESSIONS,
        "INSERT INTO sessions VALUES ('shared', 'cli', 'm', NULL, NULL, 1, 9, 9, 0, 0, 0);",
    );
    std::fs::create_dir_all(dir.join("profiles/work")).expect("profile");
    hermes_db(
        &dir.join("profiles/work/state.db"),
        SESSIONS,
        "INSERT INTO sessions VALUES ('w1', 'cli', 'm', NULL, NULL, 2, 1, 1, 0, 0, 0);",
    );
    let c = Connection::open(dir.join("sessions.db")).expect("open");
    c.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, created_at TEXT);
         CREATE TABLE request_usage (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT,
           provider TEXT, model TEXT, prompt_tokens INTEGER, completion_tokens INTEGER,
           cache_read_tokens INTEGER, cache_write_tokens INTEGER, created_at TEXT);
         INSERT INTO request_usage (session_id, model, prompt_tokens, completion_tokens,
           cache_read_tokens, cache_write_tokens, created_at)
           VALUES ('r1', 'gpt-5.5', 1200, 300, 800, 400, '2026-12-01T00:00:00Z'),
                  ('r1', 'gpt-5.5', 2000, 500, 1800, 0, '2026-12-01T00:01:00Z'),
                  ('shared', 'gpt-5.5', 5, 5, 0, 0, '2026-12-01T00:02:00Z');",
    )
    .expect("seed");
    drop(c);
    let read = read_root(&dir);
    let names: Vec<String> = read
        .iter()
        .map(|(p, _)| p.strip_prefix(&dir).expect("inside").display().to_string())
        .collect();
    assert_eq!(names.len(), 3);
    let ok: Vec<Vec<Vec<String>>> = read.into_iter().map(|(_, r)| r.expect("ok")).collect();
    // state.db first, so its copy of `shared` is the one kept.
    assert_eq!(parsed(&ok[0][0][0])["sessionId"], "shared");
    assert_eq!(ok[1].len(), 1, "sessions.db keeps r1 only");
    let calls: Vec<Value> = ok[1][0].iter().map(|l| parsed(l)).collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["uuid"], "r1#1");
    assert_eq!(
        calls[0]["message"]["usage"],
        json!({"input_tokens": 0, "cache_creation_input_tokens": 400,
               "cache_read_input_tokens": 800, "output_tokens": 300})
    );
    assert_eq!(calls[1]["message"]["usage"]["input_tokens"], 200);
    assert_eq!(calls[1]["timestamp"], "2026-12-01T00:01:00.000Z");
    assert_eq!(parsed(&ok[2][0][0])["sessionId"], "w1");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_session_text_reaches_the_records() {
    let dir = temp_dir("private");
    hermes_db(
        &dir.join("state.db"),
        SESSIONS,
        "INSERT INTO sessions VALUES ('s1', 'cli', 'm', 'SENTINEL_PROMPT', 'SENTINEL_TITLE', \
         1, 1, 1, 0, 0, 0);",
    );
    let text = format!("{:?}", only_ok(&dir));
    assert!(!text.contains("SENTINEL"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every file's name, size, bytes and modification time in `dir`.
fn listing(dir: &Path) -> Vec<(String, Vec<u8>, SystemTime)> {
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .expect("list")
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            let p = e.path();
            let modified = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .expect("time");
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(&p).expect("bytes"),
                modified,
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn reading_leaves_the_store_and_its_folder_unchanged() {
    let dir = temp_dir("readonly");
    hermes_db(
        &dir.join("state.db"),
        SESSIONS,
        "INSERT INTO sessions VALUES ('s1', 'cli', 'm', NULL, NULL, 1, 1, 1, 0, 0, 0);",
    );
    let before = listing(&dir);
    assert_eq!(only_ok(&dir).len(), 1);
    assert_eq!(listing(&dir), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_reader_holds_no_write_delete_or_network_call() {
    for (name, source) in [
        ("hermes.rs", include_str!("hermes.rs")),
        ("openclaw.rs", include_str!("openclaw.rs")),
    ] {
        for call in [
            concat!("std::", "net"),
            concat!("Tcp", "Stream"),
            concat!("Udp", "Socket"),
            concat!("fs::", "write"),
            concat!("File::", "create"),
            concat!("Open", "Options"),
            concat!("remove_", "file"),
            concat!("remove_", "dir"),
            concat!("fs::", "rename"),
            concat!(".exe", "cute"),
            concat!("Command::", "new"),
            concat!("Connection::", "open"),
        ] {
            assert!(!source.contains(call), "{name} holds {call}");
        }
    }
}

#[test]
fn a_damaged_store_is_unreadable_not_a_panic() {
    let dir = temp_dir("damaged");
    std::fs::write(dir.join("state.db"), vec![0xA5; 8192]).expect("write");
    let read = read_root(&dir);
    assert_eq!(read.len(), 1);
    assert!(read[0].1.is_err());
    // A store with neither usage table is unreadable too, naming no content.
    std::fs::remove_file(dir.join("state.db")).expect("remove");
    let c = Connection::open(dir.join("state.db")).expect("open");
    c.execute_batch("CREATE TABLE other (x TEXT); INSERT INTO other VALUES ('SENTINEL');")
        .expect("seed");
    drop(c);
    let err = read_root(&dir).remove(0).1.expect_err("no usage table");
    assert!(!err.contains("SENTINEL"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_row_sqlite_fails_to_read_makes_the_store_unreadable_with_its_reason() {
    let dir = temp_dir("overflow");
    // A column computed as each row is read, failing on the row stored.
    hermes_db(
        &dir.join("state.db"),
        "CREATE TABLE sessions (id TEXT, model TEXT, started_at REAL, n)",
        "INSERT INTO sessions VALUES ('SENTINEL_ID', 'm', 1, -9223372036854775808);
         ALTER TABLE sessions ADD COLUMN input_tokens GENERATED ALWAYS AS (abs(n));",
    );
    let err = read_root(&dir).remove(0).1.expect_err("overflow");
    assert_eq!(err, "integer overflow");
    let _ = std::fs::remove_dir_all(&dir);
}
