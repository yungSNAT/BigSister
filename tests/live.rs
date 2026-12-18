//! End-to-end tests for `bigsister live`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const SENTINEL_PROMPT: &str = "SENTINEL_SECRET_PROMPT_VALUE";
const SENTINEL_REPLY: &str = "SENTINEL_SECRET_REPLY_VALUE";
const SENTINEL_ENTRY: &str = "BAD ENTRYPOINT SENTINEL";

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_bigsister")
}

fn run(args: &[&str]) -> (i32, String, String) {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-home-empty");
    fs::create_dir_all(&home).expect("home folder");
    let out = Command::new(bin())
        .args(args)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", &home)
        .env_remove("APPDATA")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("run");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bigsister-live-it-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn write_jsonl(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let body = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(path, body).expect("write jsonl");
}

struct LiveFixture {
    dir: PathBuf,
    claude: PathBuf,
    claude_reg: PathBuf,
    codex: PathBuf,
    ag_brain: PathBuf,
    ag_cli: PathBuf,
}

fn seed_claude(claude: &Path) {
    write_jsonl(
        &claude.join("proj-a/11111111-aaaa-4aaa-8aaa-000000000001.jsonl"),
        &[
            json!({"type": "user", "cwd": "/work/alpha", "entrypoint": "claude-desktop",
                   "message": {"content": SENTINEL_PROMPT}}),
            json!({"type": "assistant", "timestamp": "2026-11-03T07:00:00Z",
                   "message": {"stop_reason": "tool_use", "content": [{"type": "text", "text": SENTINEL_REPLY}]}}),
        ],
    );
    write_jsonl(
        &claude.join("proj-a/11111111-aaaa-4aaa-8aaa-000000000002.jsonl"),
        &[
            json!({"type": "user", "cwd": "/work/beta", "entrypoint": SENTINEL_ENTRY,
                   "message": {"content": SENTINEL_PROMPT}}),
            json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit",
                   "timestamp": "2026-11-03T07:05:00Z",
                   "message": {"stop_reason": "stop_sequence", "content": [{"type": "text", "text": SENTINEL_REPLY}]}}),
        ],
    );
}

fn seed_codex(codex: &Path, id: &str, cwd: &str, with_limit: bool) {
    let mut lines = vec![
        json!({"timestamp": "2026-11-03T07:00:00Z", "type": "session_meta",
               "payload": {"id": id, "cwd": cwd}}),
        json!({"timestamp": "2026-11-03T07:01:00Z", "type": "event_msg",
               "payload": {"type": "task_started"}}),
    ];
    if with_limit {
        lines.push(json!({"timestamp": "2026-11-03T07:01:30Z", "type": "event_msg",
                          "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 53.5, "window_minutes": 10080, "resets_at": 1796000000}}}}));
        lines.push(json!({"timestamp": "2026-11-03T07:01:31Z", "type": "response_item",
                          "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": SENTINEL_PROMPT}]}}));
    }
    write_jsonl(
        &codex.join(format!("2026/11/03/rollout-2026-11-03T07-00-00-{id}.jsonl")),
        &lines,
    );
}

fn make_live_fixture(tag: &str) -> LiveFixture {
    let dir = temp_dir(tag);
    let claude = dir.join("claude");
    let claude_reg = dir.join("claude-sessions");
    let codex = dir.join("codex");
    let ag_brain = dir.join("ag/brain");
    let ag_cli = dir.join("ag-cli/brain");
    fs::create_dir_all(&claude_reg).expect("reg");
    seed_claude(&claude);
    seed_codex(
        &codex,
        "01a10000-1111-7000-8000-000000000001",
        "/work/gamma",
        true,
    );
    write_jsonl(
        &ag_brain.join("conv-desk-1/.system_generated/logs/transcript.jsonl"),
        &[json!({"type": "USER_INPUT", "content": SENTINEL_PROMPT})],
    );
    write_jsonl(
        &ag_cli.join("conv-cli-1/.system_generated/logs/transcript_full.jsonl"),
        &[json!({"type": "USER_INPUT", "content": SENTINEL_REPLY})],
    );
    LiveFixture {
        dir,
        claude,
        claude_reg,
        codex,
        ag_brain,
        ag_cli,
    }
}

#[test]
fn live_reports_all_agents_and_enforces_privacy() {
    let f = make_live_fixture("privacy");
    let (code, stdout, stderr) = run(&[
        "live",
        "--since",
        "2020-01-01",
        "--claude-root",
        f.claude.to_str().unwrap(),
        "--claude-sessions-root",
        f.claude_reg.to_str().unwrap(),
        "--codex-root",
        f.codex.to_str().unwrap(),
        "--antigravity-root",
        f.ag_brain.to_str().unwrap(),
        "--antigravity-cli-root",
        f.ag_cli.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    for probe in [
        SENTINEL_PROMPT,
        SENTINEL_REPLY,
        SENTINEL_ENTRY,
        "/work/alpha",
    ] {
        assert!(!stdout.contains(probe), "sentinel leaked into live output");
    }
    let parsed: Value = serde_json::from_str(&stdout).expect("json");
    let live = &parsed["detectors"]["live"]["summary"];
    assert_eq!(live["sessions"], 5);
    assert_eq!(live["limit_stops"], 1);
    assert_eq!(live["codex_limit_used_percent"], 53.5);
    let _ = fs::remove_dir_all(&f.dir);
}

#[test]
fn live_supports_session_filter_paths_formats_and_errors() {
    let f = make_live_fixture("opts");
    let (cl, reg) = (f.claude.to_str().unwrap(), f.claude_reg.to_str().unwrap());
    let (code_p, stdout_p, stderr_p) = run(&[
        "live",
        "--since",
        "2020-01-01",
        "--session",
        "01a10000-1111-7000-8000-000000000001",
        "--claude-root",
        cl,
        "--claude-sessions-root",
        reg,
        "--codex-root",
        f.codex.to_str().unwrap(),
        "--antigravity-root",
        f.ag_brain.to_str().unwrap(),
        "--antigravity-cli-root",
        f.ag_cli.to_str().unwrap(),
        "--paths",
        "--json",
    ]);
    assert_eq!(code_p, 0, "stderr: {stderr_p}");
    let p: Value = serde_json::from_str(&stdout_p).expect("json");
    assert_eq!(p["detectors"]["live"]["summary"]["sessions"], 1);
    assert!(stdout_p.contains("/work/gamma"));

    for fmt in [&[][..], &["--markdown"], &["--csv"], &["--html"]] {
        let mut args = vec![
            "live",
            "--since",
            "2020-01-01",
            "--claude-root",
            cl,
            "--claude-sessions-root",
            reg,
            "--agent",
            "claude",
        ];
        args.extend_from_slice(fmt);
        let (c, out, err) = run(&args);
        assert_eq!(c, 0, "stderr: {err}");
        assert!(!out.contains(SENTINEL_PROMPT) && !out.contains(SENTINEL_REPLY));
    }
    let (code_s, _, err_s) = run(&["live", "--sample"]);
    assert_eq!(code_s, 1);
    assert!(err_s.contains("--sample does not apply to live"));
    let _ = fs::remove_dir_all(&f.dir);
}
