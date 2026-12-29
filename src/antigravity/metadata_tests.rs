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

    // Directory is not a regular file (read_sqlite_metadata -> Ok(None)).
    assert!(read_sqlite_metadata(&base).expect("dir").is_none());

    // Valid DB with missing table, empty table, bad column type, and authorizer deny.
    let db = base.join("empty.db");
    let conn = Connection::open(&db).expect("open");
    conn.execute("CREATE TABLE other_secret (v TEXT)", [])
        .expect("other");
    drop(conn);
    assert!(read_sqlite_metadata(&db).expect("no table").is_none());
    assert!(read_sqlite_metadata_with(&db, 1, || {}).is_err());
    // File growing beyond max_bytes during second read is rejected by bounded read.
    let small_len = std::fs::metadata(&db).expect("meta").len();
    assert!(
        read_sqlite_metadata_with(&db, small_len, || {
            let mut grown = std::fs::read(&db).expect("read");
            grown.extend_from_slice(&[0u8; 64]);
            let _ = std::fs::write(&db, grown);
        })
        .is_err()
    );
    let db_mut = base.join("mut.db");
    let cm = Connection::open(&db_mut).expect("open");
    cm.execute("CREATE TABLE other (v TEXT)", []).expect("t");
    drop(cm);
    assert!(
        read_sqlite_metadata_with(&db_mut, MAX_DB_BYTES, || {
            let _ = std::fs::write(&db_mut, b"mutated");
        })
        .is_err()
    );
    assert!(read_bounded(&db_mut, 3).is_err());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn sqlite_authorizer_denies_other_tables_and_rejects_bad_column_type() {
    let base = std::env::temp_dir().join(format!("bigsister-a1-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("base");
    let db2 = base.join("auth.db");
    let c2 = Connection::open(&db2).expect("open");
    c2.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)", [])
        .expect("tmb");
    c2.execute("CREATE TABLE secret_tokens (tok TEXT)", [])
        .expect("sec");
    drop(c2);
    assert!(read_sqlite_metadata(&db2).expect("empty row").is_none());
    let ro = crate::sqlite_snapshot::open_snapshot(
        &db2,
        &["trajectory_metadata_blob"],
        "antigravity",
        Some(MAX_DB_BYTES),
    )
    .expect("snapshot");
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

#[test]
fn json_multi_parent_conflicts_propagate_through_proto_merge() {
    let mut map = HashMap::new();
    for parent in ["p1", "p2", "p3", "p1"] {
        record_json_meta(
            &mut map,
            "c1".into(),
            JsonSubagentMeta {
                parent_conversation_id: parent.into(),
                subagent_type: None,
                subagent_role: None,
                conflict: None,
            },
        );
    }
    let pb = ProtobufMetadata {
        parent_conversation_id: Some("p1".into()),
        root_conversation_id: None,
        subagent_type: None,
        subagent_role: None,
        advisory_nesting_depth: None,
    };
    let merged = merge_metadata("c1", Some(pb), map.get("c1"));
    let conflict = merged.conflict.as_deref().expect("conflict");
    assert!(conflict.contains("p2") && conflict.contains("p3"));
}
