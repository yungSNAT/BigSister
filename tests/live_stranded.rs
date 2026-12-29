//! End-to-end tests for `bigsister stranded`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

fn run(args: &[&str]) -> (i32, String, String) {
    run_with_env(args, &[])
}

fn run_with_env(args: &[&str], env: &[(&str, PathBuf)]) -> (i32, String, String) {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stranded-home-empty");
    fs::create_dir_all(&home).expect("home folder");
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .envs(env.iter().map(|(name, value)| (name, value)))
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
    let dir = std::env::temp_dir().join(format!("bigsister-str-it-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn seed_live_codex(codex: &Path, id: &str, cwd: &str) {
    let path = codex.join(format!("2026/11/03/rollout-2026-11-03T07-00-00-{id}.jsonl"));
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let lines = [
        json!({"timestamp": "2026-11-03T07:00:00Z", "type": "session_meta",
               "payload": {"id": id, "cwd": cwd}}),
        json!({"timestamp": "2026-11-03T07:01:00Z", "type": "event_msg",
               "payload": {"type": "task_started"}}),
    ];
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
    let linked = work_root.join("linked-beta");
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
    seed_live_codex(
        &codex,
        "01a10000-9999-7000-8000-000000000001",
        attended.to_str().unwrap(),
    );
    seed_local_repo(&work_root.join("local-only"));
    (dir, work_root, codex)
}

fn run_stranded(root: &str, cx: &str, extra: &[&str]) -> (i32, String, String) {
    let mut args = vec![
        "stranded",
        "--since",
        "2020-01-01",
        "--agent",
        "codex",
        "--codex-root",
        cx,
        "--root",
        root,
    ];
    args.extend_from_slice(extra);
    run(&args)
}

#[test]
fn stranded_finds_unattended_and_attended_git_worktrees() {
    let (dir, work_root, codex) = make_stranded_fixture("stranded");
    let (wr, cx) = (work_root.to_str().unwrap(), codex.to_str().unwrap());
    let (code, stdout, stderr) = run_stranded(wr, cx, &["--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(!stdout.contains("ryan/unpushed"));
    let parsed: Value = serde_json::from_str(&stdout).expect("json");
    let st = &parsed["detectors"]["stranded"]["summary"];
    assert_eq!(st["unattended_trees"], 3);
    assert_eq!(st["attended_trees"], 1);
    assert_eq!(st["unpushed_trees"], 1);
    assert_eq!(st["push_status_unknown_trees"], 1);
    assert_eq!(st["live_sessions"], 1);

    let (code2, stdout2, stderr2) = run_stranded(
        wr,
        cx,
        &[
            "--paths",
            "--by-branch",
            "--fail-on",
            "stranded=0",
            "--json",
        ],
    );
    assert_eq!(code2, 3, "stderr: {stderr2}");
    assert!(stdout2.contains("ryan/unpushed"));
    assert!(stderr2.contains("stranded has 3 findings, more than 0"));
    assert_fixture_stranded_rows(&stdout2);
    assert_eq!(run(&["stranded", "--root", wr, "--sample"]).0, 1);
    assert_eq!(
        run(&["stranded", "--root", dir.join("nope").to_str().unwrap()]).0,
        1
    );
    let _ = fs::remove_dir_all(&dir);
}

fn assert_fixture_stranded_rows(stdout: &str) {
    let parsed: Value = serde_json::from_str(stdout).expect("json2");
    let rows = parsed["detectors"]["stranded"]["tables"][1]["rows"]
        .as_array()
        .expect("rows");
    let local_row = rows
        .iter()
        .find(|r| {
            r["path"]
                .as_str()
                .is_some_and(|p| p.ends_with("local-only"))
        })
        .expect("local-only row");
    assert_eq!(
        (
            &local_row["unpushed"],
            &local_row["push_status"],
            &local_row["no_remote"]
        ),
        (&Value::Null, &json!("unknown"), &json!(true))
    );
    let unpushed_row = rows
        .iter()
        .find(|r| r["branch"] == "ryan/unpushed")
        .expect("unpushed row");
    assert_eq!(
        (
            &unpushed_row["unpushed"],
            &unpushed_row["push_status"],
            &unpushed_row["no_remote"]
        ),
        (&json!(1), &json!("known"), &json!(false))
    );
}

fn seed_clean_local_repo(path: &Path, branch: &str, commit_date: Option<&str>) {
    fs::create_dir_all(path).expect("local");
    git(path, &["init", "-b", branch]);
    configure_git(path);
    fs::write(path.join("init.txt"), "hello\n").expect("write");
    git(path, &["add", "init.txt"]);
    let mut cmd = Command::new("git");
    cmd.current_dir(path).args(["commit", "-m", "initial"]);
    if let Some(date) = commit_date {
        cmd.env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date);
    }
    let out = cmd.output().expect("git commit");
    assert!(
        out.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn stranded_surfaces_clean_local_repos_with_privacy_across_formats() {
    let dir = temp_dir("stranded-clean-local");
    let (work_root, codex) = (dir.join("repos"), dir.join("codex"));
    fs::create_dir_all(&codex).expect("codex");
    seed_clean_local_repo(
        &work_root.join("SENTINELDIRALPHA"),
        "feat/SENTINELBRSAFE",
        None,
    );
    seed_clean_local_repo(
        &work_root.join("SENTINELDIRBETA"),
        "feat/SENTINELBRUNSAFE+x",
        None,
    );
    let (wr, cx) = (work_root.to_str().unwrap(), codex.to_str().unwrap());

    for fmt in [
        &[][..],
        &["--json"][..],
        &["--csv"][..],
        &["--markdown"][..],
        &["--html"][..],
    ] {
        let (code, out, err) = run_stranded(wr, cx, fmt);
        assert_eq!(code, 0, "stderr: {err}");
        for marker in [
            "SENTINELDIRALPHA",
            "SENTINELDIRBETA",
            "SENTINELBRSAFE",
            "SENTINELBRUNSAFE",
        ] {
            assert!(!out.contains(marker), "leaked {marker} in {fmt:?}:\n{out}");
        }
        assert!(
            out.contains("push status unknown") || out.contains("push_status_unknown"),
            "missing unknown push status in {fmt:?}:\n{out}"
        );
    }
    assert_clean_local_paths_and_formats(wr, cx);
    let _ = fs::remove_dir_all(&dir);
}

fn assert_clean_local_paths_and_formats(wr: &str, cx: &str) {
    let (c_no_br, out_no_br, err) =
        run_stranded(wr, cx, &["--paths", "--fail-on", "stranded=0", "--json"]);
    assert_eq!(c_no_br, 3, "stderr: {err}");
    assert!(!out_no_br.contains("SENTINELBRSAFE"));
    assert!(!out_no_br.contains("SENTINELBRUNSAFE"));
    let parsed: Value = serde_json::from_str(&out_no_br).expect("json");
    let st = &parsed["detectors"]["stranded"]["summary"];
    assert_eq!(
        (
            &st["unattended_trees"],
            &st["dirty_trees"],
            &st["unpushed_trees"],
            &st["push_status_unknown_trees"]
        ),
        (&json!(2), &json!(0), &json!(0), &json!(2))
    );
    let rows = parsed["detectors"]["stranded"]["tables"][1]["rows"]
        .as_array()
        .expect("rows");
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(
            (
                &row["dirty"],
                &row["unpushed"],
                &row["push_status"],
                &row["no_remote"]
            ),
            (&json!(0), &Value::Null, &json!("unknown"), &json!(true))
        );
        assert!(!row["newest_change"].is_null());
    }
    assert_clean_local_by_branch_formats(wr, cx);
}

fn assert_clean_local_by_branch_formats(wr: &str, cx: &str) {
    for (fmt, marker, other) in [
        (&[][..], "unknown", "(other)"),
        (&["--json"][..], "\"unpushed\": null", "\"(other)\""),
        (&["--csv"][..], ",unpushed,null", "\"\"\"(other)\"\"\""),
        (
            &["--markdown"][..],
            "| \\- | unknown | true |",
            "\\(other\\)",
        ),
        (
            &["--html"][..],
            "<td>-</td><td>unknown</td><td>true</td>",
            "<td>(other)</td>",
        ),
    ] {
        let mut extra = vec!["--paths", "--by-branch"];
        extra.extend_from_slice(fmt);
        let (code, out, err) = run_stranded(wr, cx, &extra);
        assert_eq!(code, 0, "stderr: {err}");
        assert!(out.contains(marker), "missing {marker} in {fmt:?}:\n{out}");
        assert!(
            out.contains("SENTINELBRSAFE"),
            "missing safe branch in {fmt:?}:\n{out}"
        );
        assert!(
            !out.contains("SENTINELBRUNSAFE"),
            "leaked unsafe branch in {fmt:?}:\n{out}"
        );
        assert!(
            out.contains(other),
            "missing {other} collapse in {fmt:?}:\n{out}"
        );
    }
}

#[test]
fn stranded_distinguishes_synced_upstream_unpushed_and_broken_ref() {
    let dir = temp_dir("stranded-push-cases");
    let (remote, synced_root, cases_root, codex) = (
        dir.join("remote.git"),
        dir.join("synced"),
        dir.join("cases"),
        dir.join("codex"),
    );
    for d in [&remote, &synced_root, &cases_root, &codex] {
        fs::create_dir_all(d).expect("mkdir");
    }
    let (_clean_clone, ahead_clone, broken_clone) = seed_remote_clones(&remote, &cases_root);
    let synced_repo = synced_root.join("clean-synced");
    git(
        &synced_root,
        &[
            "clone",
            remote.to_str().unwrap(),
            synced_repo.to_str().unwrap(),
        ],
    );
    let unborn = synced_root.join("empty-unborn");
    fs::create_dir_all(&unborn).expect("unborn");
    git(&unborn, &["init"]);

    let cx = codex.to_str().unwrap();
    let (c_clean, out_clean, err_clean) = run_stranded(
        synced_root.to_str().unwrap(),
        cx,
        &["--fail-on", "stranded=0", "--json"],
    );
    assert_eq!(c_clean, 0, "stderr: {err_clean}");
    let p_clean: Value = serde_json::from_str(&out_clean).expect("json");
    let clean_sum = &p_clean["detectors"]["stranded"]["summary"];
    assert_eq!(
        (
            &clean_sum["unattended_trees"],
            &clean_sum["push_status_unknown_trees"]
        ),
        (&json!(0), &json!(0))
    );

    seed_ahead_broken_and_screened(&ahead_clone, &broken_clone, &cases_root);
    assert_ahead_broken_and_screened(&cases_root, cx);
    let _ = fs::remove_dir_all(&dir);
}

/// Git sets these in a hook, where they name the hook's own repository.
#[test]
fn stranded_reads_each_tree_s_own_repository_whatever_git_dir_says() {
    let dir = temp_dir("stranded-git-dir");
    let (root, other) = (dir.join("root"), dir.join("other"));
    seed_clean_local_repo(&root.join("clean"), "main", None);
    seed_local_repo(&other);
    let git_dir = other.join(".git");
    let (code, out, err) = run_with_env(
        &["stranded", "--root", root.to_str().unwrap(), "--json"],
        &[
            ("GIT_INDEX_FILE", git_dir.join("index")),
            ("GIT_WORK_TREE", other),
            ("GIT_DIR", git_dir),
        ],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).expect("json");
    let summary = &parsed["detectors"]["stranded"]["summary"];
    assert_eq!(
        (&summary["unattended_trees"], &summary["dirty_trees"]),
        (&json!(1), &json!(0))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stranded_says_how_many_trees_git_could_not_read() {
    let dir = temp_dir("stranded-unread");
    // Git would read this one for a broken tree inside it.
    git(&dir, &["init"]);
    let root = dir.join("root");
    seed_clean_local_repo(&root.join("whole"), "main", None);
    let notes = || {
        let (code, out, err) = run(&["stranded", "--root", root.to_str().unwrap(), "--json"]);
        assert_eq!(code, 0, "stderr: {err}");
        let parsed: Value = serde_json::from_str(&out).expect("json");
        parsed["detectors"]["stranded"]["notes"].to_string()
    };
    assert!(!notes().contains("could not read"));
    fs::create_dir_all(root.join("broken/.git")).expect("broken");
    let notes = notes();
    assert!(notes.contains("no count includes: 1."), "{notes}");
    let _ = fs::remove_dir_all(&dir);
}

fn seed_ahead_broken_and_screened(ahead_clone: &Path, broken_clone: &Path, cases_root: &Path) {
    for i in 1..=2 {
        fs::write(ahead_clone.join(format!("u{i}.txt")), format!("{i}\n")).expect("write");
        git(ahead_clone, &["add", "."]);
        git(ahead_clone, &["commit", "-m", &format!("unpushed {i}")]);
    }
    git(broken_clone, &["checkout", "-b", "detached-check"]);
    fs::write(
        broken_clone.join(".git/refs/remotes/origin/zzz-broken"),
        "0000000000000000000000000000000000000001\n",
    )
    .expect("broken ref");
    seed_clean_local_repo(
        &cases_root.join("old-local"),
        "main",
        Some("2020-01-01T00:00:00Z"),
    );
}

fn assert_ahead_broken_and_screened(cases_root: &Path, cx: &str) {
    let (code, out, err) = run_stranded(
        cases_root.to_str().unwrap(),
        cx,
        &["--paths", "--fail-on", "stranded=0", "--json"],
    );
    assert_eq!(code, 3, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).expect("json");
    let st = &parsed["detectors"]["stranded"]["summary"];
    assert_eq!(
        (
            &st["unattended_trees"],
            &st["unpushed_trees"],
            &st["push_status_unknown_trees"],
            &st["screened_trees"]
        ),
        (&json!(2), &json!(1), &json!(1), &json!(1))
    );
    let rows = parsed["detectors"]["stranded"]["tables"][1]["rows"]
        .as_array()
        .expect("rows");
    let find_row = |suffix: &str| {
        rows.iter()
            .find(|r| r["path"].as_str().is_some_and(|p| p.ends_with(suffix)))
            .expect(suffix)
    };
    let ahead_row = find_row("beta");
    assert_eq!(
        (
            &ahead_row["unpushed"],
            &ahead_row["push_status"],
            &ahead_row["no_remote"]
        ),
        (&json!(2), &json!("known"), &json!(false))
    );
    let broken_row = find_row("gamma");
    assert_eq!(
        (
            &broken_row["unpushed"],
            &broken_row["push_status"],
            &broken_row["no_remote"]
        ),
        (&Value::Null, &json!("unknown"), &json!(false))
    );
}
