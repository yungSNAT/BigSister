use std::path::PathBuf;

use rusqlite::Connection;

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
fn copilot_app_reads_chat_turns_and_messages_schemas_and_reconciles_snapshots() {
    let tmp = temp_dir("schemas");
    let db1 = tmp.join("copilot.db");
    seed_chat_turns_db(&db1);

    let r1 = read_db(&db1).expect("read db1");
    assert_eq!(r1.skipped, 1);
    assert_eq!(r1.lines.len(), 1);
    assert!(r1.lines[0].contains("\"message\":{\"model\":\"claude-opus-5-5\""));
    assert!(!r1.lines[0].contains("SECRET_DO_NOT_READ"));
    let v: Value = serde_json::from_str(&r1.lines[0]).expect("json");
    assert_eq!(v["message"]["usage"]["input_tokens"], 5000);
    assert_eq!(v["message"]["usage"]["output_tokens"], 300);
    assert_eq!(v["message"]["usage"]["cache_read_input_tokens"], 1000);

    let db2 = tmp.join("nested/legacy.sqlite");
    std::fs::create_dir_all(db2.parent().unwrap()).expect("mkdir");
    let c2 = Connection::open(&db2).expect("open2");
    c2.execute_batch(
        "CREATE TABLE messages (session_id TEXT, id TEXT, created_at INTEGER, data TEXT);",
    )
    .expect("schema2");
    c2.execute(
        "INSERT INTO messages VALUES (?1, ?2, ?3, ?4)",
        params![
            "s2",
            "m1",
            1765000010000_i64,
            r#"{"promptTokens":200,"outputTokens":40}"#
        ],
    )
    .expect("ins");
    drop(c2);

    let db3 = tmp.join("other.db");
    Connection::open(&db3)
        .expect("open3")
        .execute_batch("CREATE TABLE unrelated (k TEXT);")
        .expect("schema3");

    let all = read_root(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(all.len(), 3);
    assert_eq!(all.iter().filter(|r| r.is_ok()).count(), 2);
    assert_eq!(all.iter().filter(|r| r.is_err()).count(), 1);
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
fn copilot_app_enforces_depth_schema_row_caps_and_timestamp_fallbacks() {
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

    let caps_db = tmp.join("caps.db");
    let conn = Connection::open(&caps_db).expect("open caps");
    conn.execute_batch(
        "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
         INSERT INTO chat_turns VALUES (NULL, 't0', 1, '{}');
         INSERT INTO chat_turns VALUES ('s1', 't1', NULL, '{\"timestamp\":\"2026-12-09T00:00:00Z\",\"usage\":{\"inputTokens\":10}}');
         INSERT INTO chat_turns VALUES ('s1', 't2', NULL, '{\"usage\":{\"inputTokens\":20}}');
         INSERT INTO chat_turns VALUES ('s1', 't3', NULL, '{\"usage\":{\"inputTokens\":30,\"extra\":\"very-long-payload-over-cap\"}}');",
    )
    .expect("seed caps");
    let sql =
        "SELECT session_id, turn_id, created_at, data FROM chat_turns ORDER BY turn_id LIMIT ?1";
    let res = query_turns_capped(&conn, sql, 64, 1).expect("capped");
    assert_eq!(res.lines.len(), 1);
    assert_eq!(res.skipped, 3);
    assert!(row_timestamp(&json!({}), None).is_null());
    drop(conn);
    let _ = std::fs::remove_dir_all(&tmp);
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
