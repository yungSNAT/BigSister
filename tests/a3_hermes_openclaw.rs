use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;

fn run_bigsister(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .output()
        .expect("run bigsister");
    assert!(
        out.status.success(),
        "bigsister {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(&String::from_utf8(out.stdout).expect("utf8")).expect("json")
}

fn model_row<'a>(json: &'a Value, model: &str) -> &'a Value {
    json["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("model rows")
        .iter()
        .find(|r| r["model"] == model)
        .unwrap_or_else(|| panic!("no {model} row in {json}"))
}

#[test]
fn hermes_e2e_prices_session_totals_without_session_text() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-hermes-e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("mkdir");
    let c = Connection::open(base.join("state.db")).expect("open");
    c.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, model TEXT,
           system_prompt TEXT, title TEXT, started_at REAL NOT NULL, input_tokens INTEGER,
           output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER);
         INSERT INTO sessions VALUES ('s1', 'cli', 'claude-sonnet-4-6', 'SECRET_PROMPT_MUST_NOT_LEAK',
           'SECRET_TITLE_MUST_NOT_LEAK', 1765000000, 4000, 200, 1000, 500);",
    )
    .expect("seed");
    drop(c);
    let json = run_bigsister(&[
        "--agent",
        "hermes",
        "--hermes-root",
        base.to_str().expect("utf8 path"),
        "--since",
        "2020-01-01",
        "models",
        "--json",
    ]);
    assert!(!json.to_string().contains("MUST_NOT_LEAK"));
    let row = model_row(&json, "claude-sonnet-4-6");
    assert_eq!(row["replies"], 1);
    assert_eq!(row["input_tokens"], 4000);
    assert!(row["input_usd_est"].as_f64().unwrap_or(0.0) > 0.0);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn openclaw_e2e_reads_agent_stores_without_message_text() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-openclaw-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let store = base.join("agents/main/agent");
    std::fs::create_dir_all(&store).expect("mkdir");
    let c = Connection::open(store.join("openclaw-agent.sqlite")).expect("open");
    c.execute_batch(
        r#"CREATE TABLE transcript_events (session_id TEXT NOT NULL, seq INTEGER NOT NULL,
             event_json TEXT, created_at INTEGER NOT NULL, event_zstd BLOB,
             PRIMARY KEY (session_id, seq));
           INSERT INTO transcript_events VALUES ('s1', 1,
             '{"type":"message","id":"u1","parentId":null,"timestamp":"2026-12-01T00:00:01.000Z","message":{"role":"user","content":"SECRET_PROMPT_MUST_NOT_LEAK"}}', 0, NULL);
           INSERT INTO transcript_events VALUES ('s1', 2,
             '{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-12-01T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}}],"model":"claude-sonnet-4-6","usage":{"input":3000,"output":100,"cacheRead":50,"cacheWrite":0}}}', 0, NULL);"#,
    )
    .expect("seed");
    drop(c);
    let root = base.to_str().expect("utf8 path");
    let json = run_bigsister(&[
        "--agent",
        "openclaw",
        "--openclaw-root",
        root,
        "--since",
        "2020-01-01",
        "models",
        "--json",
    ]);
    assert!(!json.to_string().contains("MUST_NOT_LEAK"));
    assert_eq!(model_row(&json, "claude-sonnet-4-6")["input_tokens"], 3000);
    let tools = run_bigsister(&[
        "--agent",
        "openclaw",
        "--openclaw-root",
        root,
        "--since",
        "2020-01-01",
        "tools",
        "--json",
    ]);
    assert!(tools.to_string().contains("\"Bash\""), "{tools}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_damaged_store_counts_as_one_unreadable_file() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-hermes-damaged");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("mkdir");
    std::fs::write(base.join("state.db"), vec![0xA5; 8192]).expect("write");
    let json = run_bigsister(&[
        "--agent",
        "hermes",
        "--hermes-root",
        base.to_str().expect("utf8 path"),
        "models",
        "--json",
    ]);
    let root = &json["roots"][0];
    assert_eq!(root["files"], 1, "{json}");
    assert_eq!(root["unreadable"], 1, "{json}");
    assert_eq!(root["unreadable_reasons"][0]["count"], 1, "{json}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn an_empty_home_reads_no_sessions() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-empty-homes");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("mkdir");
    for agent in ["hermes", "openclaw"] {
        let json = run_bigsister(&[
            "--agent",
            agent,
            &format!("--{agent}-root"),
            base.to_str().expect("utf8 path"),
            "models",
            "--json",
        ]);
        assert_eq!(json["records_scanned"], false, "{agent}: {json}");
    }
    let _ = std::fs::remove_dir_all(&base);
}
