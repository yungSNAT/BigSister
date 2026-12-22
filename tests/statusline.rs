//! Integration tests for `bigsister statusline`.

use std::path::PathBuf;
use std::process::Command;

use jiff::Timestamp;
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

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .output()
        .expect("runs bigsister")
}

#[test]
fn sample_statusline_text_json_and_share_output_single_privacy_safe_line() {
    let text_out = run_cli(&["statusline", "--sample"]);
    assert!(text_out.status.success());
    let text = String::from_utf8(text_out.stdout).expect("utf-8");
    assert_eq!(text.lines().count(), 1, "{text:?}");
    assert!(text.starts_with("bigsister: $0.01 est | "), "{text}");
    assert!(text.contains(" tok | "), "{text}");
    assert!(text.contains("% cache | block idle"), "{text}");

    let share_out = run_cli(&["statusline", "--sample", "--share"]);
    assert!(share_out.status.success());
    assert_eq!(String::from_utf8(share_out.stdout).expect("utf-8"), text);

    let json_out = run_cli(&["statusline", "--sample", "--json", "--usd-per-mtok", "10"]);
    assert!(json_out.status.success());
    let raw = String::from_utf8(json_out.stdout).expect("utf-8");
    assert_eq!(raw.lines().count(), 1, "{raw:?}");
    let doc: Value = serde_json::from_str(&raw).expect("valid JSON");
    assert_eq!(doc["records_scanned"], json!(true));
    assert_eq!(doc["usd_basis"], json!("usd_per_mtok"));
    assert_eq!(doc["replies"], json!(12));
    assert_eq!(doc["block"], Value::Null);
}

fn live_reply_line(ts: &str) -> String {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "sessionId": "sess-live",
        "message": {
            "id": "m-live",
            "model": "claude-sonnet-4-5-20250929",
            "usage": {
                "input_tokens": 100_000,
                "output_tokens": 2_000,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 300_000,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 0,
                    "ephemeral_1h_input_tokens": 0
                }
            }
        }
    })
    .to_string()
}

#[test]
fn statusline_reports_empty_window_and_active_live_block() {
    let dir = TempDir::new("statusline-live");
    let proj = dir.0.join("proj");
    std::fs::create_dir_all(&proj).expect("mkdir");
    let root = dir.0.to_str().expect("utf-8");

    let empty = run_cli(&[
        "statusline",
        "--agent",
        "claude",
        "--since",
        "24h",
        "--claude-root",
        root,
    ]);
    assert!(empty.status.success());
    assert_eq!(
        String::from_utf8(empty.stdout).expect("utf-8"),
        "bigsister: no records\n"
    );

    let line = live_reply_line(&Timestamp::now().to_string());
    std::fs::write(proj.join("s.jsonl"), format!("{line}\n")).expect("write");

    let live = run_cli(&[
        "statusline",
        "--agent",
        "claude",
        "--since",
        "24h",
        "--claude-root",
        root,
        "--usd-per-mtok",
        "10",
        "--json",
    ]);
    assert!(live.status.success());
    let doc: Value = serde_json::from_slice(&live.stdout).expect("valid JSON");
    assert_eq!(doc["records_scanned"], json!(true));
    assert_eq!(doc["replies"], json!(1));
    assert_eq!(doc["cache_hit_pct"], json!(75.0));
    assert!(doc["block"].is_object(), "{doc}");
    assert!(doc["block"]["remaining_mins"].as_i64().unwrap_or(0) > 0);
}

#[test]
fn statusline_rejects_unsupported_flags_with_exit_one() {
    let out = run_cli(&["statusline", "--sample", "--markdown"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("statusline does not take --markdown"));
}
