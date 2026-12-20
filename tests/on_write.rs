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

/// A closed output is found only when a report is written: the watch goes on until a
/// write prints the report again, which then ends it with 0.
#[test]
fn a_write_after_the_output_closes_ends_the_watch_with_success() {
    let root = claude_root("closed");
    let (mut child, out) = start(&root);
    drop(out);
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        child.try_wait().expect("child status").is_none(),
        "still watching with no write"
    );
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

/// Whether process `pid` ignores SIGINT, as `ps` reports it; false when `ps` cannot tell.
#[cfg(unix)]
fn ignores_interrupt(pid: &str) -> bool {
    let Ok(out) = Command::new("ps")
        .args(["-o", "sigignore=", "-p", pid])
        .output()
    else {
        return false;
    };
    let mask = String::from_utf8_lossy(&out.stdout);
    let mask = mask.trim().trim_start_matches("0x");
    u64::from_str_radix(mask, 16).is_ok_and(|mask| mask & 2 != 0)
}

/// Ctrl-C ends it as the interrupt signal ends any program: no handler changes the status.
/// A process started with SIGINT ignored, as some CI shells start jobs, keeps it ignored,
/// so there the test cannot send it and is skipped.
#[cfg(unix)]
#[test]
fn an_interrupt_ends_the_watch_by_the_signal() {
    use std::os::unix::process::ExitStatusExt;
    let root = claude_root("interrupt");
    let (mut child, _out) = start(&root);
    let pid = child.id().to_string();
    if ignores_interrupt(&pid) {
        let _ = child.kill();
        eprintln!("skipped: SIGINT was inherited as ignored, so the watch cannot get it");
        return;
    }
    let sent = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill");
    assert!(sent.success(), "signal sent");
    assert_eq!(ended(&mut child).signal(), Some(2), "ended by SIGINT");
    let _ = fs::remove_dir_all(&root);
}

/// Reports written to a file in a watched folder do not start the next report.
#[cfg(unix)]
#[test]
fn its_own_output_in_a_watched_folder_starts_no_report() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("on-write-own-output");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("export folder");
    let report = root.join("watch.json");
    let file = fs::File::create(&report).expect("report file");
    let root_arg = root.to_str().expect("UTF-8 path");
    let mut child = bigsister(&[
        "all",
        "--json",
        "--agent",
        "otlp",
        "--otlp-root",
        root_arg,
        "--since",
        "2020-01-01T00:00:00Z",
        "--on-write",
        "--on-write-interval",
        "1",
    ])
    .stdout(file)
    .stderr(Stdio::null())
    .spawn()
    .expect("start bigsister");
    std::thread::sleep(Duration::from_millis(4500));
    let _ = child.kill();
    let _ = child.wait();
    let text = fs::read_to_string(&report).expect("reports");
    assert_eq!(text.matches("\"tool\": \"bigsister\"").count(), 1, "{text}");
    let _ = fs::remove_dir_all(&root);
}

/// The options it refuses, on either side of the subcommand, end it as a usage error.
#[test]
fn refuses_what_it_cannot_watch() {
    let refused: [&[&str]; 6] = [
        &["--sample"],
        &["--prices-update"],
        &["--csv"],
        &["--html"],
        &["--fail-on", "pipes=0"],
        &["--min-files", "1"],
    ];
    for option in refused {
        let before = [option, &["all", "--on-write"][..]].concat();
        let after = [&["--on-write", "all"][..], option].concat();
        for args in [before, after] {
            let out = bigsister(&args).output().expect("run");
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("--on-write does not go with"), "{err}");
        }
    }
    for args in [
        &["all", "--on-write-interval", "5"][..],
        &["--on-write-interval", "5", "all"],
        &["live", "--on-write"],
        &["--on-write", "stranded", "--root", "x"],
    ] {
        let out = bigsister(args).output().expect("run");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "no report");
    }
    for interval in ["0", "3601", "0.5"] {
        let args = ["all", "--on-write", "--on-write-interval", interval];
        let out = bigsister(&args).output().expect("run");
        assert_eq!(out.status.code(), Some(2), "{interval}");
    }
}

/// A first run that fails ends it as the plain command ends, the interval given on
/// either side of the subcommand.
#[test]
fn a_first_run_that_fails_ends_as_the_plain_command_does() {
    let plain = bigsister(&["all", "--since", "nonsense"])
        .output()
        .expect("run");
    assert_eq!(plain.status.code(), Some(1), "a runtime error");
    for args in [
        &["all", "--since", "nonsense", "--on-write"][..],
        &[
            "--on-write",
            "all",
            "--since",
            "nonsense",
            "--on-write-interval",
            "5",
        ],
        &[
            "--on-write-interval",
            "5",
            "all",
            "--since",
            "nonsense",
            "--on-write",
        ],
    ] {
        let out = bigsister(args).output().expect("run");
        assert_eq!(out.status.code(), plain.status.code(), "{args:?}");
        assert_eq!(out.stderr, plain.stderr, "{args:?}");
        assert!(out.stdout.is_empty(), "no report");
    }
}
