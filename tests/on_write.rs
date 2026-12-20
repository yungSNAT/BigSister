//! End-to-end tests for `--on-write`, which runs until its output closes or it is stopped.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/claude/proj-a/s-main.jsonl"
);

/// The binary with an empty home folder, so no default folder of the machine is read.
fn bigsister(args: &[&str]) -> Command {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("on-write-home");
    fs::create_dir_all(&home).expect("home folder");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigsister"));
    cmd.args(args)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", &home)
        .env_remove("APPDATA")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME");
    cmd
}

/// A Claude transcript folder for test `tag` holding one copy of a fixture transcript.
fn claude_root(tag: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("on-write-{tag}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("transcript folder");
    fs::copy(FIXTURE, root.join("s.jsonl")).expect("fixture copy");
    root
}

/// Starts `polls --json --on-write` over `root`, checking every second, and returns it
/// once it has printed its first report, with standard output still open.
fn start(root: &Path) -> (Child, BufReader<std::process::ChildStdout>) {
    let root = root.to_str().expect("UTF-8 path");
    let mut child = bigsister(&[
        "polls",
        "--json",
        "--since",
        "2026-11-01T00:00:00Z",
        "--agent",
        "claude",
        "--claude-root",
        root,
        "--on-write",
        "--on-write-interval",
        "1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("start bigsister");
    let mut out = BufReader::new(child.stdout.take().expect("standard output"));
    let mut line = String::new();
    while line != "}\n" {
        line.clear();
        assert_ne!(
            out.read_line(&mut line).expect("report line"),
            0,
            "report ends"
        );
    }
    (child, out)
}

/// How `child` ended, killing it if it is still running after a minute.
fn ended(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("child status") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("--on-write did not stop");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// After a write, it prints the report again; with its output closed, that ends it with 0.
#[test]
fn a_write_after_the_output_closes_ends_the_watch_with_success() {
    let root = claude_root("closed");
    let (mut child, out) = start(&root);
    drop(out);
    let mut text = fs::read(FIXTURE).expect("fixture");
    text.extend_from_slice(&fs::read(FIXTURE).expect("fixture"));
    fs::write(root.join("s.jsonl"), text).expect("transcript written");
    assert!(
        ended(&mut child).success(),
        "a closed output is a normal end"
    );
    let mut err = String::new();
    child
        .stderr
        .take()
        .expect("standard error")
        .read_to_string(&mut err)
        .expect("messages");
    assert!(
        err.starts_with("bigsister: watching for writes every 1 s; Ctrl-C stops\n"),
        "{err}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// Ctrl-C ends it as the interrupt signal ends any program: no handler changes the status.
#[cfg(unix)]
#[test]
fn an_interrupt_ends_the_watch_by_the_signal() {
    use std::os::unix::process::ExitStatusExt;
    let root = claude_root("interrupt");
    let (mut child, _out) = start(&root);
    let pid = child.id().to_string();
    let sent = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill");
    assert!(sent.success(), "signal sent");
    assert_eq!(ended(&mut child).signal(), Some(2), "ended by SIGINT");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn refuses_what_it_cannot_watch() {
    let usage: [&[&str]; 7] = [
        &["all", "--on-write", "--sample"],
        &["all", "--on-write", "--prices-update"],
        &["all", "--on-write", "--csv"],
        &["all", "--on-write", "--html"],
        &["all", "--on-write", "--fail-on", "pipes=0"],
        &["all", "--on-write", "--min-files", "1"],
        &["all", "--on-write-interval", "5"],
    ];
    for args in usage {
        let out = bigsister(args).output().expect("run");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    for interval in ["0", "3601", "0.5"] {
        let out = bigsister(&["all", "--on-write", "--on-write-interval", interval]);
        assert_eq!(
            out.output().expect("run").status.code(),
            Some(2),
            "{interval}"
        );
    }
    let out = bigsister(&["live", "--on-write"]).output().expect("run");
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.starts_with("bigsister: --on-write applies to the report commands"),
        "{err}"
    );
    assert!(out.stdout.is_empty(), "no report");
}
