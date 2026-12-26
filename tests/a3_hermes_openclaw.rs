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

/// A session's totals give no prompt size, so a model priced by it stays unpriced; one
/// with a single rate, and Reformed Agent's records of single calls, are priced.
#[test]
fn hermes_session_totals_leave_a_model_priced_by_prompt_size_unpriced() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-hermes-tiers");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("mkdir");
    Connection::open(base.join("state.db"))
        .expect("open")
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, started_at REAL,
               input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER,
               cache_write_tokens INTEGER);
             INSERT INTO sessions VALUES
               ('s1', 'claude-haiku-5-5', 1796083200, 150000, 1000, 0, 0),
               ('s2', 'claude-opus-5-6', 1796083200, 150000, 1000, 0, 0);",
        )
        .expect("totals");
    Connection::open(base.join("sessions.db"))
        .expect("open")
        .execute_batch(
            "CREATE TABLE request_usage (id INTEGER PRIMARY KEY, session_id TEXT, model TEXT,
               prompt_tokens INTEGER, completion_tokens INTEGER, cache_read_tokens INTEGER,
               cache_write_tokens INTEGER, created_at TEXT);
             INSERT INTO request_usage VALUES (1, 'r1', 'gpt-6.3-astra', 300000, 1000, 0, 0,
               '2026-12-01T00:00:00Z');",
        )
        .expect("calls");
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
    let costs = |model: &str| {
        let row = model_row(&json, model);
        [
            "input_usd_est",
            "unpriced_replies",
            "output_usd_est",
            "unpriced_output_tokens",
        ]
        .map(|column| row[column].as_f64().expect("number"))
    };
    assert_eq!(costs("claude-haiku-5-5"), [0.0, 1.0, 0.0, 1000.0]);
    assert_eq!(costs("claude-opus-5-6"), [0.6, 0.0, 0.02, 0.0]);
    assert_eq!(costs("gpt-6.3-astra"), [4.8, 0.0, 0.06, 0.0]);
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

/// The `gpt-5.5` input tokens `--agent hermes` counts with home folder `home`.
fn hermes_input(home: &Path, extra: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .env("HOME", home)
        .env("USERPROFILE", home)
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
    let report = serde_json::from_slice(&out.stdout).expect("json");
    model_row(&report, "gpt-5.5")["input_tokens"].clone()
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
    let input = |extra: &[&str]| hermes_input(&home, extra);
    assert_eq!(input(&[]), 300);
    // Reformed Agent still uses its earlier home where an upgrade finds one.
    let earlier = home.join(".hermes-agent-ultra");
    std::fs::rename(&reformed, &earlier).expect("the earlier home");
    assert_eq!(input(&[]), 300);
    std::fs::rename(&earlier, &reformed).expect("the present home");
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

/// Seeds Hermes Agent store `db` with one 77-token session for each of `ids`.
fn seed_hermes(db: &Path, ids: &[&str]) {
    std::fs::create_dir_all(db.parent().expect("home")).expect("mkdir");
    let c = Connection::open(db).expect("open");
    c.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, started_at REAL,
           input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER,
           cache_write_tokens INTEGER);",
    )
    .expect("schema");
    for id in ids {
        c.execute(
            "INSERT INTO sessions VALUES (?1, 'gpt-5.5', 1796083200, 77, 6, 0, 0)",
            [id],
        )
        .expect("session");
    }
}

#[cfg(unix)]
#[test]
fn linked_default_homes_are_read_once_and_given_ones_still_overlap() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-linked-homes");
    let _ = std::fs::remove_dir_all(&base);
    for (tag, real, link) in [
        ("reformed", ".hermes", ".reformed-agent"),
        ("hermes", ".reformed-agent", ".hermes"),
    ] {
        let home = base.join(tag);
        seed_hermes(&home.join(real).join("state.db"), &["s1"]);
        std::os::unix::fs::symlink(home.join(real), home.join(link)).expect("link");
        let run = |args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_bigsister"))
                .env("HOME", &home)
                .env_remove("XDG_CONFIG_HOME")
                .args(["--since", "2020-01-01", "--json"])
                .args(args)
                .output()
                .expect("run")
        };
        for args in [&["all"][..], &["--agent", "hermes", "models"]] {
            let out = run(args);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{tag} {args:?}: {err}");
            let doc: Value = serde_json::from_slice(&out.stdout).expect("json");
            assert_eq!(model_row(&doc, "gpt-5.5")["input_tokens"], 77, "{tag}");
        }
        let given = [home.join(real), home.join(link)].map(|p| p.display().to_string());
        let out = run(&[
            "--hermes-root",
            &given[0],
            "--hermes-root",
            &given[1],
            "models",
        ]);
        assert_eq!(out.status.code(), Some(1), "{tag}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("hermes transcript folders overlap"), "{err}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_session_copied_into_another_hermes_home_counts_in_the_first_given() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a3-copied-homes");
    let _ = std::fs::remove_dir_all(&base);
    let [first, copy] = ["first", "copy"].map(|n| base.join(n));
    seed_hermes(&first.join("state.db"), &["s1", "s2"]);
    seed_hermes(&copy.join("state.db"), &["s1", "s2", "s3"]);
    let files = |a: &Path, b: &Path| {
        let json = run_bigsister(&[
            "--hermes-root",
            a.to_str().expect("utf8 path"),
            "--hermes-root",
            b.to_str().expect("utf8 path"),
            "--agent",
            "hermes",
            "--since",
            "2020-01-01",
            "models",
            "--json",
        ]);
        assert_eq!(model_row(&json, "gpt-5.5")["input_tokens"], 3 * 77);
        [0, 1].map(|i| json["roots"][i]["files"].as_u64().expect("files"))
    };
    assert_eq!(files(&first, &copy), [2, 1]);
    assert_eq!(files(&copy, &first), [3, 0]);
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
