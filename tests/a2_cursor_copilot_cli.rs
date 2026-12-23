//! Integration tests for A2 Cursor and Copilot CLI adapters.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

const SINCE: &str = "2026-12-01T00:00:00Z";
const SECRET: &str = "SUPER_SECRET_SENTINEL_A2_DO_NOT_LEAK";

fn run_raw(home: &Path, args: &[&str]) -> (String, String) {
    std::fs::create_dir_all(home).expect("home");
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .output()
        .expect("run bigsister");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "stderr={stderr}");
    (stdout, stderr)
}

fn run_json(home: &Path, args: &[&str]) -> Value {
    let (stdout, stderr) = run_raw(home, args);
    assert!(!stdout.contains(SECRET), "secret leaked to stdout");
    assert!(!stderr.contains(SECRET), "secret leaked to stderr");
    serde_json::from_str(&stdout).expect("json")
}

fn model_rows(doc: &Value) -> &Vec<Value> {
    doc["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("model rows")
}

fn write_jsonl(path: &Path, lines: &[Value]) -> String {
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).expect("json"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, &body).expect("write");
    body
}

#[test]
fn a2_cursor_merges_partial_updates_keeps_unknown_unpriced_and_never_leaks_secrets() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-cursor-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("cursor-proj").join("proj-a");
    std::fs::create_dir_all(&root).expect("mkdir");
    let file = root.join("chat.jsonl");
    let orig = write_jsonl(
        &file,
        &[
            json!({"sessionId":"s1","id":"ev1","messageId":"m1","timestamp":"2026-12-05T00:00:01Z","model":"claude-sonnet-4","prompt":SECRET,"usage":{"inputTokens":300,"outputTokens":50},"toolCalls":[{"id":"tc1","name":"Read","arguments":{"secret":SECRET}}]}),
            json!({"sessionId":"s1","id":"ev2","messageId":"m1","timestamp":"2026-12-05T00:00:02Z","status":"complete","text":SECRET}),
            json!({"sessionId":"s2","messageId":"m1","timestamp":"2026-12-05T00:00:03Z","usage":{},"message":{"usage":{"inputTokens":80,"outputTokens":10}}}),
            json!({"id":"old","timestamp":"2026-11-01T00:00:00Z","model":"claude-sonnet-4","usage":{"inputTokens":9999}}),
        ],
    );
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
        .expect("sonnet");
    assert_eq!(sonnet["input_tokens"], json!(300));
    assert_eq!(sonnet["output_tokens"], json!(50));
    let unknown = rows
        .iter()
        .find(|r| r["model"] == "unknown")
        .expect("unknown");
    assert_eq!(unknown["input_tokens"], json!(80));
    assert_eq!(unknown["unpriced_replies"], json!(1));
    assert!(
        unknown["input_usd_share"].is_null(),
        "unknown must stay unpriced: {unknown}"
    );
    assert_eq!(std::fs::read_to_string(&file).expect("read"), orig);
}

#[test]
fn a2_copilot_cli_reconciles_cumulative_mixed_mode_and_unpriced_unknown() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-copilot-cli-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("copilot-cli");
    std::fs::create_dir_all(&root).expect("mkdir");
    let file = root.join("events.jsonl");
    let orig = write_jsonl(
        &file,
        &[
            json!({"callId":"r1","sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gpt-5","cumulativeUsage":{"inputTokens":1000,"outputTokens":0}}),
            json!({"callId":"r1","sessionId":"s1","timestamp":"2026-12-05T00:00:02Z","model":"gpt-5","cumulativeUsage":{"inputTokens":5000,"outputTokens":0},"content":SECRET}),
            json!({"callId":"r1","sessionId":"s1","timestamp":"2026-12-05T00:00:03Z","model":"gpt-5","cumulativeUsage":{"inputTokens":3000,"outputTokens":0}}),
            json!({"callId":"c1","sessionId":"s2","timestamp":"2026-12-05T00:00:04Z","model":"gpt-5","usage":{"inputTokens":100,"outputTokens":10}}),
            json!({"callId":"c2","sessionId":"s2","timestamp":"2026-12-05T00:00:05Z","model":"gpt-5","usage":{"inputTokens":200,"outputTokens":20}}),
            json!({"sessionId":"s2","timestamp":"2026-12-05T00:00:06Z","model":"gpt-5","cumulativeUsage":{"inputTokens":300,"outputTokens":30}}),
            json!({"sessionId":"s2","timestamp":"2026-12-05T00:00:07Z","model":"gpt-5","cumulativeUsage":{"inputTokens":450,"outputTokens":30}}),
            json!({"sessionId":"s3","timestamp":"2026-12-05T00:00:08Z","usage":{"inputTokens":70,"outputTokens":5}}),
        ],
    );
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
    assert_eq!(gpt5["input_tokens"], json!(5450));
    let unknown = rows
        .iter()
        .find(|r| r["model"] == "unknown")
        .expect("unknown");
    assert_eq!(unknown["input_tokens"], json!(70));
    assert_eq!(unknown["unpriced_replies"], json!(1));
    assert!(
        unknown["input_usd_share"].is_null(),
        "unknown must stay unpriced: {unknown}"
    );
    assert_eq!(std::fs::read_to_string(&file).expect("read"), orig);
}

/// What a running total adds above the calls recorded one by one can span several calls,
/// so it gives no prompt size to choose a price tier by.
#[test]
fn a2_copilot_cli_running_totals_leave_a_model_priced_by_prompt_size_unpriced() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-copilot-cli-tiers");
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("copilot-cli");
    std::fs::create_dir_all(&root).expect("mkdir");
    let at = "2026-12-05T00:00:01Z";
    write_jsonl(
        &root.join("events.jsonl"),
        &[
            json!({"callId":"c1","sessionId":"call","timestamp":at,"model":"gpt-6.3-astra","usage":{"inputTokens":300_000,"outputTokens":1000}}),
            json!({"turnId":"t1","sessionId":"turn","timestamp":at,"model":"claude-haiku-5-5","totalUsage":{"inputTokens":150_000,"outputTokens":1000}}),
            json!({"sessionId":"session","timestamp":at,"model":"claude-haiku-5-5","cumulativeUsage":{"inputTokens":150_000,"outputTokens":1000}}),
            json!({"sessionId":"flat","timestamp":at,"model":"claude-opus-5-6","cumulativeUsage":{"inputTokens":150_000,"outputTokens":1000}}),
        ],
    );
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
    let costs = |model: &str| {
        let row = model_rows(&doc)
            .iter()
            .find(|r| r["model"] == model)
            .expect("model row");
        [
            "input_usd_est",
            "unpriced_replies",
            "output_usd_est",
            "unpriced_output_tokens",
        ]
        .map(|column| row[column].as_f64().expect("number"))
    };
    assert_eq!(costs("gpt-6.3-astra"), [4.8, 0.0, 0.06, 0.0]);
    assert_eq!(costs("claude-haiku-5-5"), [0.0, 2.0, 0.0, 2000.0]);
    assert_eq!(costs("claude-opus-5-6"), [0.6, 0.0, 0.02, 0.0]);
}

fn write_diff_tree(root: &Path, cur_in: u64, cop_in: u64) {
    let cur = root.join("cursor");
    let cop = root.join("copilot-cli");
    std::fs::create_dir_all(&cur).expect("mkdir");
    std::fs::create_dir_all(&cop).expect("mkdir");
    write_jsonl(
        &cur.join("s.jsonl"),
        &[
            json!({"id":"1","timestamp":"2026-12-05T00:00:01Z","model":"gemini-3.1-pro-preview","usage":{"inputTokens":cur_in,"outputTokens":10}}),
        ],
    );
    write_jsonl(
        &cop.join("e.jsonl"),
        &[
            json!({"sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gemini-3.1-pro-preview","cumulativeUsage":{"inputTokens":cop_in,"outputTokens":20}}),
        ],
    );
}

#[test]
fn a2_diff_supports_cursor_and_copilot_cli_subfolders() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-diff-e2e");
    let _ = std::fs::remove_dir_all(&base);
    write_diff_tree(&base.join("before"), 100_000, 200_000);
    write_diff_tree(&base.join("after"), 400_000, 500_000);
    let doc = run_json(
        &base.join("home"),
        &[
            "diff",
            base.join("before").to_str().expect("utf8"),
            base.join("after").to_str().expect("utf8"),
            "--since",
            SINCE,
            "--json",
        ],
    );
    let rows = doc["detectors"]["diff"]["tables"][0]["rows"]
        .as_array()
        .expect("diff rows");
    let tokens = rows
        .iter()
        .find(|r| r["metric"] == "input_tokens")
        .expect("input_tokens diff row");
    assert_eq!(tokens["before"], json!(300_000));
    assert_eq!(tokens["after"], json!(900_000));
    assert_eq!(tokens["delta"], json!(600_000));
    let usd = rows
        .iter()
        .find(|r| r["metric"] == "input_usd_est")
        .expect("input_usd_est diff row");
    assert!(usd["delta"].as_f64().expect("delta") > 0.0, "{usd}");
}
