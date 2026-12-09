use std::path::Path;
use std::process::Command;

use rusqlite::{Connection, params};
use serde_json::Value;

const VSCODE_FIXTURE: &str = r#"{
    "sessionId": "vs-sess-1",
    "creationDate": 1765000000000,
    "requests": [
        {
            "requestId": "req-1",
            "timestamp": 1765000001000,
            "modelId": "claude-sonnet-4-6",
            "message": {"text": "SECRET_PROMPT_MUST_NOT_LEAK"},
            "result": {"metadata": {"promptTokens": 1000, "outputTokens": 50}}
        },
        {
            "requestId": "req-1",
            "timestamp": 1765000002000,
            "modelId": "claude-sonnet-4-6",
            "result": {"metadata": {"promptTokens": 5000, "outputTokens": 200, "cachedTokens": 1000}}
        },
        {
            "requestId": "req-2",
            "timestamp": 1765000003000,
            "usage": {"inputTokens": 300, "outputTokens": 40}
        }
    ]
}"#;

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

#[test]
fn copilot_vscode_e2e_reconciles_snapshots_and_prices_models() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-copilot-vscode-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("copilot-vscode/workspaceStorage/ws1/chatSessions");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("session.json"), VSCODE_FIXTURE).expect("write");

    let json = run_bigsister(&[
        "--agent",
        "copilot-vscode",
        "--copilot-vscode-root",
        base.join("copilot-vscode").to_str().unwrap(),
        "--since",
        "2020-01-01",
        "models",
        "--json",
    ]);
    assert!(!json.to_string().contains("SECRET_PROMPT_MUST_NOT_LEAK"));
    let rows = json["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("model rows");
    let sonnet = rows
        .iter()
        .find(|r| r["model"] == "claude-sonnet-4-6")
        .expect("sonnet");
    assert_eq!(sonnet["replies"], 1);
    assert_eq!(sonnet["input_tokens"], 5000);
    assert!(sonnet["input_usd_est"].as_f64().unwrap_or(0.0) > 0.0);

    let unknown = rows
        .iter()
        .find(|r| r["model"] == "unknown")
        .expect("unknown");
    assert_eq!(unknown["replies"], 1);
    assert_eq!(unknown["input_tokens"], 300);
    assert_eq!(unknown["input_usd_est"].as_f64().unwrap_or(-1.0), 0.0);
    assert_eq!(
        json["detectors"]["models"]["summary"]["replies_unpriced"],
        1
    );
    assert_eq!(
        json["detectors"]["models"]["summary"]["unpriced_input_tokens"],
        300
    );
}

fn seed_copilot_app_dbs(app_left: &Path, app_right: &Path) {
    let conn = Connection::open(app_left.join("copilot.db")).expect("open");
    conn.execute_batch(
        "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);
         CREATE TABLE auth_tokens (secret TEXT);
         INSERT INTO auth_tokens VALUES ('SECRET_TOKEN_XYZ');",
    )
    .expect("schema");
    conn.execute(
        "INSERT INTO chat_turns VALUES (?1, ?2, ?3, ?4)",
        params![
            "app-s1",
            "t1",
            1765000001000_i64,
            r#"{"model":"claude-opus-5-5","usage":{"inputTokens":2000,"outputTokens":100}}"#
        ],
    )
    .expect("ins1");
    conn.execute(
        "INSERT INTO chat_turns VALUES (?1, ?2, ?3, ?4)",
        params![
            "app-s1",
            "t1",
            1765000002000_i64,
            r#"{"model":"claude-opus-5-5","usage":{"inputTokens":4000,"outputTokens":200}}"#
        ],
    )
    .expect("ins2");

    let wal_conn = Connection::open(app_left.join("busy.db")).expect("open wal");
    wal_conn
        .execute_batch(
            "CREATE TABLE chat_turns (session_id TEXT, turn_id TEXT, created_at INTEGER, data TEXT);",
        )
        .expect("schema wal");
    std::fs::write(app_left.join("busy.db-wal"), b"uncheckpointed").expect("wal");

    let r_conn = Connection::open(app_right.join("copilot.db")).expect("open right");
    r_conn
        .execute_batch(
            "CREATE TABLE messages (session_id TEXT, id TEXT, created_at INTEGER, data TEXT);
             INSERT INTO messages VALUES ('app-s2', 'm1', 1765000003000, '{\"model\":\"claude-opus-5-5\",\"usage\":{\"inputTokens\":6000,\"outputTokens\":300}}');",
        )
        .expect("seed right");
}

#[test]
fn copilot_app_e2e_sqlite_snapshot_isolates_wal_and_supports_diff() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a2-copilot-app-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let left = base.join("left");
    let right = base.join("right");
    let app_left = left.join("copilot-app");
    let app_right = right.join("copilot-app");
    std::fs::create_dir_all(&app_left).expect("mkdir left");
    std::fs::create_dir_all(&app_right).expect("mkdir right");
    seed_copilot_app_dbs(&app_left, &app_right);

    let models_json = run_bigsister(&[
        "--agent",
        "copilot-app",
        "--copilot-app-root",
        app_left.to_str().unwrap(),
        "--since",
        "2020-01-01",
        "models",
        "--json",
    ]);
    assert!(!models_json.to_string().contains("SECRET_TOKEN_XYZ"));
    assert!(!app_left.join("busy.db-shm").exists());
    let rows = models_json["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("rows");
    let opus = rows
        .iter()
        .find(|r| r["model"] == "claude-opus-5-5")
        .expect("opus");
    assert_eq!(opus["replies"], 1);
    assert_eq!(opus["input_tokens"], 4000);
    assert!(opus["input_usd_est"].as_f64().unwrap_or(0.0) > 0.0);

    assert_copilot_app_diff(&left, &right);
}

fn assert_copilot_app_diff(left: &std::path::Path, right: &std::path::Path) {
    let diff_json = run_bigsister(&[
        "diff",
        "--json",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
    ]);
    assert_eq!(diff_json["records_scanned"], true);
    let diff_rows = diff_json["detectors"]["diff"]["tables"][0]["rows"]
        .as_array()
        .expect("diff rows");
    let metric = |name: &str| {
        diff_rows
            .iter()
            .find(|r| r["metric"] == name)
            .expect("metric row")
    };
    assert_eq!(metric("turns")["before"], 1);
    assert_eq!(metric("turns")["after"], 1);
    assert_eq!(metric("input_tokens")["before"], 4000);
    assert_eq!(metric("input_tokens")["after"], 6000);
    assert_eq!(metric("input_tokens")["delta"], 2000);
    assert_eq!(metric("output_tokens")["before"], 200);
    assert_eq!(metric("output_tokens")["after"], 300);
    assert_eq!(metric("output_tokens")["delta"], 100);
}
