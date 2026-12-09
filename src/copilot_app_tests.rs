use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::json;

use super::*;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-copilot-app-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn seed_chat_turns_db(path: &Path) {
    let conn = Connection::open(path).expect("open");
    conn.execute_batch(
        "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
         CREATE TABLE secrets (token TEXT);
         INSERT INTO secrets VALUES ('SECRET_DO_NOT_READ');",
    )
    .expect("schema");
    conn.execute(
        "INSERT INTO chat_turns VALUES (?1, ?2, ?3, ?4)",
        params![
            "s1",
            "t1",
            1765000000000_i64,
            r#"{"model":"claude-opus-5-5","usage":{"inputTokens":1000,"outputTokens":100}}"#
        ],
    )
    .expect("ins1");
    conn.execute(
        "INSERT INTO chat_turns VALUES (?1, ?2, ?3, ?4)",
        params![
            "s1",
            "t1",
            1765000005000_i64,
            r#"{"model":"claude-opus-5-5","usage":{"inputTokens":5000,"outputTokens":300,"cacheReadTokens":1000},"toolCalls":[{"id":"c1","name":"bash"}]}"#
        ],
    )
    .expect("ins2");
    conn.execute(
        "INSERT INTO chat_turns VALUES (?1, ?2, ?3, ?4)",
        params!["s1", "t2", 1765000006000_i64, "not-json"],
    )
    .expect("ins3");
}

#[test]
fn copilot_app_reads_chat_turns_and_messages_schemas_and_reconciles_across_dbs() {
    let tmp = temp_dir("schemas");
    let db1 = tmp.join("copilot.db");
    seed_chat_turns_db(&db1);
    let r1 = read_db(&db1).expect("read db1");
    assert_eq!(r1.skipped, 1);
    assert_eq!(r1.lines.len(), 1);
    assert!(!r1.lines[0].contains("SECRET_DO_NOT_READ"));

    let db2 = tmp.join("nested/legacy.sqlite");
    std::fs::create_dir_all(db2.parent().unwrap()).expect("mkdir");
    let c2 = Connection::open(&db2).expect("open2");
    c2.execute_batch(
        "CREATE TABLE messages (session_id TEXT, id TEXT, created_at INTEGER, data TEXT);
         INSERT INTO messages VALUES ('s1', 't1', 1765000010, '{\"promptTokens\":6000,\"usage\":{\"outputTokens\":400}}');
         INSERT INTO messages VALUES ('s2', 'm1', 1733356803, '{\"promptTokens\":200,\"outputTokens\":0}');",
    )
    .expect("seed2");
    drop(c2);

    let db3 = tmp.join("other.db");
    Connection::open(&db3)
        .expect("open3")
        .execute_batch("CREATE TABLE unrelated (k TEXT);")
        .expect("schema3");

    let all = read_root(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(all.len(), 2);
    assert_eq!(all.iter().filter(|r| r.is_err()).count(), 1);
    let merged = all.into_iter().find_map(Result::ok).expect("merged");
    assert_eq!(merged.lines.len(), 2);
    let v0: Value = serde_json::from_str(&merged.lines[0]).expect("v0");
    assert_eq!(v0["message"]["usage"]["input_tokens"], 6000);
    assert_eq!(v0["message"]["usage"]["output_tokens"], 400);
    assert_eq!(v0["timestamp"], "2025-12-06T05:46:50Z");
    let v1: Value = serde_json::from_str(&merged.lines[1]).expect("v1");
    assert_eq!(v1["timestamp"], "2024-12-05T00:00:03Z");
    assert_eq!(v1["message"]["usage"]["output_tokens"], 0);
}

#[test]
fn copilot_app_cross_db_reconciliation_is_independent_of_filename_order() {
    let run_pair = |older_name: &str, newer_name: &str| -> Value {
        let tmp = temp_dir(older_name);
        let c1 = Connection::open(tmp.join(older_name)).expect("open1");
        c1.execute_batch(
            "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
             INSERT INTO chat_turns VALUES ('s1', 't1', 1765000001000, '{\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":100}}');",
        )
        .expect("seed1");
        drop(c1);
        let c2 = Connection::open(tmp.join(newer_name)).expect("open2");
        c2.execute_batch(
            "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
             INSERT INTO chat_turns VALUES ('s1', 't1', 1765000009000, '{\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":900}}');",
        )
        .expect("seed2");
        drop(c2);
        let merged = read_root(&tmp).into_iter().next().unwrap().expect("ok");
        let _ = std::fs::remove_dir_all(&tmp);
        serde_json::from_str(&merged.lines[0]).expect("json")
    };
    assert_eq!(run_pair("a.db", "z.db"), run_pair("z.db", "a.db"));
    assert_eq!(
        run_pair("z.db", "a.db")["message"]["usage"]["input_tokens"],
        900
    );
}

#[test]
fn copilot_app_refuses_active_wal_without_creating_files() {
    let tmp = temp_dir("wal");
    let db = tmp.join("live.db");
    Connection::open(&db)
        .expect("open")
        .execute_batch(
            "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);",
        )
        .expect("schema");
    std::fs::write(tmp.join("live.db-wal"), b"active-wal-bytes").expect("wal");
    let err = read_db(&db).err().expect("active wal must be refused");
    assert!(err.contains("write-ahead log"));
    assert!(!tmp.join("live.db-shm").exists());
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn copilot_app_enforces_depth_and_schema_errors() {
    let tmp = temp_dir("edges");
    assert!(read_root(&tmp.join("missing")).is_empty());
    let deep = tmp.join("a/b/c/d/e");
    std::fs::create_dir_all(&deep).expect("mkdir");
    std::fs::write(deep.join("too_deep.db"), b"").expect("write");
    assert!(read_root(&tmp).is_empty());

    let bad_schema = tmp.join("bad_cols.db");
    Connection::open(&bad_schema)
        .expect("open")
        .execute_batch("CREATE TABLE chat_turns (only_one TEXT);")
        .expect("schema");
    assert!(
        read_db(&bad_schema)
            .err()
            .expect("err")
            .contains("incompatible")
    );
    assert!(row_timestamp(&json!({}), None).is_null());
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn copilot_app_enforces_row_id_and_truncation_caps() {
    let conn = Connection::open_in_memory().expect("mem");
    let long_id = "x".repeat(MAX_ID_BYTES + 1);
    conn.execute_batch(
        "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
         INSERT INTO chat_turns VALUES (NULL, 't0', 1, '{}');
         INSERT INTO chat_turns VALUES ('s1', 't1', NULL, '{\"timestamp\":\"2026-12-09T00:00:00Z\",\"usage\":{\"inputTokens\":10}}');
         INSERT INTO chat_turns VALUES ('s1', 't2', NULL, '{\"usage\":{\"inputTokens\":20}}');
         INSERT INTO chat_turns VALUES ('s1', 't3', NULL, '{\"usage\":{\"inputTokens\":30,\"extra\":\"very-long-payload-over-cap\"}}');",
    )
    .expect("seed caps");
    conn.execute(
        "INSERT INTO chat_turns VALUES (?1, 't4', NULL, '{}')",
        params![long_id],
    )
    .expect("long id");
    let sql =
        "SELECT session_id, turn_id, created_at, data FROM chat_turns ORDER BY turn_id LIMIT ?1";
    let mut state = ReconcileState::default();
    let caps = QueryCaps {
        max_row_bytes: 64,
        max_rows: 10,
        max_keys: 1,
    };
    query_turns_capped(&conn, sql, &mut state, &caps).expect("capped");
    let res = state.finish();
    assert_eq!(res.lines.len(), 1);
    assert_eq!(res.skipped, 4);

    let mut trunc_state = ReconcileState::default();
    let tight_rows = QueryCaps {
        max_row_bytes: 1024,
        max_rows: 2,
        max_keys: 10,
    };
    let err =
        query_turns_capped(&conn, sql, &mut trunc_state, &tight_rows).expect_err("truncation");
    assert!(err.contains("truncated"));
    assert!(trunc_state.finish().lines.is_empty());
}

#[test]
fn copilot_app_skips_symlink_directories() {
    let tmp = temp_dir("sym");
    let target = tmp.join("target");
    std::fs::create_dir(&target).expect("mkdir");
    let link = tmp.join("link");
    #[cfg(unix)]
    let ok = std::os::unix::fs::symlink(&target, &link).is_ok();
    #[cfg(windows)]
    let ok = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            link.to_str().unwrap(),
            target.to_str().unwrap(),
        ])
        .output()
        .is_ok_and(|o| o.status.success());
    if ok {
        assert!(read_root(&tmp).is_empty());
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn copilot_app_reconciles_complementary_counters_independent_of_filename_order() {
    let tmp = temp_dir("comp-order");
    // Newer snapshot in "0_newer.db" (missing outputTokens), older in "9_older.db" (has outputTokens).
    Connection::open(tmp.join("0_newer.db"))
        .expect("open")
        .execute_batch(
            "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
             INSERT INTO chat_turns VALUES ('s1', 't1', 1765000200, '{\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":900}}');",
        )
        .expect("seed newer");
    Connection::open(tmp.join("9_older.db"))
        .expect("open")
        .execute_batch(
            "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
             INSERT INTO chat_turns VALUES ('s1', 't1', 1765000100, '{\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":100,\"outputTokens\":40}}');
             INSERT INTO chat_turns VALUES ('s1', 't1', NULL, '{\"usage\":{\"cacheReadInputTokens\":15}}');",
        )
        .expect("seed older");
    let sess = read_root(&tmp).into_iter().next().unwrap().expect("ok");
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(sess.lines.len(), 1);
    let v: Value = serde_json::from_str(&sess.lines[0]).expect("json");
    assert_eq!(v["message"]["usage"]["input_tokens"], 900);
    assert_eq!(v["message"]["usage"]["output_tokens"], 40);
    assert_eq!(v["message"]["usage"]["cache_read_input_tokens"], 15);
}

#[test]
fn copilot_app_undated_snapshot_never_overwrites_timestamped_counter() {
    for (dated_name, undated_name) in [
        ("0_dated.db", "9_undated.db"),
        ("9_dated.db", "0_undated.db"),
    ] {
        let tmp = temp_dir(&format!("dated-{dated_name}"));
        Connection::open(tmp.join(dated_name))
            .expect("open")
            .execute_batch(
                "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
                 INSERT INTO chat_turns VALUES ('s1', 't1', 1765000200, '{\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":777}}');",
            )
            .expect("seed dated");
        Connection::open(tmp.join(undated_name))
            .expect("open")
            .execute_batch(
                "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
                 INSERT INTO chat_turns VALUES ('s1', 't1', NULL, '{\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":111,\"outputTokens\":22}}');",
            )
            .expect("seed undated");
        let sess = read_root(&tmp).into_iter().next().unwrap().expect("ok");
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(sess.lines.len(), 1);
        let v: Value = serde_json::from_str(&sess.lines[0]).expect("json");
        assert_eq!(v["message"]["usage"]["input_tokens"], 777);
        assert_eq!(v["message"]["usage"]["output_tokens"], 22);
    }
}
