//! Integration tests for `models --by-block` rolling 5-hour UTC billing windows.

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("bigsister-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).expect("mkdir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_models(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .output()
        .expect("runs bigsister");
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON")
}

fn reply_line(ts: &str, id: &str, input: u64, write: u64, read: u64, output: u64) -> String {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "sessionId": "sess-1",
        "message": {
            "id": id,
            "model": "claude-sonnet-4-5-20250929",
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_creation_input_tokens": write,
                "cache_read_input_tokens": read,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": write,
                    "ephemeral_1h_input_tokens": 0
                }
            }
        }
    })
    .to_string()
}

fn three_reply_fixture(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    let proj = dir.0.join("proj");
    std::fs::create_dir_all(&proj).expect("mkdir");
    let lines = [
        reply_line("2026-11-01T02:15:00Z", "m1", 100_000, 0, 0, 1_000),
        reply_line("2026-11-01T06:55:00Z", "m2", 200_000, 0, 0, 2_000),
        reply_line("2026-11-01T07:00:00Z", "m3", 400_000, 0, 0, 4_000),
    ]
    .join("\n");
    std::fs::write(proj.join("s.jsonl"), format!("{lines}\n")).expect("write");
    dir
}

#[test]
fn sample_models_by_block_adds_table_and_note_only_when_requested() {
    let without = run_models(&["models", "--sample", "--json"]);
    let sec_without = &without["detectors"]["models"];
    assert_eq!(sec_without["tables"].as_array().expect("tables").len(), 1);
    assert!(
        !sec_without["notes"]
            .as_array()
            .expect("notes")
            .iter()
            .any(|n| n.as_str().unwrap_or_default().contains("--by-block"))
    );

    let with = run_models(&["models", "--sample", "--by-block", "--json"]);
    let sec_with = &with["detectors"]["models"];
    let tables = sec_with["tables"].as_array().expect("tables");
    assert_eq!(tables.len(), 2);
    assert_eq!(
        tables[1]["title"],
        "By 5-hour UTC billing block, latest first"
    );
    let rows = tables[1]["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["block_start"], json!("2026-11-10T02:00Z"));
    assert_eq!(rows[0]["block_end"], json!("2026-11-10T07:00Z"));
    assert!(
        sec_with["notes"]
            .as_array()
            .expect("notes")
            .iter()
            .any(|n| n.as_str().unwrap_or_default().contains("--by-block"))
    );
}

#[test]
fn rolling_five_hour_blocks_cluster_and_price_at_usd_rate() {
    let dir = three_reply_fixture("by-block-usd");
    let root = dir.0.to_str().expect("utf-8 path");
    let doc = run_models(&[
        "models",
        "--agent",
        "claude",
        "--since",
        "2026-11-01T00:00:00Z",
        "--claude-root",
        root,
        "--by-block",
        "--usd-per-mtok",
        "10",
        "--json",
    ]);
    let rows = doc["detectors"]["models"]["tables"][1]["rows"]
        .as_array()
        .expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["block_start"], json!("2026-11-01T07:00Z"));
    assert_eq!(rows[0]["block_end"], json!("2026-11-01T12:00Z"));
    assert_eq!(rows[0]["replies"], json!(1));
    assert_eq!(rows[0]["input_tokens"], json!(400_000));
    assert_eq!(rows[0]["input_usd_est"], json!(4.0));
    assert_eq!(rows[1]["block_start"], json!("2026-11-01T02:00Z"));
    assert_eq!(rows[1]["block_end"], json!("2026-11-01T07:00Z"));
    assert_eq!(rows[1]["replies"], json!(2));
    assert_eq!(rows[1]["input_tokens"], json!(300_000));
    assert_eq!(rows[1]["input_usd_est"], json!(3.0));
}

#[test]
fn rolling_five_hour_blocks_respect_limit_and_share_redaction() {
    let dir = three_reply_fixture("by-block-lim");
    let root = dir.0.to_str().expect("utf-8 path");
    let limited = run_models(&[
        "models",
        "--agent",
        "claude",
        "--since",
        "2026-11-01T00:00:00Z",
        "--claude-root",
        root,
        "--by-block",
        "--limit",
        "1",
        "--json",
    ]);
    let lim_table = &limited["detectors"]["models"]["tables"][1];
    assert_eq!(lim_table["rows"].as_array().expect("rows").len(), 1);
    assert_eq!(
        lim_table["rows"][0]["block_start"],
        json!("2026-11-01T07:00Z")
    );
    assert_eq!(lim_table["omitted"], json!(1));

    let shared = run_models(&[
        "models",
        "--agent",
        "claude",
        "--since",
        "2026-11-01T00:00:00Z",
        "--claude-root",
        root,
        "--by-block",
        "--share",
        "--json",
    ]);
    assert_eq!(
        shared["detectors"]["models"]["tables"]
            .as_array()
            .expect("tables")
            .len(),
        0
    );
}
