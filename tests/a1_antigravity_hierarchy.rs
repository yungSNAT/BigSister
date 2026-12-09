//! Contract tests for A1: Antigravity desktop & CLI source labels, bounded Protobuf
//! metadata decoding, JSON fallback, hierarchy validation, `SYSTEM_MESSAGE` handling,
//! and direct vs inclusive unique-usage rollups.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use bigsister::antigravity::hierarchy::{HierarchyStatus, UsageCount, build_hierarchy};
use bigsister::antigravity::metadata::{
    ConversationMetadata, MAX_PROTO_BYTES, MetadataSource, decode_cortex_metadata_protobuf,
    is_safe_conversation_id, read_sqlite_metadata, read_subagent_json_fallback, resolve_metadata,
};
use rusqlite::Connection;
use serde_json::{Value, json};

const SINCE: &str = "2026-12-01T00:00:00Z";

fn push_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn push_len_field(buf: &mut Vec<u8>, field: u32, data: &[u8]) {
    push_varint(buf, u64::from(field) << 3 | 2);
    push_varint(buf, data.len() as u64);
    buf.extend_from_slice(data);
}

fn push_varint_field(buf: &mut Vec<u8>, field: u32, val: u64) {
    push_varint(buf, u64::from(field) << 3);
    push_varint(buf, val);
}

fn encode_cortex_meta(
    parent: Option<&str>,
    root: Option<&str>,
    sub_type: Option<&str>,
    sub_role: Option<&str>,
    depth: Option<u64>,
) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(p) = parent {
        push_len_field(&mut out, 5, p.as_bytes());
    }
    if let Some(r) = root {
        push_len_field(&mut out, 6, r.as_bytes());
    }
    if sub_type.is_some() || sub_role.is_some() {
        let mut spec = Vec::new();
        if let Some(t) = sub_type {
            push_len_field(&mut spec, 1, t.as_bytes());
        }
        if let Some(r) = sub_role {
            push_len_field(&mut spec, 2, r.as_bytes());
        }
        push_len_field(&mut spec, 3, b"SECRET_INITIAL_PROMPT_DO_NOT_EXPORT");
        push_len_field(&mut out, 8, &spec);
    }
    if let Some(d) = depth {
        push_varint_field(&mut out, 17, d);
    }
    out
}

fn write_conv_db(path: &Path, blob: &[u8]) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).expect("conv dir");
    }
    let conn = Connection::open(path).expect("open db");
    conn.execute(
        "CREATE TABLE trajectory_metadata_blob (id INTEGER PRIMARY KEY, data BLOB)",
        [],
    )
    .expect("create table");
    conn.execute(
        "INSERT INTO trajectory_metadata_blob (data) VALUES (?1)",
        [blob],
    )
    .expect("insert blob");
}

#[test]
fn a1_protobuf_decoder_parses_valid_fields_and_rejects_malformed_inputs() {
    let mut raw = encode_cortex_meta(
        Some("parent-01"),
        Some("root-01"),
        Some("research"),
        Some("Code Researcher"),
        Some(2),
    );
    // Append unknown fields across wire types 0, 1, 2, 5 to verify safe skipping.
    push_varint_field(&mut raw, 99, 42);
    push_varint(&mut raw, (100u64 << 3) | 1);
    raw.extend_from_slice(&[0u8; 8]);
    push_len_field(&mut raw, 101, b"ignored");
    push_varint(&mut raw, (102u64 << 3) | 5);
    raw.extend_from_slice(&[0u8; 4]);

    let decoded = decode_cortex_metadata_protobuf(&raw).expect("valid protobuf");
    assert_eq!(decoded.parent_conversation_id.as_deref(), Some("parent-01"));
    assert_eq!(decoded.root_conversation_id.as_deref(), Some("root-01"));
    assert_eq!(decoded.subagent_type.as_deref(), Some("research"));
    assert_eq!(decoded.subagent_role.as_deref(), Some("Code Researcher"));
    assert_eq!(decoded.advisory_nesting_depth, Some(2));

    // Safety gates: path traversal IDs, bad wire types, truncated payloads, oversized blobs.
    assert!(!is_safe_conversation_id("../escape"));
    assert!(!is_safe_conversation_id("a/b"));
    assert!(!is_safe_conversation_id(""));
    let traversal = encode_cortex_meta(Some("../evil"), None, None, None, None);
    assert!(decode_cortex_metadata_protobuf(&traversal).is_err());
    assert!(decode_cortex_metadata_protobuf(&[0x03]).is_err()); // field 0
    assert!(decode_cortex_metadata_protobuf(&[(1u8 << 3) | 3]).is_err()); // wire type 3
    assert!(decode_cortex_metadata_protobuf(&[(5u8 << 3) | 2, 50, 1, 2]).is_err()); // truncated
    assert!(decode_cortex_metadata_protobuf(&vec![0u8; MAX_PROTO_BYTES + 1]).is_err());
}

#[test]
fn a1_sqlite_precedence_json_fallback_conflict_and_active_wal_skip() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a1-meta-precedence");
    let _ = std::fs::remove_dir_all(&base);
    let brain = base.join("brain");
    let convs = base.join("conversations");
    let sub_dir = brain
        .join("parent-a")
        .join(".system_generated")
        .join("subagents");
    std::fs::create_dir_all(&sub_dir).expect("subagents dir");

    std::fs::write(
        sub_dir.join("child-json.json"),
        r#"{"conversationId":"child-json","subagentDescriptor":{"typeName":"worker","role":"JSON Worker"}}"#,
    )
    .expect("write json fallback");
    std::fs::write(
        sub_dir.join("child-conflict.json"),
        r#"{"conversationId":"child-conflict","subagentDescriptor":{"typeName":"worker","role":"JSON Role"}}"#,
    )
    .expect("write json conflict");

    // Protobuf DB for child-conflict points to parent-b (conflict with JSON parent-a).
    let pb = encode_cortex_meta(
        Some("parent-b"),
        Some("parent-b"),
        Some("self"),
        None,
        Some(1),
    );
    write_conv_db(&convs.join("child-conflict.db"), &pb);

    // Active WAL on child-wal.db must be skipped gracefully without creating/mutating files.
    write_conv_db(&convs.join("child-wal.db"), &pb);
    std::fs::write(convs.join("child-wal.db-wal"), b"active-wal-bytes").expect("wal");
    assert!(read_sqlite_metadata(&convs.join("child-wal.db")).is_err());

    let json_map = read_subagent_json_fallback(&brain);
    let m_json = resolve_metadata(&brain, "child-json", &json_map);
    assert_eq!(m_json.source, MetadataSource::JsonFallback);
    assert_eq!(m_json.parent_conversation_id.as_deref(), Some("parent-a"));

    let m_conf = resolve_metadata(&brain, "child-conflict", &json_map);
    assert_eq!(m_conf.source, MetadataSource::Protobuf);
    assert_eq!(m_conf.parent_conversation_id.as_deref(), Some("parent-b"));
    assert!(m_conf.conflict.is_some());
}

fn meta_node(id: &str, parent: Option<&str>, depth: Option<u32>) -> ConversationMetadata {
    ConversationMetadata {
        conversation_id: id.to_owned(),
        parent_conversation_id: parent.map(str::to_owned),
        root_conversation_id: None,
        subagent_type: parent.map(|_| "worker".to_owned()),
        subagent_role: None,
        advisory_nesting_depth: depth,
        source: MetadataSource::Protobuf,
        conflict: None,
    }
}

fn usage_in(input_tokens: u64) -> UsageCount {
    UsageCount {
        input_tokens,
        cache_read_tokens: 0,
        output_tokens: 0,
    }
}

#[test]
fn a1_hierarchy_graph_unique_rollups_cycles_and_orphans() {
    // 1 main + 3 descendants = 50k unique tokens (20k + 10k + 15k + 5k), zero double counting.
    let metas = vec![
        meta_node("main-1", None, None),
        meta_node("sub-1", Some("main-1"), Some(99)), // tampered advisory depth ignored
        meta_node("sub-2", Some("main-1"), Some(1)),
        meta_node("grand-1", Some("sub-1"), Some(2)),
        meta_node("orphan-1", Some("missing-parent"), Some(1)),
        meta_node("cyc-a", Some("cyc-b"), Some(1)),
        meta_node("cyc-b", Some("cyc-a"), Some(1)),
    ];
    let usage = HashMap::from([
        ("main-1".to_owned(), usage_in(20_000)),
        ("sub-1".to_owned(), usage_in(10_000)),
        ("sub-2".to_owned(), usage_in(15_000)),
        ("grand-1".to_owned(), usage_in(5_000)),
    ]);

    let tree = build_hierarchy(&metas, &usage);
    assert_eq!(tree["main-1"].status, HierarchyStatus::Main);
    assert_eq!(tree["main-1"].descendants, 3);
    assert_eq!(tree["main-1"].direct_usage.total(), 20_000);
    assert_eq!(tree["main-1"].inclusive_usage.total(), 50_000);
    assert_eq!(tree["sub-1"].depth, 1);
    assert_eq!(tree["grand-1"].depth, 2);
    assert_eq!(tree["orphan-1"].status, HierarchyStatus::OrphanedSubagent);
    assert!(tree["orphan-1"].status.is_subagent());
    assert_eq!(tree["cyc-a"].status, HierarchyStatus::MalformedCycle);
    assert!(tree["cyc-a"].status.is_subagent());
}

fn write_transcript(brain: &Path, conv_id: &str, lines: &[Value]) {
    let dir = brain.join(conv_id).join(".system_generated").join("logs");
    std::fs::create_dir_all(&dir).expect("logs dir");
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).expect("json"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(dir.join("transcript_full.jsonl"), body).expect("write log");
}

fn sample_steps(cmd: &str) -> Vec<Value> {
    vec![
        json!({"step_index":0,"type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-05T00:00:00Z","input_tokens":999,"cache_read_tokens":500,"output_tokens":250,"content":"delegated task"}),
        json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-05T00:00:01Z","model":"gemini-4-neon","input_tokens":100,"output_tokens":20,"tool_calls":[{"name":"run_command","args":{"CommandLine":cmd}}]}),
        json!({"step_index":2,"type":"GENERIC","status":"DONE","created_at":"2026-12-05T00:00:02Z","content":"ok"}),
    ]
}

fn run_tools_json(home: &Path, args: &[&str]) -> Value {
    std::fs::create_dir_all(home).expect("home");
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .expect("run bigsister");
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).expect("json")
}

#[test]
fn a1_cli_distinguishes_desktop_and_cli_labels_and_system_message() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a1-cli-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let desk_brain = base.join("desk").join("brain");
    let cli_brain = base.join("cli").join("brain");
    write_transcript(
        &desk_brain,
        "desk-main",
        &sample_steps("cargo test | tail -n 5"),
    );
    write_transcript(
        &cli_brain,
        "cli-sub",
        &sample_steps("cargo test | tail -n 5"),
    );
    let pb = encode_cortex_meta(
        Some("cli-main"),
        Some("cli-main"),
        Some("worker"),
        None,
        Some(1),
    );
    write_conv_db(
        &base.join("cli").join("conversations").join("cli-sub.db"),
        &pb,
    );

    let doc = run_tools_json(
        &base.join("home"),
        &[
            "tools",
            "--agent",
            "antigravity",
            "--antigravity-root",
            desk_brain.to_str().expect("utf8"),
            "--antigravity-cli-root",
            cli_brain.to_str().expect("utf8"),
            "--since",
            SINCE,
            "--json",
        ],
    );
    let roots = doc["roots"].as_array().expect("roots");
    let agents: Vec<&str> = roots.iter().filter_map(|r| r["agent"].as_str()).collect();
    assert!(agents.contains(&"antigravity-desktop"), "{agents:?}");
    assert!(agents.contains(&"antigravity-cli"), "{agents:?}");
    let cli_root = roots
        .iter()
        .find(|r| r["agent"] == "antigravity-cli")
        .expect("cli");
    // Production hierarchy rollup: cli-sub is orphaned_subagent, SYSTEM_MESSAGE contributes 0 tokens.
    assert_eq!(cli_root["hierarchy"]["orphaned_subagents"], json!(1));
    assert_eq!(cli_root["hierarchy"]["unique_total_tokens"], json!(120));
}

#[test]
fn a1_duplicate_ids_conflicting_json_parents_hint_descendants_and_combined_diff() {
    // 1. Duplicate conversation IDs in build_hierarchy must never double-count descendants/usage.
    let mut dup_sub = meta_node("sub-1", Some("main-1"), Some(1));
    dup_sub.source = MetadataSource::JsonFallback;
    let metas = vec![
        meta_node("main-1", None, None),
        meta_node("sub-1", Some("main-1"), Some(1)),
        dup_sub,
    ];
    let usage = HashMap::from([
        ("main-1".to_owned(), usage_in(1_000)),
        ("sub-1".to_owned(), usage_in(500)),
    ]);
    let tree = build_hierarchy(&metas, &usage);
    assert_eq!(tree["main-1"].descendants, 1);
    assert_eq!(tree["main-1"].inclusive_usage.total(), 1_500);

    // 2. Descendant of a hint-only orphan stays OrphanedSubagent at depth 2.
    let mut hint_orphan = meta_node("hint-only", None, None);
    hint_orphan.subagent_role = Some("orphan-role".to_owned());
    let hint_child = meta_node("hint-child", Some("hint-only"), Some(2));
    let otree = build_hierarchy(
        &[hint_orphan, hint_child],
        &HashMap::from([
            ("hint-only".to_owned(), usage_in(100)),
            ("hint-child".to_owned(), usage_in(50)),
        ]),
    );
    assert_eq!(
        (otree["hint-only"].status, otree["hint-only"].depth),
        (HierarchyStatus::OrphanedSubagent, 1)
    );
    assert_eq!(
        (otree["hint-child"].status, otree["hint-child"].depth),
        (HierarchyStatus::OrphanedSubagent, 2)
    );
    assert_eq!(otree["hint-only"].inclusive_usage.total(), 150);

    // 3. Conflicting JSON parents resolve deterministically (lexicographical) with explicit conflict.
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a1-r2-regressions");
    let _ = std::fs::remove_dir_all(&base);
    let brain = base.join("brain");
    for p in ["parent-b", "parent-a"] {
        let sd = brain.join(p).join(".system_generated").join("subagents");
        std::fs::create_dir_all(&sd).expect("sd");
        std::fs::write(sd.join("shared.json"), r#"{"conversationId":"shared"}"#).expect("j");
    }
    let jmap = read_subagent_json_fallback(&brain);
    let resolved = resolve_metadata(&brain, "shared", &jmap);
    assert_eq!(resolved.parent_conversation_id.as_deref(), Some("parent-a"));
    assert!(
        resolved
            .conflict
            .as_deref()
            .is_some_and(|c| c.contains("parent-a") && c.contains("parent-b"))
    );
}

fn assert_diff_roots(
    home: &Path,
    before: &Path,
    after: &Path,
    agent: &str,
    expected_agents: &[&str],
) {
    let args = [
        "diff",
        before.to_str().expect("utf8"),
        after.to_str().expect("utf8"),
        "--agent",
        agent,
        "--since",
        SINCE,
        "--json",
    ];
    let doc = run_tools_json(home, &args);
    let roots = doc["roots"].as_array().expect("roots");
    assert_eq!(roots.len(), expected_agents.len(), "{roots:?}");
    let actual: Vec<&str> = roots.iter().filter_map(|r| r["agent"].as_str()).collect();
    assert_eq!(actual, expected_agents);
    assert!(
        roots
            .iter()
            .all(|r| r["files_with_records"].as_u64().unwrap_or(0) > 0),
        "every scanned diff root must contain records: {roots:?}"
    );
}

#[test]
fn a1_combined_antigravity_diff_scans_both_desktop_and_cli_subdirs() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a1-diff-combined");
    let _ = std::fs::remove_dir_all(&base);
    let before = base.join("before");
    let after = base.join("after");
    let steps = sample_steps("cargo test | tail -n 5");
    for (dir, id) in [
        (before.join("antigravity-desktop"), "d1"),
        (before.join("antigravity-cli"), "c1"),
        (after.join("antigravity-desktop"), "d2"),
        (after.join("antigravity-cli"), "c2"),
    ] {
        write_transcript(&dir, id, &steps);
    }
    let home = base.join("home");
    assert_diff_roots(
        &home,
        &before,
        &after,
        "antigravity",
        &[
            "antigravity-desktop",
            "antigravity-cli",
            "antigravity-desktop",
            "antigravity-cli",
        ],
    );
    assert_diff_roots(
        &home,
        &before,
        &after,
        "antigravity-desktop",
        &["antigravity-desktop", "antigravity-desktop"],
    );
    assert_diff_roots(
        &home,
        &before,
        &after,
        "antigravity-cli",
        &["antigravity-cli", "antigravity-cli"],
    );
    // Also exercise fallback when `--agent antigravity` points directly at a flat brain dir.
    let flat = base.join("flat");
    write_transcript(&flat, "f1", &steps);
    for (sel, expected) in [
        ("antigravity", "antigravity-desktop"),
        ("antigravity-desktop", "antigravity-desktop"),
        ("antigravity-cli", "antigravity-cli"),
    ] {
        assert_diff_roots(&home, &flat, &flat, sel, &[expected, expected]);
    }
}
