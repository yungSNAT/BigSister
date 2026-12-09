use std::collections::HashMap;

use rusqlite::Connection;

use super::*;

#[test]
fn protobuf_varint_fixed_and_string_cap_errors_are_rejected() {
    // Varint > 10 bytes (11 continuation bytes) and 10th byte > 1 overflow.
    assert!(decode_cortex_metadata_protobuf(&[0x80; 11]).is_err());
    let mut overflow_10 = vec![0x80; 9];
    overflow_10.push(0x02);
    assert!(decode_cortex_metadata_protobuf(&overflow_10).is_err());
    // Truncated 32-bit fixed field (wire type 5, only 2 bytes).
    assert!(decode_cortex_metadata_protobuf(&[(9u8 << 3) | 5, 1, 2]).is_err());
    // Oversized string inside SubagentSpec field 1 (> 256 bytes).
    let mut over_str = vec![(1u8 << 3) | 2, 0x81, 0x02];
    over_str.extend(std::iter::repeat_n(b'a', 257));
    let mut wrapped = vec![(8u8 << 3) | 2, 0x84, 0x02];
    wrapped.extend(over_str);
    assert!(decode_cortex_metadata_protobuf(&wrapped).is_err());
}

#[test]
fn sqlite_snapshot_error_and_authorizer_paths_fail_closed() {
    let base = std::env::temp_dir().join(format!("bigsister-a1-meta-unit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("base");

    // Directory passed to DbStamp::of returns None (read_sqlite_metadata -> Ok(None)).
    assert!(read_sqlite_metadata(&base).expect("dir").is_none());

    // Valid DB with missing table, empty table, bad column type, and authorizer deny.
    let db = base.join("empty.db");
    let conn = Connection::open(&db).expect("open");
    conn.execute("CREATE TABLE other_secret (v TEXT)", [])
        .expect("other");
    drop(conn);
    assert!(read_sqlite_metadata(&db).expect("no table").is_none());
    assert!(read_sqlite_metadata_with(&db, 1, || {}).is_err());
    assert!(
        read_sqlite_metadata_with(&db, MAX_DB_BYTES, || {
            let _ = std::fs::write(&db, b"mutated");
        })
        .is_err()
    );

    // Authorizer denies reading any table other than trajectory_metadata_blob.
    let db2 = base.join("auth.db");
    let c2 = Connection::open(&db2).expect("open");
    c2.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)", [])
        .expect("tmb");
    c2.execute("CREATE TABLE secret_tokens (tok TEXT)", [])
        .expect("sec");
    drop(c2);
    assert!(read_sqlite_metadata(&db2).expect("empty row").is_none());
    let copy = std::fs::read(&db2).expect("read");
    let ro = open_readonly_snapshot(copy).expect("snapshot");
    assert!(ro.prepare("SELECT tok FROM secret_tokens").is_err());

    // Wrong column type (NULL/text -> query_row fails cleanly).
    let c3 = Connection::open(&db2).expect("open");
    c3.execute(
        "INSERT INTO trajectory_metadata_blob (data) VALUES (123)",
        [],
    )
    .expect("int");
    drop(c3);
    assert!(read_sqlite_metadata(&db2).is_err());
    assert!(verify_quick_check("corrupt page").is_err());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn json_fallback_and_resolve_skip_unsafe_non_json_and_missing_dirs() {
    let base = std::env::temp_dir().join(format!("bigsister-a1-meta-json-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    assert!(read_subagent_json_fallback(&base.join("missing")).is_empty());

    let bad_parent = base.join("bad parent");
    std::fs::create_dir_all(&bad_parent).expect("bad parent");
    let sub_dir = base
        .join("good_parent")
        .join(".system_generated")
        .join("subagents");
    std::fs::create_dir_all(&sub_dir).expect("sub");
    std::fs::write(sub_dir.join("ignore.txt"), "hi").expect("txt");
    std::fs::create_dir_all(sub_dir.join("subdir.json")).expect("dir.json");
    std::fs::write(
        sub_dir.join("bad_id.json"),
        r#"{"conversationId":"../bad"}"#,
    )
    .expect("bad");

    let map = read_subagent_json_fallback(&base);
    assert!(map.is_empty());

    let unsafe_res = resolve_metadata(&base, "../bad", &HashMap::new());
    assert_eq!(unsafe_res.source, MetadataSource::None);
    let _ = std::fs::remove_dir_all(&base);
}
