//! `--on-write`: the report again each time a source it reads is written, until stopped.

use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use crate::cli::{Cli, Command};
use crate::scan::{Agent, RootStats};

/// Polls in a row that may find a change before the report runs anyway, so a session that
/// writes at every poll still gets a report every this many polls.
const MAX_DEFERRED: u32 = 5;

/// The deepest folder level below a session-store root that is searched, as deep as the
/// Copilot VS Code reader looks.
const STORE_DEPTH: usize = 4;

/// Seconds between checks when `--on-write-interval` is not given.
const DEFAULT_INTERVAL: u64 = 2;

/// Why `cli` cannot run as parsed, when `--on-write` or `--on-write-interval` goes with
/// something it does not apply to. Options reach `cli` from either side of the
/// subcommand, so this checks what was parsed rather than declared conflicts.
#[must_use]
pub fn refusal(cli: &Cli) -> Option<String> {
    if !cli.on_write {
        return cli
            .on_write_interval
            .map(|_| "--on-write-interval needs --on-write".to_owned());
    }
    let refused = [
        (cli.sample, "--sample"),
        (cli.prices_update, "--prices-update"),
        (cli.csv, "--csv"),
        (cli.html, "--html"),
        (!cli.fail_on.is_empty(), "--fail-on"),
        (cli.min_files.is_some(), "--min-files"),
    ];
    if let Some((_, option)) = refused.iter().find(|(given, _)| *given) {
        return Some(format!("--on-write does not go with {option}"));
    }
    matches!(
        cli.command,
        Command::Live { .. }
            | Command::Stranded { .. }
            | Command::Diff { .. }
            | Command::Baseline { .. }
            | Command::Completions { .. }
    )
    .then(|| {
        "--on-write applies to the report commands, not to live, stranded, diff, baseline \
         or completions"
            .to_owned()
    })
}

/// Prints the report `cli` asks for to `out`, then checks the files it read every
/// `--on-write-interval` seconds and prints it again once they have changed and a check
/// finds no further change. A later run that fails is reported on `err` and the watch
/// goes on. It returns at the first report written after `out` closes; Ctrl-C ends the
/// process. `cli` must have passed [`refusal`].
///
/// # Errors
/// Returns why the first run failed, or a message when `out` cannot be written for a
/// reason other than being closed.
pub fn run(cli: &Cli, out: &mut impl Write, err: &mut impl Write) -> Result<(), String> {
    watch(cli, out, err, std::thread::sleep, u64::MAX)
}

/// As [`run`], waiting with `wait` and stopping after `polls` polls.
fn watch(
    cli: &Cli,
    out: &mut impl Write,
    err: &mut impl Write,
    mut wait: impl FnMut(Duration),
    polls: u64,
) -> Result<(), String> {
    let read = agents_read(&cli.command);
    let every = cli.on_write_interval.unwrap_or(DEFAULT_INTERVAL);
    let skip = stdout_file();
    let ran = digest(cli, &read, skip);
    let (text, _, _) = crate::run(cli)?;
    let done = write_report(out, &text).and_then(|()| {
        let _ = writeln!(
            err,
            "bigsister: watching for writes every {every} s; Ctrl-C stops"
        );
        let report = || print_report(cli, out, err);
        let interval = Duration::from_secs(every);
        poll(
            ran,
            || digest(cli, &read, skip),
            report,
            || wait(interval),
            polls,
        )
    });
    match done {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(format!("cannot write output: {e}")),
        _ => Ok(()),
    }
}

/// Waits, then reads `digest`, `polls` times, and calls `report` when the digest differs
/// from `ran`, the one taken before the last report, and has not changed since the poll
/// before, or has changed at each of [`MAX_DEFERRED`] polls in a row.
fn poll(
    mut ran: u64,
    mut digest: impl FnMut() -> u64,
    mut report: impl FnMut() -> io::Result<()>,
    mut wait: impl FnMut(),
    polls: u64,
) -> io::Result<()> {
    let mut seen = ran;
    let mut deferred: u32 = 0;
    for _ in 0..polls {
        wait();
        let now = digest();
        deferred = if now == seen { 0 } else { deferred + 1 };
        seen = now;
        if now == ran || (deferred > 0 && deferred < MAX_DEFERRED) {
            continue;
        }
        report()?;
        ran = now;
        deferred = 0;
    }
    Ok(())
}

/// Runs the report once and writes it to `out`, or writes why it failed to `err`.
fn print_report(cli: &Cli, out: &mut impl Write, err: &mut impl Write) -> io::Result<()> {
    match crate::run(cli) {
        Ok((text, _, _)) => write_report(out, &text),
        Err(e) => {
            let _ = writeln!(err, "bigsister: {e}");
            Ok(())
        }
    }
}

fn write_report(out: &mut impl Write, text: &str) -> io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()
}

/// The agents whose transcripts `command`'s detectors read.
fn agents_read(command: &Command) -> Vec<Agent> {
    let prices = Rc::new(crate::prices::Prices::bundled());
    let programs = Rc::new(crate::programs::Programs::from_env());
    let detectors = crate::detectors::build(command.clone(), &programs, &prices);
    detectors.iter().flat_map(|d| d.agents()).copied().collect()
}

/// A hash of the folders a run of `cli` reads, or of why they cannot be read, and of the
/// path, length and modified time of each file there it reads and of the `--prices` file,
/// so that it changes when one is written, truncated, added or removed. The file `skip`
/// identifies, standard output's, adds its path alone.
fn digest(cli: &Cli, read: &[Agent], skip: Option<FileId>) -> u64 {
    let home =
        std::env::home_dir().map(|h| crate::report::display_path(&h.display().to_string(), None));
    let mut sum = cli.prices.as_deref().map_or(0, |p| file_hash(p, skip));
    match crate::resolve_roots(cli, read, home.as_deref()) {
        Ok((roots, _)) => {
            for (agent, root) in &roots {
                sum = sum.wrapping_add(hash(&(agent.name(), root)));
                for file in watched_files(*agent, root) {
                    sum = sum.wrapping_add(file_hash(&file, skip));
                }
            }
        }
        Err(e) => sum = sum.wrapping_add(hash(&e)),
    }
    sum
}

/// The files under `root` that a run reads for `agent`: the transcripts it lists, whatever
/// their age, with Antigravity's metadata files, or for a session store, the files
/// [`store_files`] finds.
fn watched_files(agent: Agent, root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    match agent {
        Agent::OpenCode
        | Agent::CopilotVscode
        | Agent::CopilotApp
        | Agent::Hermes
        | Agent::OpenClaw => store_files(root, 0, &mut files),
        _ => {
            let mut stats = RootStats::new(agent, root.to_path_buf());
            files = crate::scan::root_files(agent, root, SystemTime::UNIX_EPOCH, &mut stats);
            if agent.is_antigravity() {
                antigravity_metadata(root, &mut files);
            }
        }
    }
    files
}

/// Adds to `out` the metadata a run reads beside the Antigravity transcripts in `root`:
/// the databases and write-ahead logs in the `conversations` folder beside `root`, and
/// the subagent JSON files in each conversation folder's `.system_generated/subagents`.
fn antigravity_metadata(root: &Path, out: &mut Vec<PathBuf>) {
    if let Some(parent) = root.parent() {
        store_files(&parent.join("conversations"), STORE_DEPTH, out);
    }
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let subagents = entry.path().join(".system_generated").join("subagents");
        store_files(&subagents, STORE_DEPTH, out);
    }
}

/// Adds to `out` the files in `dir`, and in its folders down to [`STORE_DEPTH`] levels below
/// a store root, that a session-store reader can open: SQLite databases and their
/// write-ahead logs, and JSON and JSON Lines files. Symbolic links are not followed.
fn store_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() && depth < STORE_DEPTH => store_files(&path, depth + 1, out),
            Ok(kind) if kind.is_file() && is_store_file(&path) => out.push(path),
            _ => {}
        }
    }
}

fn is_store_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase());
    name.is_some_and(|n| {
        [".db", ".sqlite", ".json", ".jsonl", "-wal"]
            .iter()
            .any(|end| n.ends_with(end))
    })
}

/// A hash of `path` and its length and modified time, or of `path` alone when it cannot
/// be read or is the file `skip` identifies.
fn file_hash(path: &Path, skip: Option<FileId>) -> u64 {
    let state = fs::metadata(path)
        .ok()
        .filter(|m| {
            let id = file_id(m);
            id.is_none() || id != skip
        })
        .map(|m| (m.len(), m.modified().ok()));
    hash(&(path, state))
}

/// A file's device and inode numbers.
type FileId = (u64, u64);

/// The device and inode numbers of the file `m` describes; none off Unix, where the
/// standard library gives no stable file identity.
fn file_id(m: &fs::Metadata) -> Option<FileId> {
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    };
    #[cfg(not(unix))]
    let id = {
        let _ = m;
        None
    };
    id
}

/// The file standard output points to, so that a report redirected into a watched folder
/// does not start the next.
fn stdout_file() -> Option<FileId> {
    #[cfg(unix)]
    let owned = std::os::fd::AsFd::as_fd(&io::stdout()).try_clone_to_owned();
    #[cfg(windows)]
    let owned = std::os::windows::io::AsHandle::as_handle(&io::stdout()).try_clone_to_owned();
    file_id(&fs::File::from(owned.ok()?).metadata().ok()?)
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
