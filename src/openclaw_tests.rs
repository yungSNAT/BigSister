use std::path::PathBuf;

use rusqlite::params;
use serde_json::{Value, json};

use super::*;

/// A fresh, empty temporary folder for test `tag`.
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-openclaw-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

/// A `transcript_events` row: session, sequence, `event_json` and `event_zstd`.
type Event<'a> = (&'a str, i64, Option<&'a str>, Option<Vec<u8>>);

/// The reason given for a store that cannot be queried.
const UNQUERIED: &str = "OpenClaw's tables cannot be read as OpenClaw writes them";

/// An agent store under `root` for agent `agent`, holding `events`.
fn agent_db(root: &Path, agent: &str, events: &[Event<'_>]) {
    let dir = root.join("agents").join(agent).join("agent");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let c = Connection::open(dir.join("openclaw-agent.sqlite")).expect("open");
    c.execute_batch(
        "CREATE TABLE transcript_events (session_id TEXT NOT NULL, seq INTEGER NOT NULL,
           event_json TEXT, created_at INTEGER NOT NULL, event_zstd BLOB,
           event_utf8_bytes INTEGER, PRIMARY KEY (session_id, seq));
         CREATE TABLE auth_profile_store (secret TEXT);
         INSERT INTO auth_profile_store VALUES ('SENTINEL_CREDENTIAL');",
    )
    .expect("schema");
    for (session, seq, text, zstd) in events {
        c.execute(
            "INSERT INTO transcript_events (session_id, seq, event_json, created_at, event_zstd)
             VALUES (?1, ?2, ?3, 0, ?4)",
            params![session, seq, text, zstd],
        )
        .expect("insert");
    }
}

const HEADER: &str =
    r#"{"type":"session","version":3,"id":"h","timestamp":"2026-12-01T00:00:00.000Z","cwd":"/w"}"#;
const USER: &str = r#"{"type":"message","id":"u1","parentId":null,"timestamp":"2026-12-01T00:00:01.000Z","message":{"role":"user","content":"SENTINEL_PROMPT"}}"#;
const REPLY: &str = r#"{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-12-01T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"SENTINEL_REPLY"},{"type":"toolCall","id":"c1","name":"read","arguments":{"path":"/w/a.rs"}}],"model":"claude-haiku-5-5","usage":{"input":5,"output":1,"cacheRead":7,"cacheWrite":2,"totalTokens":15,"cost":{"total":0.1}}}}"#;

fn parsed(line: &str) -> Value {
    serde_json::from_str(line).expect("JSON record")
}

fn only_ok(root: &Path) -> Vec<Vec<String>> {
    let mut read = read_root(root);
    assert_eq!(read.len(), 1, "one store");
    read.remove(0).1.expect("readable")
}

#[test]
fn an_openclaw_session_reads_as_pi_entries() {
    let dir = temp_dir("normal");
    agent_db(
        &dir,
        "main",
        &[
            ("s2", 1, Some(HEADER), None),
            ("s1", 3, Some(REPLY), None),
            ("s1", 1, Some(HEADER), None),
            ("s1", 2, Some(USER), None),
        ],
    );
    let sessions = only_ok(&dir);
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].len(), 3);
    let reply = parsed(&sessions[0][2]);
    assert!(sessions[0][2].contains("\"message\":{\"model\":\"claude-haiku-5-5\""));
    assert_eq!(
        reply["message"]["usage"],
        json!({"input_tokens": 5, "cache_creation_input_tokens": 2,
               "cache_read_input_tokens": 7, "output_tokens": 1})
    );
    assert_eq!(
        reply["message"]["content"],
        json!([{"type": "tool_use", "id": "c1", "name": "Read", "input": {"file_path": "/w/a.rs"}}])
    );
    // Message text is dropped. Tool inputs and results are kept for the detectors; that the
    // report prints none of them is tested end to end in `tests/a3_hermes_openclaw.rs`.
    let text = format!("{sessions:?}");
    assert!(!text.contains("SENTINEL"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_empty_store_gives_no_sessions() {
    let dir = temp_dir("empty");
    agent_db(&dir, "main", &[]);
    assert!(only_ok(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_malformed_held_elsewhere_or_repeated_entry_is_skipped() {
    let dir = temp_dir("malformed");
    // Sorted before and after `s1`.
    let long_id = "0".repeat(MAX_ID_BYTES + 1);
    let exact_id = "t".repeat(MAX_ID_BYTES);
    agent_db(
        &dir,
        "main",
        &[
            ("s1", 1, Some("{not json"), None),
            ("s1", 2, None, None),
            ("s1", 3, Some(USER), None),
            ("s1", 4, Some(USER), None),
            ("s1", 5, None, Some(b"not zstd".to_vec())),
            (&exact_id, 1, Some(REPLY), None),
            (&long_id, 1, Some(REPLY), None),
        ],
    );
    let c = Connection::open(dir.join("agents/main/agent/openclaw-agent.sqlite")).expect("open");
    c.execute(
        "INSERT INTO transcript_events (session_id, seq, event_json, created_at)
         VALUES (X'00FF', 1, '{}', 0)",
        [],
    )
    .expect("blob id");
    drop(c);
    let sessions = only_ok(&dir);
    // A session id too long to keep, or not text, makes its row a skipped line, not a
    // session of its own; the first row read stands alone.
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[0], [SKIPPED.to_owned()]);
    let skipped: Vec<bool> = sessions[1].iter().map(|l| l == SKIPPED).collect();
    assert_eq!(skipped, [true, true, false, true, true]);
    assert_eq!(parsed(&sessions[2][0])["sessionId"], exact_id.as_str());
    assert_eq!(sessions[2][1..], [SKIPPED.to_owned()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_entry_at_the_size_bound_is_read_and_one_past_it_skipped() {
    let dir = temp_dir("bound");
    // An entry of exactly `n` bytes.
    let pad = |n: usize| format!("{{\"pad\":\"{}\"}}", "a".repeat(n - 10));
    let level = ruzstd::encoding::CompressionLevel::Fastest;
    let frame = ruzstd::encoding::compress_to_vec(pad(MAX_EVENT_BYTES).as_bytes(), level);
    // A blob of `n` bytes: a small frame and bytes after it, which are not read.
    let blob = |entry: &str, n: usize| {
        let mut b = ruzstd::encoding::compress_to_vec(entry.as_bytes(), level);
        b.resize(n, 0);
        b
    };
    let (at, past) = (pad(MAX_EVENT_BYTES), pad(MAX_EVENT_BYTES + 1));
    let other = REPLY.replace(r#""id":"a1""#, r#""id":"a2""#);
    agent_db(
        &dir,
        "main",
        &[
            ("s1", 1, Some(&at), None),
            ("s1", 2, Some(&past), None),
            ("s1", 3, None, Some(frame)),
            ("s1", 4, None, Some(blob(REPLY, MAX_EVENT_BYTES))),
            ("s1", 5, None, Some(blob(&other, MAX_EVENT_BYTES + 1))),
        ],
    );
    let lines = only_ok(&dir).remove(0);
    let skipped: Vec<bool> = lines.iter().map(|l| l == SKIPPED).collect();
    assert_eq!(skipped, [false, true, false, false, true]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stores_are_read_in_agent_order() {
    let dir = temp_dir("order");
    for agent in ["e", "c", "a", "d", "b"] {
        agent_db(&dir, agent, &[(agent, 1, Some(HEADER), None)]);
    }
    let agents: Vec<String> = read_root(&dir)
        .iter()
        .map(|(db, _)| {
            let agent = db.strip_prefix(dir.join("agents")).expect("inside");
            agent
                .components()
                .next()
                .expect("agent")
                .as_os_str()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(agents, ["a", "b", "c", "d", "e"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_token_count_is_left_out() {
    let dir = temp_dir("optional");
    let reply = REPLY.replace(r#","cacheWrite":2"#, "");
    agent_db(&dir, "main", &[("s1", 1, Some(&reply), None)]);
    let lines = only_ok(&dir).remove(0);
    assert_eq!(
        parsed(&lines[0])["message"]["usage"],
        json!({"input_tokens": 5, "cache_read_input_tokens": 7, "output_tokens": 1})
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_finds_nothing_in_an_empty_or_missing_folder() {
    let dir = temp_dir("nothing");
    assert!(read_root(&dir).is_empty());
    std::fs::create_dir_all(dir.join("agents/main/sessions")).expect("agent");
    assert!(read_root(&dir).is_empty());
    assert!(read_root(&dir.join("missing")).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_compressed_entry_is_read_and_an_oversized_one_skipped() {
    let dir = temp_dir("zstd");
    let level = ruzstd::encoding::CompressionLevel::Fastest;
    let small = ruzstd::encoding::compress_to_vec(REPLY.as_bytes(), level);
    // Expands past the bound from a few bytes on disk.
    let bomb_text = format!("{{\"pad\":\"{}\"}}", "a".repeat(MAX_EVENT_BYTES));
    let bomb = ruzstd::encoding::compress_to_vec(bomb_text.as_bytes(), level);
    assert!(bomb.len() < MAX_EVENT_BYTES);
    agent_db(
        &dir,
        "main",
        &[("s1", 1, None, Some(small)), ("s1", 2, None, Some(bomb))],
    );
    let lines = only_ok(&dir).remove(0);
    assert_eq!(parsed(&lines[0])["message"]["usage"]["input_tokens"], 5);
    assert_eq!(lines[1], SKIPPED);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rewritten_copy_keeps_only_its_time() {
    let dir = temp_dir("supersedes");
    let copy = REPLY.replace(r#""id":"a1""#, r#""id":"a2""#).replace(
        r#""type":"message","#,
        r#""type":"message","supersedesEntryId":"a1","#,
    );
    agent_db(
        &dir,
        "main",
        &[("s1", 1, Some(REPLY), None), ("s1", 2, Some(&copy), None)],
    );
    let lines = only_ok(&dir).remove(0);
    assert_eq!(
        parsed(&lines[1]),
        json!({"type": "openclaw", "timestamp": "2026-12-01T00:00:02.000Z"})
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_view_or_a_table_without_the_columns_read_is_refused() {
    let dir = temp_dir("view");
    let store = dir.join("agents/main/agent");
    for schema in [
        // A view over another table.
        "CREATE TABLE auth_profile_store (secret TEXT);
         INSERT INTO auth_profile_store VALUES ('SENTINEL_CREDENTIAL');
         CREATE VIEW transcript_events AS SELECT secret AS session_id, 1 AS seq,
           secret AS event_json, NULL AS event_zstd FROM auth_profile_store;",
        // A view reading no table, whose cross joins could build any number of rows.
        "CREATE VIEW transcript_events AS SELECT 'SENTINEL_ID' AS session_id, 1 AS seq,
           '{}' AS event_json, NULL AS event_zstd
           FROM (SELECT 1 UNION ALL SELECT 2), (SELECT 1 UNION ALL SELECT 2);",
        "CREATE TABLE transcript_events (session_id TEXT, seq INTEGER);",
    ] {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&store).expect("mkdir");
        let c = Connection::open(store.join("openclaw-agent.sqlite")).expect("open");
        c.execute_batch(schema).expect("seed");
        drop(c);
        let err = read_root(&dir).remove(0).1.expect_err("refused");
        assert_eq!(err, UNQUERIED);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_query_error_gives_one_reason_holding_no_row_text() {
    let dir = temp_dir("query-error");
    agent_db(&dir, "main", &[("s1", 1, Some("{}"), None)]);
    // A column computed as each row is read, failing with the row's text in SQLite's
    // message.
    let c = Connection::open(dir.join("agents/main/agent/openclaw-agent.sqlite")).expect("open");
    c.execute_batch(
        "ALTER TABLE transcript_events ADD COLUMN title TEXT DEFAULT 'SENTINEL_TITLE';
         ALTER TABLE transcript_events RENAME COLUMN event_json TO stored_json;
         ALTER TABLE transcript_events ADD COLUMN event_json
           GENERATED ALWAYS AS (json_extract(stored_json, title));",
    )
    .expect("seed");
    drop(c);
    let err = read_root(&dir).remove(0).1.expect_err("query error");
    assert_eq!(err, UNQUERIED);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reading_leaves_the_store_and_its_folder_unchanged() {
    let dir = temp_dir("readonly");
    agent_db(&dir, "main", &[("s1", 1, Some(REPLY), None)]);
    let store = dir.join("agents/main/agent");
    let names = |d: &Path| {
        let mut n: Vec<String> = std::fs::read_dir(d)
            .expect("list")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        n.sort();
        n
    };
    let db = store.join("openclaw-agent.sqlite");
    let before = (names(&store), std::fs::read(&db).expect("bytes"));
    let modified = std::fs::metadata(&db)
        .and_then(|m| m.modified())
        .expect("time");
    assert_eq!(only_ok(&dir).len(), 1);
    assert_eq!((names(&store), std::fs::read(&db).expect("bytes")), before);
    assert_eq!(
        std::fs::metadata(&db)
            .and_then(|m| m.modified())
            .expect("time"),
        modified
    );
    let _ = std::fs::remove_dir_all(&dir);
}
