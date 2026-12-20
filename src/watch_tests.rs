use std::cell::Cell;
use std::fs;
use std::io;

use clap::Parser;

use super::*;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/claude/proj-a/s-main.jsonl"
);

/// A fresh, empty temporary folder for test `tag`.
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-watch-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temporary folder");
    dir
}

/// A Claude transcript folder holding one copy of a fixture transcript.
fn claude_root(tag: &str) -> PathBuf {
    let root = temp_dir(tag);
    fs::create_dir_all(root.join("proj")).expect("project folder");
    fs::copy(FIXTURE, root.join("proj/s.jsonl")).expect("fixture copy");
    root
}

fn cli(args: &[&str]) -> Cli {
    let mut all = vec!["bigsister"];
    all.extend_from_slice(args);
    Cli::try_parse_from(all).expect("arguments parse")
}

/// `polls --json --on-write` over Claude transcripts in `root`.
fn watching(root: &Path) -> Cli {
    let root = root.to_str().expect("UTF-8 path");
    cli(&[
        "polls",
        "--json",
        "--since",
        "2026-11-01T00:00:00Z",
        "--agent",
        "claude",
        "--claude-root",
        root,
        "--on-write",
    ])
}

/// The polls at which [`poll`] reports when the digests are `digests`, after a report
/// taken at digest 0.
fn reported_at(digests: &[u64]) -> Vec<u64> {
    let polled = Cell::new(0);
    let mut at = Vec::new();
    let mut next = digests.iter().copied();
    let report = || {
        at.push(polled.get());
        Ok(())
    };
    let wait = || polled.set(polled.get() + 1);
    let digest = || next.next().expect("a digest for each poll");
    poll(0, digest, report, wait, digests.len() as u64).expect("reports written");
    at
}

#[test]
fn an_unchanged_poll_does_nothing() {
    assert!(reported_at(&[0, 0, 0]).is_empty(), "no change, no report");
}

#[test]
fn a_burst_of_writes_runs_the_report_once_when_it_stops() {
    assert_eq!(
        reported_at(&[1, 2, 3, 3, 3]),
        [4],
        "one report, after the quiet poll"
    );
}

#[test]
fn a_change_undone_before_the_quiet_poll_needs_no_report() {
    assert!(reported_at(&[1, 0, 0]).is_empty(), "back as last reported");
}

#[test]
fn writes_at_every_poll_still_run_the_report_every_fifth_poll() {
    let digests: Vec<u64> = (1..=11).collect();
    assert_eq!(
        reported_at(&digests),
        [5, 10],
        "forced at each fifth changed poll"
    );
}

#[test]
fn a_failed_write_ends_the_polling() {
    let polled = Cell::new(0);
    let mut next = [1, 1, 2, 2].into_iter();
    let report = || Err(io::Error::from(ErrorKind::BrokenPipe));
    let wait = || polled.set(polled.get() + 1);
    let digest = || next.next().expect("a digest for each poll");
    let done = poll(0, digest, report, wait, 4);
    assert_eq!(done.expect_err("write fails").kind(), ErrorKind::BrokenPipe);
    assert_eq!(polled.get(), 2, "no poll after the failed write");
}

/// Writes, truncation, removal and a new file each run the report again, once.
#[test]
fn each_change_to_a_transcript_runs_the_report_again() {
    let root = claude_root("changes");
    let file = root.join("proj/s.jsonl");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let polled = Cell::new(0);
    let wait = |interval: Duration| {
        assert_eq!(interval, Duration::from_secs(2), "the default interval");
        polled.set(polled.get() + 1);
        match polled.get() {
            1 => fs::write(&file, fs::read(FIXTURE).expect("fixture").repeat(2)).expect("write"),
            3 => fs::write(&file, "").expect("truncate"),
            5 => fs::remove_file(&file).expect("remove"),
            7 => fs::copy(FIXTURE, root.join("new.jsonl"))
                .map(drop)
                .expect("add"),
            _ => {}
        }
    };
    watch(&watching(&root), &mut out, &mut err, wait, 9).expect("watch ends");
    let out = String::from_utf8(out).expect("UTF-8 report");
    assert_eq!(out.matches("\"tool\": \"bigsister\"").count(), 5, "{out}");
    let err = String::from_utf8(err).expect("UTF-8 messages");
    assert_eq!(
        err,
        "bigsister: watching for writes every 2 s; Ctrl-C stops\n"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_run_that_fails_is_reported_and_the_watch_goes_on() {
    let root = claude_root("fails");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let polled = Cell::new(0);
    let wait = |_: Duration| {
        polled.set(polled.get() + 1);
        match polled.get() {
            1 => fs::remove_dir_all(&root).expect("remove folder"),
            3 => drop(claude_root("fails")),
            _ => {}
        }
    };
    watch(&watching(&root), &mut out, &mut err, wait, 4).expect("watch ends");
    let out = String::from_utf8(out).expect("UTF-8 report");
    assert_eq!(out.matches("\"tool\": \"bigsister\"").count(), 2, "{out}");
    let err = String::from_utf8(err).expect("UTF-8 messages");
    assert!(err.contains("bigsister: claude transcript folder"), "{err}");
    let _ = fs::remove_dir_all(&root);
}

/// `args` with `--on-write` on the other side of the subcommand `command` from `option`,
/// each way round.
fn both_sides(option: &[&str], command: &[&str]) -> [Vec<String>; 2] {
    let watch: &[&str] = &["--on-write"];
    let before = [option, command, watch].concat();
    let after = [watch, command, option].concat();
    [before, after].map(|args| args.into_iter().map(str::to_owned).collect())
}

fn refusal_of(args: &[String]) -> Option<String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    refusal(&cli(&args))
}

#[test]
fn refuses_options_it_cannot_watch_on_either_side_of_the_subcommand() {
    let options: [&[&str]; 6] = [
        &["--sample"],
        &["--prices-update"],
        &["--csv"],
        &["--html"],
        &["--fail-on", "pipes=0"],
        &["--min-files", "1"],
    ];
    for option in options {
        for args in both_sides(option, &["all"]) {
            let want = format!("--on-write does not go with {}", option[0]);
            assert_eq!(refusal_of(&args), Some(want), "{args:?}");
        }
    }
}

#[test]
fn refuses_commands_it_cannot_watch() {
    let commands: [&[&str]; 5] = [
        &["live"],
        &["stranded", "--root", "x"],
        &["diff", "1d..now", "2d..1d"],
        &["baseline", "save", "b.json"],
        &["completions", "bash"],
    ];
    for command in commands {
        for args in both_sides(&[], command) {
            let refused = refusal_of(&args).expect("refused");
            assert!(refused.starts_with("--on-write applies"), "{args:?}");
        }
    }
}

#[test]
fn takes_the_interval_from_either_side_only_with_on_write() {
    for args in both_sides(&["--on-write-interval", "5"], &["all"]) {
        assert_eq!(refusal_of(&args), None, "{args:?}");
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!(cli(&args).on_write_interval, Some(5), "{args:?}");
    }
    for args in [
        ["all", "--on-write-interval", "5"],
        ["--on-write-interval", "5", "all"],
    ] {
        let refused = refusal(&cli(&args));
        let want = "--on-write-interval needs --on-write";
        assert_eq!(refused.as_deref(), Some(want), "{args:?}");
    }
    assert_eq!(refusal(&cli(&["all"])), None, "no watch, nothing to refuse");
}

#[test]
fn a_first_run_that_fails_ends_the_watch_with_its_error() {
    let root = claude_root("first-fails");
    let root_arg = root.to_str().expect("UTF-8 path");
    let plain = ["polls", "--agent", "claude", "--claude-root", root_arg];
    let args = [&plain[..], &["--since", "nonsense"][..]].concat();
    let mut out = Vec::new();
    let watched = [&args[..], &["--on-write"][..]].concat();
    let failed = watch(&cli(&watched), &mut out, &mut io::sink(), |_| {}, 1);
    let plain_error = crate::run(&cli(&args)).expect_err("the plain run fails");
    assert_eq!(failed, Err(plain_error), "the plain command's error");
    assert!(out.is_empty(), "no report");
    let _ = fs::remove_dir_all(&root);
}

/// Output that fails every write with the kind it holds.
struct Failing(ErrorKind);

impl Write for Failing {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(self.0))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_closed_output_ends_the_watch_and_another_failure_is_an_error() {
    let root = claude_root("closed");
    let cli = watching(&root);
    let closed = watch(
        &cli,
        &mut Failing(ErrorKind::BrokenPipe),
        &mut io::sink(),
        |_| {},
        1,
    );
    assert_eq!(closed, Ok(()));
    let failed = watch(
        &cli,
        &mut Failing(ErrorKind::Other),
        &mut io::sink(),
        |_| {},
        1,
    );
    assert!(
        failed
            .expect_err("fails")
            .starts_with("cannot write output: ")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn store_files_finds_databases_logs_and_json_down_to_the_depth_limit() {
    let root = temp_dir("stores");
    let deep = root.join("p/q/r/s");
    fs::create_dir_all(deep.join("t")).expect("folders");
    for name in [
        "STATE.DB",
        "state.db-wal",
        "notes.txt",
        "p/a.json",
        "p/q/b.jsonl",
    ] {
        fs::write(root.join(name), "").expect("file");
    }
    fs::write(deep.join("c.sqlite"), "").expect("deepest file");
    fs::write(deep.join("t/too-deep.db"), "").expect("file below the limit");
    let mut found = watched_files(Agent::Hermes, &root);
    found.sort();
    let names: Vec<_> = found
        .iter()
        .map(|p| p.strip_prefix(&root).expect("under root"))
        .collect();
    let want = [
        "STATE.DB",
        "p/a.json",
        "p/q/b.jsonl",
        "p/q/r/s/c.sqlite",
        "state.db-wal",
    ];
    assert_eq!(names, want.map(Path::new), "{found:?}");
    let _ = fs::remove_dir_all(&root);
    let gone = watched_files(Agent::OpenClaw, &root);
    assert!(
        gone.is_empty(),
        "a removed store folder holds nothing to watch"
    );
}

#[test]
fn the_digest_follows_transcripts_and_the_price_file() {
    let root = claude_root("digest");
    let prices = root.join("prices.json");
    fs::write(&prices, "{}").expect("price file");
    let path = |p: &Path| p.to_str().expect("UTF-8 path").to_owned();
    let (root_arg, prices_arg) = (path(&root), path(&prices));
    let cli = cli(&["polls", "--claude-root", &root_arg, "--prices", &prices_arg]);
    let first = digest(&cli, &[Agent::Claude], None);
    assert_eq!(
        digest(&cli, &[Agent::Claude], None),
        first,
        "no change, same digest"
    );
    fs::write(&prices, "{} ").expect("price file written");
    let second = digest(&cli, &[Agent::Claude], None);
    assert_ne!(second, first, "the price file");
    fs::write(root.join("proj/s.jsonl"), "").expect("transcript truncated");
    assert_ne!(
        digest(&cli, &[Agent::Claude], None),
        second,
        "the transcript"
    );
    let _ = fs::remove_dir_all(&root);
}

/// `polls` over the Claude transcripts in `root`.
fn polls_over(root: &Path) -> Cli {
    cli(&["polls", "--claude-root", root.to_str().expect("UTF-8 path")])
}

#[test]
fn the_digest_follows_a_new_modified_time_at_the_same_length() {
    let root = claude_root("modified");
    let file = root.join("proj/s.jsonl");
    let cli = polls_over(&root);
    let first = digest(&cli, &[Agent::Claude], None);
    let transcript = fs::File::options()
        .write(true)
        .open(&file)
        .expect("transcript");
    let modified = transcript
        .metadata()
        .and_then(|m| m.modified())
        .expect("modified time");
    transcript
        .set_modified(modified - Duration::from_secs(3600))
        .expect("modified time set");
    assert_ne!(digest(&cli, &[Agent::Claude], None), first, "the new time");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn the_digest_leaves_out_the_file_it_writes_to() {
    let root = claude_root("own-output");
    let file = root.join("proj/s.jsonl");
    let cli = polls_over(&root);
    let other = root.join("proj/t.jsonl");
    fs::copy(FIXTURE, &other).expect("second transcript");
    let own = file_id(&fs::metadata(&file).expect("metadata"));
    let first = digest(&cli, &[Agent::Claude], own);
    fs::write(&file, "").expect("transcript truncated");
    let second = digest(&cli, &[Agent::Claude], own);
    assert_eq!(second, first, "its own output");
    fs::write(&other, "").expect("other transcript truncated");
    assert_ne!(digest(&cli, &[Agent::Claude], own), second, "another file");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn antigravity_metadata_files_are_watched_with_its_transcripts() {
    let base = temp_dir("antigravity");
    let brain = base.join("brain");
    let generated = brain.join("abc").join(".system_generated");
    let conversations = base.join("conversations");
    let mut want = vec![
        generated.join("logs").join("transcript.jsonl"),
        generated.join("subagents").join("child.json"),
        conversations.join("abc.db"),
        conversations.join("abc.db-wal"),
    ];
    for file in &want {
        fs::create_dir_all(file.parent().expect("folder")).expect("folders");
        fs::write(file, "").expect("file");
    }
    let mut found = watched_files(Agent::Antigravity, &brain);
    found.sort();
    want.sort();
    assert_eq!(found, want);
    let _ = fs::remove_dir_all(&base);
}
