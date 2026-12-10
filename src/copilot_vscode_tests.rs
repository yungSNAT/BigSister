use std::path::PathBuf;

use super::*;

const SNAPSHOT_DOC: &str = r#"{
    "sessionId": "ws-1",
    "creationDate": 1765000000000,
    "requests": [
        {
            "requestId": "req-1",
            "timestamp": 1765000001000,
            "modelId": "claude-sonnet-4-6",
            "result": {"metadata": {"promptTokens": 1000, "outputTokens": 100, "cachedTokens": 200}}
        },
        {
            "requestId": "req-1",
            "timestamp": 1765000002000,
            "result": {
                "metadata": {
                    "model": "claude-sonnet-4-6",
                    "promptTokens": 3000,
                    "usage": {"outputTokens": 250, "cacheReadTokens": 500},
                    "toolCallRounds": [{"toolCalls": [{"id": "tc-1", "name": "read_file"}]}]
                }
            }
        },
        {
            "requestId": "req-2",
            "usage": {"inputTokens": 400, "outputTokens": 0}
        }
    ]
}"#;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-copilot-vscode-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

#[test]
fn vscode_reconciles_cumulative_snapshots_and_merges_split_usage() {
    let parsed = parse_session_document(SNAPSHOT_DOC);
    assert_eq!(parsed.skipped, 0);
    assert_eq!(parsed.lines.len(), 2);
    assert!(parsed.lines[0].contains("\"message\":{\"model\":\"claude-sonnet-4-6\""));
    let v0: Value = serde_json::from_str(&parsed.lines[0]).expect("json");
    assert_eq!(v0["message"]["usage"]["input_tokens"], 3000);
    assert_eq!(v0["message"]["usage"]["output_tokens"], 250);
    assert_eq!(v0["message"]["usage"]["cache_read_input_tokens"], 500);
    assert_eq!(v0["message"]["content"][0]["name"], "read_file");

    let v1: Value = serde_json::from_str(&parsed.lines[1]).expect("json");
    assert_eq!(v1["message"]["model"], "unknown");
    assert_eq!(v1["message"]["usage"]["input_tokens"], 400);
    assert_eq!(v1["message"]["usage"]["output_tokens"], 0);
}

#[test]
fn vscode_reconciles_across_files_and_deduplicates_unidentified_snapshots() {
    let empty = parse_session_document("   ");
    assert!(empty.lines.is_empty());
    assert_eq!(empty.skipped, 0);

    let f1 = "{\"sessionId\":\"s1\",\"timestamp\":\"2026-12-09T01:00:00Z\",\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":10}}\nnot json\n";
    let f2 = "{\"sessionId\":\"s1\",\"requests\":[123,{\"timestamp\":\"2026-12-09T01:00:00Z\",\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":25,\"outputTokens\":5}}]}\n";

    let tmp = temp_dir("root");
    let nested = tmp.join("workspaceStorage/hash1/chatSessions");
    std::fs::create_dir_all(&nested).expect("mkdir");
    std::fs::write(nested.join("a.json"), f1).expect("write a");
    std::fs::write(nested.join("b.json"), f2).expect("write b");
    std::fs::write(nested.join("bad_utf8.json"), [0xff_u8, 0xfe]).expect("write bad");
    std::fs::write(nested.join("ignore.txt"), "ignored").expect("write txt");
    let sessions = read_root(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions.iter().filter(|r| r.is_err()).count(), 1);
    let s = sessions.iter().find_map(|r| r.as_ref().ok()).expect("ok");
    assert_eq!(s.skipped, 2);
    assert_eq!(s.lines.len(), 1);
    let v: Value = serde_json::from_str(&s.lines[0]).expect("json");
    assert_eq!(v["message"]["usage"]["input_tokens"], 25);
    assert_eq!(v["message"]["usage"]["output_tokens"], 5);
}

#[test]
fn vscode_enforces_caps_depth_blank_jsonl_and_tool_round_edges() {
    let tmp = temp_dir("edges");
    assert!(read_root(&tmp.join("missing")).is_empty());
    assert!(read_docs_capped(&tmp, 16).is_err());
    let deep = tmp.join("a/b/c/d/e/f");
    std::fs::create_dir_all(&deep).expect("mkdir");
    let big = deep.join("big.json");
    std::fs::write(&big, "{\"sessionId\":\"s\"}").expect("write");
    assert!(read_root(&tmp).is_empty());
    assert!(
        read_file_capped(&big, 4)
            .err()
            .expect("err")
            .contains("4-byte")
    );
    assert!(read_file(&big).is_ok());

    let blank_jsonl = "\n{\"requestId\":\"b1\",\"usage\":{\"inputTokens\":5}}\n\nnot-json\n";
    let parsed = parse_session_document(blank_jsonl);
    assert_eq!(parsed.lines.len(), 1);
    assert_eq!(parsed.skipped, 1);

    let docs = vec![
        json!({"requestId": "r1", "usage": {"inputTokens": 1}}),
        json!({"requestId": "r2", "usage": {"inputTokens": 2}}),
    ];
    let capped = reconcile_requests_capped(&docs, 1);
    assert_eq!(capped.lines.len(), 1);
    assert_eq!(capped.skipped, 1);

    let req = json!({
        "result": {"metadata": {"toolCallRounds": [
            {},
            {"toolCalls": [{"id": "no-name"}, {"name": "run_cmd"}]}
        ]}}
    });
    assert!(extract_vscode_usage(&req).is_none());
    let tools = extract_vscode_tools(&req, 7);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["id"], "vscode:1:1:run_cmd");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn vscode_skips_symlink_directories() {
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
fn vscode_keeps_unidentified_requests_and_sessionless_files_separate() {
    let doc = r#"{
        "sessionId": "s-sep",
        "creationDate": 1765000000000,
        "requests": [
            {"modelId": "gpt-4o", "usage": {"inputTokens": 100}},
            {"modelId": "gpt-4o", "usage": {"inputTokens": 200}}
        ]
    }"#;
    let parsed = parse_session_document(doc);
    assert_eq!(parsed.lines.len(), 2);

    let tmp = temp_dir("isolated");
    std::fs::write(
        tmp.join("f1.json"),
        r#"{"requestId":"r1","usage":{"inputTokens":10}}"#,
    )
    .expect("w1");
    std::fs::write(
        tmp.join("f2.json"),
        r#"{"requestId":"r1","usage":{"inputTokens":20}}"#,
    )
    .expect("w2");
    let merged = read_root(&tmp).into_iter().next().unwrap().expect("ok");
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(merged.lines.len(), 2);
}

#[test]
fn vscode_bounds_ids_memory_and_ignores_unrelated_workspace_json() {
    // Oversized UTF-8 sessionId rejected without truncation collision; tight aggregate memory budget enforced.
    let big_sid = format!("a{}", "é".repeat(200));
    assert!(!is_copilot_session_doc(&json!(123)));
    let docs = vec![
        json!({
            "sessionId": big_sid,
            "requests": [
                {"requestId": "r1", "usage": {"inputTokens": 10}},
                {"requestId": "r2", "usage": {"inputTokens": 20}}
            ]
        }),
        json!({
            "sessionId": "ok-s",
            "requests": [
                {"requestId": "r1", "usage": {"inputTokens": 10}},
                {"requestId": "r2", "usage": {"inputTokens": 20}}
            ]
        }),
    ];
    let tight = reconcile_requests_bounded(&docs, 100, 200);
    assert!(tight.lines.len() <= 1);
    assert!(tight.skipped >= 3);

    // Unrelated JSON in workspaceStorage outside chatSessions is ignored; generic doc without Copilot markers skipped.
    let tmp = temp_dir("ws-filter");
    let ws = tmp.join("workspaceStorage").join("hash1");
    std::fs::create_dir_all(ws.join("chatSessions")).expect("mkdir");
    std::fs::write(
        ws.join("unrelated.json"),
        r#"{"usage":{"inputTokens":99999}}"#,
    )
    .expect("write unrelated");
    std::fs::write(
        ws.join("chatSessions").join("generic.json"),
        r#"{"usage":{"inputTokens":77777}}"#,
    )
    .expect("write generic");
    std::fs::write(
        ws.join("chatSessions").join("real.json"),
        r#"{"sessionId":"s-real","requests":[{"requestId":"r1","modelId":"gpt-4o","usage":{"inputTokens":55}}]}"#,
    )
    .expect("write real");
    let res = read_root(&tmp.join("workspaceStorage"))
        .into_iter()
        .next()
        .unwrap()
        .expect("ok");
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(res.lines.len(), 1);
    assert!(res.lines[0].contains("\"input_tokens\":55"));
    assert!(!res.lines[0].contains("99999"));
    assert!(!res.lines[0].contains("77777"));
}

#[test]
fn vscode_rejects_oversized_ids_and_enforces_retained_budget_on_updates() {
    let prefix = "p".repeat(MAX_ID_BYTES);
    let docs = vec![
        json!({
            "sessionId": format!("{prefix}-session"),
            "requests": [{"requestId": "r1", "modelId": "gpt-4o", "usage": {"inputTokens": 10}}]
        }),
        json!({
            "sessionId": "s1",
            "requests": [
                {"requestId": format!("{prefix}-a"), "modelId": "gpt-4o", "usage": {"inputTokens": 10}},
                {"requestId": format!("{prefix}-b"), "modelId": "gpt-4o", "usage": {"inputTokens": 20}},
                {"requestId": "ok-1", "modelId": "gpt-4o", "usage": {"inputTokens": 30}}
            ]
        }),
    ];
    let mut state = VscodeState::default();
    state.fold_docs(&docs, "def", 16, 146);
    // Same-size update at exact 146-byte capacity succeeds (zero net retained growth),
    // while a timestamp growth update exceeding 146 bytes is rejected.
    let updates = vec![json!({
        "sessionId": "s1",
        "requests": [
            {"requestId": "ok-1", "modelId": "gpt-4o", "usage": {"inputTokens": 45}},
            {"requestId": "ok-1", "modelId": "gpt-4o", "timestamp": "2026-12-10T00:00:00Z", "usage": {"inputTokens": 99}}
        ]
    })];
    state.fold_docs(&updates, "def", 16, 146);
    let res = state.finish();
    assert_eq!(res.lines.len(), 1);
    assert!(res.lines[0].contains("\"input_tokens\":45"));
    assert_eq!(res.skipped, 4);
}

#[test]
fn vscode_restricts_workspace_storage_from_parent_and_workspace_roots() {
    let tmp = temp_dir("ws-parent");
    let ws = tmp.join("workspaceStorage").join("hash-1");
    std::fs::create_dir_all(ws.join("chatSessions")).expect("mkdir");
    std::fs::write(
        ws.join("workspace.json"),
        r#"{"sessionId":"fake","folder":"x"}"#,
    )
    .expect("write ws");
    std::fs::write(
        ws.join("leak.json"),
        r#"{"sessionId":"s-leak","requests":[{"requestId":"r-leak","modelId":"gpt-4o","usage":{"inputTokens":999}}]}"#,
    )
    .expect("write leak");
    std::fs::write(
        ws.join("chatSessions").join("generic.json"),
        r#"{"sessionId":"not-copilot","other":123}"#,
    )
    .expect("write generic");
    std::fs::write(
        ws.join("chatSessions").join("real.json"),
        r#"{"sessionId":"s-ok","requests":[{"requestId":"r1","modelId":"gpt-4o","usage":{"inputTokens":42}}]}"#,
    )
    .expect("write real");
    let chat_dir = ws.join("chatSessions");
    let dotdot_root = chat_dir.join("..");
    for root in [&tmp, &ws, &chat_dir, &dotdot_root] {
        let res = read_root(root).into_iter().next().unwrap().expect("ok");
        assert_eq!(res.lines.len(), 1);
        assert!(res.lines[0].contains("\"input_tokens\":42"));
        assert_eq!(res.skipped, 1);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
