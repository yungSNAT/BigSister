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
                    "usage": {"inputTokens": 3000, "outputTokens": 250, "cacheReadTokens": 500},
                    "toolCallRounds": [{"toolCalls": [{"id": "tc-1", "name": "read_file"}]}]
                }
            }
        },
        {
            "requestId": "req-2",
            "usage": {"inputTokens": 400, "outputTokens": 50}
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
fn vscode_reconciles_cumulative_snapshots_and_extracts_model_usage_and_tools() {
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
}

#[test]
fn vscode_handles_jsonl_malformed_lines_empty_and_root_discovery() {
    let empty = parse_session_document("   ");
    assert!(empty.lines.is_empty());
    assert_eq!(empty.skipped, 0);

    let jsonl = concat!(
        "{\"sessionId\":\"s1\",\"requestId\":\"r1\",\"timestamp\":\"2026-12-09T01:00:00Z\",\"model\":\"gpt-4o\",\"usage\":{\"inputTokens\":10}}\n",
        "not json\n",
        "{\"sessionId\":\"s1\",\"requests\":[123,{\"requestId\":\"r1\",\"usage\":{\"inputTokens\":25,\"outputTokens\":5}}]}\n"
    );
    let res = parse_session_document(jsonl);
    assert_eq!(res.skipped, 2);
    assert_eq!(res.lines.len(), 1);
    let v: Value = serde_json::from_str(&res.lines[0]).expect("json");
    assert_eq!(v["message"]["usage"]["input_tokens"], 25);
    assert_eq!(v["message"]["usage"]["output_tokens"], 5);

    let tmp = temp_dir("root");
    let nested = tmp.join("workspaceStorage/hash1/chatSessions");
    std::fs::create_dir_all(&nested).expect("mkdir");
    std::fs::write(nested.join("sess.json"), jsonl).expect("write");
    std::fs::write(nested.join("ignore.txt"), "ignored").expect("write txt");
    let sessions = read_root(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].is_ok());
}

#[test]
fn vscode_enforces_caps_depth_blank_jsonl_and_tool_round_edges() {
    let tmp = temp_dir("edges");
    assert!(read_root(&tmp.join("missing")).is_empty());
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

    let blank_jsonl = "\n{\"requestId\":\"r1\",\"usage\":{\"inputTokens\":5}}\n\nnot-json\n";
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
    assert_eq!(tools[0]["id"], "vscode:7:1:1");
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
