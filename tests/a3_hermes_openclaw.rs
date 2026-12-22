use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;

/// What `bigsister` prints with `args`, which must succeed.
fn run(args: &[&str]) -> String {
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
    String::from_utf8(out.stdout).expect("utf8")
}

fn run_bigsister(args: &[&str]) -> Value {
    serde_json::from_str(&run(args)).expect("json")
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

/// OpenClaw's records keep tool inputs and results for the detectors, so the report is
/// where session text must not reach.
#[test]
fn openclaw_e2e_reads_agent_stores_and_reports_no_session_text() {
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
             '{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-12-01T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"ls"}},{"type":"toolCall","id":"c2","name":"write","arguments":{"path":"/w/b.rs","content":"SECRET_WRITE_MUST_NOT_LEAK"}}],"model":"claude-sonnet-4-6","usage":{"input":3000,"output":100,"cacheRead":50,"cacheWrite":0}}}', 0, NULL);
           INSERT INTO transcript_events VALUES ('s1', 3,
             '{"type":"message","id":"r1","parentId":"a1","timestamp":"2026-12-01T00:00:03.000Z","message":{"role":"toolResult","toolCallId":"c1","toolName":"bash","content":[{"type":"text","text":"SECRET_RESULT_MUST_NOT_LEAK"}],"isError":false}}', 0, NULL);
           INSERT INTO transcript_events VALUES ('s1', 4,
             '{"type":"message","id":"r2","parentId":"r1","timestamp":"2026-12-01T00:00:04.000Z","message":{"role":"toolResult","toolCallId":"c2","toolName":"write","content":[{"type":"text","text":"SECRET_RESULT_MUST_NOT_LEAK"}],"isError":true}}', 0, NULL);"#,
    )
    .expect("seed");
    drop(c);
    let root = base.to_str().expect("utf8 path");
    let args = |extra: &[&'static str]| {
        let mut args = vec!["--agent", "openclaw", "--openclaw-root", root];
        args.extend(["--since", "2020-01-01"]);
        args.extend(extra);
        args
    };
    let json = run_bigsister(&args(&["models", "--json"]));
    assert_eq!(model_row(&json, "claude-sonnet-4-6")["input_tokens"], 3000);
    for format in ["--markdown", "--json", "--html"] {
        let report = run(&args(&["all", "--paths", format]));
        assert!(report.contains("Bash"), "{format}: {report}");
        assert!(!report.contains("MUST_NOT_LEAK"), "{format}: {report}");
    }
    let text = run(&args(&["all", "--paths"]));
    assert!(
        text.contains("Bash") && !text.contains("MUST_NOT_LEAK"),
        "{text}"
    );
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
fn hermes_defaults_include_reformed_usage_unless_a_root_is_given() {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-reformed-defaults");
    let _ = std::fs::remove_dir_all(&home);
    let reformed = home.join(".reformed-agent");
    let hermes = home.join(if cfg!(windows) {
        "AppData/Local/hermes"
    } else {
        ".hermes"
    });
    std::fs::create_dir_all(&reformed).expect("reformed home");
    Connection::open(reformed.join("sessions.db"))
        .expect("open")
        .execute_batch(
            "CREATE TABLE request_usage (id INTEGER PRIMARY KEY, session_id TEXT, model TEXT,
                prompt_tokens INTEGER, completion_tokens INTEGER, cache_read_tokens INTEGER,
                cache_write_tokens INTEGER, created_at TEXT);
             INSERT INTO request_usage VALUES (1, 'shared', 'gpt-5.5', 420, 5, 100, 20,
                '2026-12-01T00:00:00Z');",
        )
        .expect("usage");
    let report = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .args(["--agent", "hermes", "--since", "2020-01-01"])
            .args(extra)
            .args(["models", "--json"])
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).expect("json")
    };
    let input = |extra: &[&str]| model_row(&report(extra), "gpt-5.5")["input_tokens"].clone();
    assert_eq!(input(&[]), 300);
    std::fs::create_dir_all(&hermes).expect("hermes home");
    Connection::open(hermes.join("state.db"))
        .expect("open")
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, started_at REAL,
                 input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER);
             INSERT INTO sessions VALUES ('shared', 'gpt-5.5', 1796083200, 77, 6, 0, 0);",
        )
        .expect("totals");
    assert_eq!(input(&[]), 377);
    assert_eq!(input(&["--hermes-root", hermes.to_str().unwrap()]), 77);
    assert_eq!(input(&["--hermes-root", reformed.to_str().unwrap()]), 300);
    let _ = std::fs::remove_dir_all(&home);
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
