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

/// Prints the report `cli` asks for to `out`, then checks the files it read every
/// `--on-write-interval` seconds and prints it again once they have changed and a check
/// finds no further change. A run that fails is reported on `err` and the watch goes on.
/// It returns when `out` is closed; Ctrl-C ends the process.
///
/// # Errors
/// Returns a message when `--on-write` goes with a command it does not apply to, or when
/// `out` cannot be written for a reason other than being closed.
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
    if matches!(
        cli.command,
        Command::Live { .. }
            | Command::Stranded { .. }
            | Command::Diff { .. }
            | Command::Baseline { .. }
            | Command::Completions { .. }
    ) {
        return Err(
            "--on-write applies to the report commands, not to live, stranded, diff, \
                    baseline or completions"
                .to_owned(),
        );
    }
    let read = agents_read(&cli.command);
    let interval = Duration::from_secs(cli.on_write_interval);
    let ran = digest(cli, &read);
    let done = print_report(cli, out, err).and_then(|()| {
        let every = cli.on_write_interval;
        let _ = writeln!(
            err,
            "bigsister: watching for writes every {every} s; Ctrl-C stops"
        );
        let report = || print_report(cli, out, err);
        poll(ran, || digest(cli, &read), report, || wait(interval), polls)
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
        Ok((text, _, _)) => {
            out.write_all(text.as_bytes())?;
            out.flush()
        }
        Err(e) => {
            let _ = writeln!(err, "bigsister: {e}");
            Ok(())
        }
    }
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
/// so that it changes when one is written, truncated, added or removed.
fn digest(cli: &Cli, read: &[Agent]) -> u64 {
    let home =
        std::env::home_dir().map(|h| crate::report::display_path(&h.display().to_string(), None));
    let mut sum = cli.prices.as_deref().map_or(0, file_hash);
    match crate::resolve_roots(cli, read, home.as_deref()) {
        Ok((roots, _)) => {
            for (agent, root) in &roots {
                sum = sum.wrapping_add(hash(&(agent.name(), root)));
                for file in watched_files(*agent, root) {
                    sum = sum.wrapping_add(file_hash(&file));
                }
            }
        }
        Err(e) => sum = sum.wrapping_add(hash(&e)),
    }
    sum
}

/// The files under `root` that a run reads for `agent`: the transcripts it lists, whatever
/// their age, or for a session store, the files [`store_files`] finds.
fn watched_files(agent: Agent, root: &Path) -> Vec<PathBuf> {
    match agent {
        Agent::OpenCode
        | Agent::CopilotVscode
        | Agent::CopilotApp
        | Agent::Hermes
        | Agent::OpenClaw => {
            let mut files = Vec::new();
            store_files(root, 0, &mut files);
            files
        }
        _ => {
            let mut stats = RootStats::new(agent, root.to_path_buf());
            crate::scan::root_files(agent, root, SystemTime::UNIX_EPOCH, &mut stats)
        }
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
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth < STORE_DEPTH {
            store_files(&path, depth + 1, out);
        } else if kind.is_file() && is_store_file(&path) {
            out.push(path);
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
/// be read.
fn file_hash(path: &Path) -> u64 {
    let state = fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().ok()));
    hash(&(path, state))
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
