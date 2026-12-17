//! End-to-end tests for `bigsister live` and `bigsister stranded`.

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
    let out = Command::new(bin()).args(args).output().expect("run");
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

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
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
    let (code_p, stdout_p, stderr_p) = run(&[
        "live",
        "--since",
        "2020-01-01",
        "--session",
        "01a10000-1111-7000-8000-000000000001",
        "--claude-root",
        f.claude.to_str().unwrap(),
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

    for fmt in [
        &[][..],
        &["--markdown"][..],
        &["--csv"][..],
        &["--html"][..],
    ] {
        let mut args = vec![
            "live",
            "--since",
            "2020-01-01",
            "--claude-root",
            f.claude.to_str().unwrap(),
            "--agent",
            "claude",
        ];
        args.extend_from_slice(fmt);
        let (c, out, err) = run(&args);
        assert_eq!(c, 0, "stderr: {err}");
        assert!(!out.contains(SENTINEL_PROMPT));
        assert!(!out.contains(SENTINEL_REPLY));
    }
    let (code_s, _, err_s) = run(&["live", "--sample"]);
    assert_eq!(code_s, 1);
    assert!(err_s.contains("--sample does not apply to live"));
    let _ = fs::remove_dir_all(&f.dir);
}

fn configure_git(dir: &Path) {
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

fn seed_remote_clones(remote: &Path, work_root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let (dirty, unpushed, attended) = (
        work_root.join("alpha"),
        work_root.join("beta"),
        work_root.join("gamma"),
    );
    git(remote, &["init", "--bare"]);
    for r in [&dirty, &unpushed, &attended] {
        git(
            work_root,
            &["clone", remote.to_str().unwrap(), r.to_str().unwrap()],
        );
        configure_git(r);
    }
    fs::write(dirty.join("a.txt"), "one\n").expect("write");
    git(&dirty, &["add", "a.txt"]);
    git(&dirty, &["commit", "-m", "init"]);
    git(&dirty, &["push", "-u", "origin", "HEAD"]);
    for r in [&unpushed, &attended] {
        git(r, &["pull", "--ff-only"]);
    }
    (dirty, unpushed, attended)
}

fn seed_local_repo(path: &Path) {
    fs::create_dir_all(path).expect("local");
    git(path, &["init"]);
    configure_git(path);
    fs::write(path.join("c.txt"), "local\n").expect("write");
    git(path, &["add", "c.txt"]);
    git(path, &["commit", "-m", "local"]);
    fs::write(path.join("extra.txt"), "dirty\n").expect("write");
}

fn make_stranded_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let (remote, work_root, codex) = (dir.join("remote.git"), dir.join("repos"), dir.join("codex"));
    for d in [&remote, &work_root, &codex] {
        fs::create_dir_all(d).expect("mkdir");
    }
    let (dirty, unpushed, attended) = seed_remote_clones(&remote, &work_root);
    git(&dirty, &["checkout", "-b", "dirty-no-upstream"]);
    fs::write(dirty.join("dirty.txt"), "uncommitted\n").expect("write");
    let linked = dir.join("linked-beta");
    git(
        &unpushed,
        &[
            "worktree",
            "add",
            "-b",
            "ryan/unpushed",
            linked.to_str().unwrap(),
        ],
    );
    configure_git(&linked);
    fs::write(linked.join("b.txt"), "ahead\n").expect("write");
    git(&linked, &["add", "b.txt"]);
    git(&linked, &["commit", "-m", "local work"]);
    fs::write(attended.join("wip.txt"), "wip\n").expect("write");
    seed_codex(
        &codex,
        "01a10000-9999-7000-8000-000000000001",
        attended.to_str().unwrap(),
        false,
    );
    seed_local_repo(&work_root.join("local-only"));
    (dir, work_root, codex)
}

#[test]
fn stranded_finds_unattended_and_attended_git_worktrees() {
    let (dir, work_root, codex) = make_stranded_fixture("stranded");
    let (wr, cx) = (work_root.to_str().unwrap(), codex.to_str().unwrap());
    let (code, stdout, stderr) = run(&[
        "stranded",
        "--since",
        "2020-01-01",
        "--agent",
        "codex",
        "--codex-root",
        cx,
        "--root",
        wr,
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(!stdout.contains("ryan/unpushed"));
    let parsed: Value = serde_json::from_str(&stdout).expect("json");
    let st = &parsed["detectors"]["stranded"]["summary"];
    assert_eq!(st["unattended_trees"], 3);
    assert_eq!(st["attended_trees"], 1);
    assert_eq!(st["live_sessions"], 1);

    let (code2, stdout2, stderr2) = run(&[
        "stranded",
        "--since",
        "2020-01-01",
        "--agent",
        "codex",
        "--codex-root",
        cx,
        "--root",
        wr,
        "--paths",
        "--by-branch",
        "--fail-on",
        "stranded=0",
        "--json",
    ]);
    assert_eq!(code2, 3, "stderr: {stderr2}");
    assert!(stdout2.contains("ryan/unpushed"));
    assert!(stderr2.contains("stranded has 3 findings, more than 0"));
    assert_eq!(run(&["stranded", "--root", wr, "--sample"]).0, 1);
    assert_eq!(
        run(&["stranded", "--root", dir.join("nope").to_str().unwrap()]).0,
        1
    );
    let _ = fs::remove_dir_all(&dir);
}
