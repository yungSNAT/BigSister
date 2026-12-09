//! Integration tests for A2 Cursor and Copilot CLI adapters.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

const SINCE: &str = "2026-12-01T00:00:00Z";

fn run_json(home: &Path, args: &[&str]) -> Value {
    std::fs::create_dir_all(home).expect("home");
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .expect("run bigsister");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn model_rows(doc: &Value) -> &Vec<Value> {
    doc["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("model rows")
}

#[test]
fn a2_cursor_cli_counts_model_usage_reconciles_duplicates_and_keeps_unknown_unpriced() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-cursor-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("cursor-proj").join("proj-a");
    std::fs::create_dir_all(&root).expect("mkdir");
    let lines = [
        json!({"id":"t1","timestamp":"2026-12-05T00:00:01Z","model":"claude-sonnet-4","usage":{"inputTokens":100,"outputTokens":20}}),
        json!({"id":"t1","timestamp":"2026-12-05T00:00:02Z","model":"claude-sonnet-4","usage":{"inputTokens":300,"outputTokens":50}}),
        json!({"id":"t2","timestamp":"2026-12-05T00:00:03Z","usage":{"input_tokens":80,"output_tokens":10}}),
        json!({"id":"t3","timestamp":"2026-12-05T00:00:04Z","usage":{}}),
    ];
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).expect("json"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(root.join("chat.jsonl"), body).expect("write");

    let doc = run_json(
        &base.join("home"),
        &[
            "models",
            "--agent",
            "cursor",
            "--cursor-root",
            base.join("cursor-proj").to_str().expect("utf8"),
            "--since",
            SINCE,
            "--json",
        ],
    );
    let rows = model_rows(&doc);
    let sonnet = rows
        .iter()
        .find(|r| r["model"] == "claude-sonnet-4")
        .expect("sonnet row");
    assert_eq!(sonnet["input_tokens"], json!(300));
    assert_eq!(sonnet["output_tokens"], json!(50));
    let unknown = rows
        .iter()
        .find(|r| r["model"] == "unknown")
        .expect("unknown row");
    assert_eq!(unknown["input_tokens"], json!(80));
}

#[test]
fn a2_copilot_cli_reconciles_1k_3k_5k_cumulative_snapshots_and_preserves_independent_calls() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-copilot-cli-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("copilot-cli");
    std::fs::create_dir_all(&root).expect("mkdir");
    let lines = [
        json!({"sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gpt-5","cumulativeUsage":{"inputTokens":1000,"outputTokens":0}}),
        json!({"sessionId":"s1","timestamp":"2026-12-05T00:00:02Z","model":"gpt-5","cumulativeUsage":{"inputTokens":3000,"outputTokens":0}}),
        json!({"sessionId":"s1","timestamp":"2026-12-05T00:00:03Z","model":"gpt-5","cumulativeUsage":{"inputTokens":5000,"outputTokens":0}}),
        json!({"callId":"c1","sessionId":"s2","timestamp":"2026-12-05T00:00:04Z","model":"gpt-5","usage":{"inputTokens":200,"outputTokens":40}}),
        json!({"callId":"c2","sessionId":"s2","timestamp":"2026-12-05T00:00:04Z","model":"gpt-5","usage":{"inputTokens":200,"outputTokens":40}}),
    ];
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).expect("json"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(root.join("events.jsonl"), body).expect("write");

    let doc = run_json(
        &base.join("home"),
        &[
            "models",
            "--agent",
            "copilot-cli",
            "--copilot-cli-root",
            root.to_str().expect("utf8"),
            "--since",
            SINCE,
            "--json",
        ],
    );
    let rows = model_rows(&doc);
    let gpt5 = rows.iter().find(|r| r["model"] == "gpt-5").expect("gpt-5");
    // 5,000 from s1 cumulative reconciliation + 200 + 200 from s2 distinct calls = 5,400 (never 9,400).
    assert_eq!(gpt5["input_tokens"], json!(5400));
    assert_eq!(gpt5["output_tokens"], json!(80));
}
