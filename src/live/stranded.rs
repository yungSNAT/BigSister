//! Read-only stranded Git work-tree detection: finds dirty, unpushed or
//! push-status-unknown Git work trees under explicit `--root` folders that no live
//! coding-agent session is currently working in.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use jiff::Timestamp;
use rayon::prelude::*;
use serde_json::{Value, json};

use super::{Session, State, registry, safe_branch};
use crate::report::{Opts, Section, Table, display_path, rfc3339};

/// Folder levels below each `--root` searched for Git work trees.
const DEPTH: usize = 3;
/// Folders skipped whilst searching for repositories.
const SKIP: [&str; 3] = ["target", "node_modules", ".git"];

/// Whether unpushed commits could be verified against remote-tracking refs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushStatus {
    /// Verified count of commits not reachable from any remote-tracking ref.
    Known(usize),
    /// No remote-tracking refs exist under `refs/remotes`.
    NoRemote,
    /// Push-status check failed (for example a broken ref).
    Unknown,
}

impl PushStatus {
    #[must_use]
    pub fn unpushed(self) -> Option<usize> {
        match self {
            Self::Known(n) => Some(n),
            Self::NoRemote | Self::Unknown => None,
        }
    }

    #[must_use]
    pub fn is_unknown(self) -> bool {
        !matches!(self, Self::Known(_))
    }

    #[must_use]
    pub fn no_remote(self) -> bool {
        matches!(self, Self::NoRemote)
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Known(_) => "known",
            Self::NoRemote | Self::Unknown => "unknown",
        }
    }
}

/// Inspected Git state for one work tree.
#[derive(Debug)]
pub struct Tree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub dirty: usize,
    pub push_status: PushStatus,
    pub newest_change: Option<Timestamp>,
    pub attended: bool,
}

/// Discovers and inspects Git work trees under `roots` against live `sessions`,
/// screening out trees whose newest dirty file, unpushed commit or `HEAD` commit
/// (when push status is unknown) predates `active_since`.
pub fn inspect_roots(
    roots: &[PathBuf],
    active_since: SystemTime,
    sessions: &[Session],
    now: Timestamp,
    opts: &Opts,
) -> (Section, usize) {
    let live_cwds = live_cwds(sessions);
    let active_ts = Timestamp::try_from(active_since).unwrap_or(Timestamp::MIN);
    let all = discover(roots);
    let inspected: Vec<Option<Tree>> = all
        .into_par_iter()
        .map(|p| inspect_tree(&p, &live_cwds))
        .collect();
    let unread = inspected.iter().filter(|t| t.is_none()).count();
    let (mut trees, screened): (Vec<Tree>, Vec<Tree>) = inspected
        .into_iter()
        .flatten()
        .filter(|t| t.dirty > 0 || t.push_status != PushStatus::Known(0))
        .partition(|t| t.newest_change.is_none_or(|ts| ts >= active_ts));
    trees.sort_by(|a, b| {
        b.newest_change
            .cmp(&a.newest_change)
            .then_with(|| a.path.cmp(&b.path))
    });
    let (mut section, findings) = build_section(&trees, screened.len(), live_cwds.len(), now, opts);
    if unread > 0 {
        section.notes.push(format!(
            "Work trees Git could not read, which no count includes: {unread}."
        ));
    }
    (section, findings)
}

fn live_cwds(sessions: &[Session]) -> Vec<String> {
    sessions
        .iter()
        .filter(|s| s.state == State::Live || s.process == Some(registry::Process::Running))
        .filter_map(|s| s.cwd.as_deref())
        .map(path_key)
        .filter(|k| !k.is_empty())
        .collect()
}

fn discover(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    let mut canon_roots = Vec::new();
    for root in roots {
        if root.is_dir() {
            if let Ok(canon) = fs::canonicalize(root) {
                canon_roots.push(canon);
            }
            walk(root, 0, &mut found);
        }
    }
    let linked: Vec<PathBuf> = found
        .iter()
        .flat_map(|p| linked_worktrees(p, &canon_roots))
        .collect();
    found.extend(linked);
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|p| {
            let canon = fs::canonicalize(p);
            let key = canon.as_deref().unwrap_or(p);
            seen.insert(path_key(&key.to_string_lossy()))
        })
        .collect()
}

fn walk(dir: &Path, depth: usize, found: &mut BTreeSet<PathBuf>) {
    if is_git_tree(dir) {
        found.insert(dir.to_path_buf());
        return;
    }
    if depth >= DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if SKIP.iter().any(|&s| name == s) {
            continue;
        }
        if entry
            .file_type()
            .is_ok_and(|t| t.is_dir() && !t.is_symlink())
        {
            walk(&path, depth + 1, found);
        }
    }
}

fn is_git_tree(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(".git")).is_ok()
}

fn has_unc_or_device_prefix(raw: &str) -> bool {
    let s = raw.trim();
    matches!(s.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..])
        || s.starts_with("\\??\\")
        || s.starts_with("/??/")
}

fn linked_worktrees(tree: &Path, canon_roots: &[PathBuf]) -> Vec<PathBuf> {
    let worktrees_dir = tree.join(".git").join("worktrees");
    let Ok(entries) = fs::read_dir(worktrees_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(text) = fs::read_to_string(entry.path().join("gitdir")) else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if has_unc_or_device_prefix(trimmed) {
            continue;
        }
        let raw = PathBuf::from(trimmed);
        let gitfile = if raw.is_absolute() {
            raw
        } else {
            clean_path(&entry.path().join(raw))
        };
        if let Some(parent) = gitfile.parent()
            && parent.is_dir()
            && let Ok(canon_parent) = fs::canonicalize(parent)
            && canon_roots.iter().any(|r| canon_parent.starts_with(r))
        {
            out.push(parent.to_path_buf());
        }
    }
    out
}

fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                None | Some(Component::ParentDir) => out.push(c.as_os_str()),
                Some(_) => {}
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn inspect_tree(tree: &Path, live_cwds: &[String]) -> Option<Tree> {
    let raw = run_git(
        tree,
        &[
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v2",
            "--no-renames",
            "--branch",
            "-z",
        ],
    )?;
    let status = parse_status(&raw);
    let mut newest = newest_dirty_time(tree, &status.dirty);
    let synced = status.has_upstream && status.ahead == 0 && !upstream_is_local(tree);
    let push_status = if status.unborn || synced {
        PushStatus::Known(0)
    } else {
        check_unpushed(tree, &mut newest)
    };
    let tkey = path_key(&tree.to_string_lossy());
    let attended = live_cwds.iter().any(|cwd| path_inside(cwd, &tkey));
    Some(Tree {
        path: tree.to_path_buf(),
        branch: status.branch,
        dirty: status.dirty.len(),
        push_status,
        newest_change: newest,
        attended,
    })
}

/// Runs `git` on the repository in `dir`, not on one in a folder above it or one the
/// environment names, as it does in a Git hook. It fetches no object a partial clone lacks:
/// Git before 2.45 knows only `GIT_ALLOW_PROTOCOL`, and fails. `status` takes
/// `--no-renames` as it would need them to tell a rename.
fn run_git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let tree = std::path::absolute(dir).ok()?;
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "none")
        .env("GIT_CEILING_DIRECTORIES", tree.parent().unwrap_or(&tree))
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

struct Status {
    branch: Option<String>,
    unborn: bool,
    has_upstream: bool,
    ahead: usize,
    dirty: Vec<String>,
}

fn parse_status(raw: &[u8]) -> Status {
    let mut branch = None;
    let mut unborn = false;
    let mut has_upstream = false;
    let mut saw_ab = false;
    let mut ahead = 0;
    let mut dirty = Vec::new();
    for part in raw.split(|&b| b == 0) {
        let line = String::from_utf8_lossy(part);
        if line == "# branch.oid (initial)" {
            unborn = true;
        } else if let Some(head) = line.strip_prefix("# branch.head ") {
            if head != "(detached)" {
                branch = Some(head.to_owned());
            }
        } else if line.starts_with("# branch.upstream ") {
            has_upstream = true;
        } else if let Some(ab) = line.strip_prefix("# branch.ab +")
            && let Some(n) = ab.split_whitespace().next().and_then(|n| n.parse().ok())
        {
            saw_ab = true;
            ahead = n;
        } else if let Some(path) = dirty_entry(&line) {
            dirty.push(path.to_owned());
        }
    }
    Status {
        branch,
        unborn,
        has_upstream: has_upstream && saw_ab,
        ahead,
        dirty,
    }
}

fn dirty_entry(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("? ") {
        return Some(rest);
    }
    if line.starts_with("1 ") {
        return line.splitn(9, ' ').nth(8);
    }
    if line.starts_with("u ") {
        return line.splitn(11, ' ').nth(10);
    }
    None
}

fn newest_dirty_time(tree: &Path, paths: &[String]) -> Option<Timestamp> {
    paths
        .iter()
        .filter_map(|rel| {
            let full = tree.join(rel);
            let mtime = fs::metadata(&full)
                .or_else(|_| fs::metadata(full.parent().unwrap_or(tree)))
                .and_then(|m| m.modified())
                .ok()?;
            Timestamp::try_from(mtime).ok()
        })
        .max()
}

/// Whether the upstream of `HEAD` is a branch of the same repository, so that being level
/// with it does not mean pushed.
fn upstream_is_local(tree: &Path) -> bool {
    run_git(
        tree,
        &["rev-parse", "--symbolic-full-name", "HEAD@{upstream}"],
    )
    .is_none_or(|name| name.starts_with(b"refs/heads/"))
}

fn check_unpushed(tree: &Path, newest: &mut Option<Timestamp>) -> PushStatus {
    let status = match run_git(tree, &["for-each-ref", "--count=1", "refs/remotes"]) {
        None => PushStatus::Unknown,
        Some(refs) if refs.is_empty() => PushStatus::NoRemote,
        Some(_) => run_git(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"])
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| s.trim().parse().ok())
            .map_or(PushStatus::Unknown, PushStatus::Known),
    };
    let unpushed: &[&str] = match status {
        PushStatus::Known(0) => return status,
        PushStatus::Known(_) => &["HEAD", "--not", "--remotes"],
        PushStatus::NoRemote | PushStatus::Unknown => &["HEAD"],
    };
    if let Some(ts) = commit_time(tree, unpushed) {
        *newest = Some(newest.map_or(ts, |cur| cur.max(ts)));
    }
    status
}

/// The time of the newest commit in `range`. `--no-show-signature` overrides a repository
/// whose config would have `log` run the signature program it names.
fn commit_time(tree: &Path, range: &[&str]) -> Option<Timestamp> {
    let log = ["log", "-1", "--no-show-signature", "--format=%ct"];
    run_git(tree, &[&log[..], range].concat())
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .and_then(|secs| Timestamp::from_second(secs).ok())
}

pub(crate) fn path_key(raw: &str) -> String {
    let norm = raw.replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    #[cfg(windows)]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_owned()
    }
}

pub(crate) fn path_inside(child: &str, parent: &str) -> bool {
    child == parent
        || child
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn build_section(
    trees: &[Tree],
    screened: usize,
    live_count: usize,
    now: Timestamp,
    opts: &Opts,
) -> (Section, usize) {
    let (unattended, attended): (Vec<&Tree>, Vec<&Tree>) = trees.iter().partition(|t| !t.attended);
    let dirty_trees = trees.iter().filter(|t| t.dirty > 0).count();
    let unpushed_trees = trees
        .iter()
        .filter(|t| t.push_status.unpushed().is_some_and(|n| n > 0))
        .count();
    let unknown_push = trees.iter().filter(|t| t.push_status.is_unknown()).count();
    let mut tables = vec![status_table(&unattended, &attended)];
    if opts.paths {
        tables.push(unattended_table(&unattended, now, opts));
    }
    let mut notes = Vec::new();
    if !unattended.is_empty() && !opts.paths {
        notes.push(
            "Pass --paths to list each unattended work tree path (and --by-branch for Git branch names)."
                .to_owned(),
        );
    }
    if unknown_push > 0 {
        notes.push(
            "Work trees with unknown push status lack remote-tracking refs or failed the push check; unpushed commit totals count verified unpushed commits only."
                .to_owned(),
        );
    }
    let section = Section {
        name: "stranded",
        title: "Dirty, unpushed or push-status-unknown Git work trees with no live session",
        summary: vec![
            ("unattended_trees".to_owned(), json!(unattended.len())),
            ("attended_trees".to_owned(), json!(attended.len())),
            ("dirty_trees".to_owned(), json!(dirty_trees)),
            ("unpushed_trees".to_owned(), json!(unpushed_trees)),
            ("push_status_unknown_trees".to_owned(), json!(unknown_push)),
            ("screened_trees".to_owned(), json!(screened)),
            ("live_sessions".to_owned(), json!(live_count)),
        ],
        tables,
        notes,
    };
    (section, unattended.len())
}

fn status_table(unattended: &[&Tree], attended: &[&Tree]) -> Table {
    let mut table = Table::new(
        "Work trees by attendance status",
        vec![
            "status",
            "trees",
            "dirty_files",
            "unpushed_commits",
            "push_status_unknown",
        ],
    );
    for (label, group) in [("unattended", unattended), ("attended", attended)] {
        let d: usize = group.iter().map(|t| t.dirty).sum();
        let u: usize = group.iter().filter_map(|t| t.push_status.unpushed()).sum();
        let unknown = group.iter().filter(|t| t.push_status.is_unknown()).count();
        table.rows.push(vec![
            json!(label),
            json!(group.len()),
            json!(d),
            json!(u),
            json!(unknown),
        ]);
    }
    table
}

fn unattended_table(unattended: &[&Tree], now: Timestamp, opts: &Opts) -> Table {
    let mut cols = vec!["path"];
    if opts.by_branch {
        cols.push("branch");
    }
    cols.extend([
        "dirty",
        "unpushed",
        "push_status",
        "no_remote",
        "age_hours",
        "newest_change",
    ]);
    let mut table = Table::new("Unattended work trees, newest change first", cols);
    for t in unattended {
        let shown = display_path(&t.path.display().to_string(), opts.home.as_deref());
        let age_hours = t.newest_change.map(|at| {
            let secs = (now - at).as_secs().max(0);
            #[expect(clippy::cast_precision_loss, reason = "ages stay small")]
            let h = ((secs as f64 / 3600.0) * 10.0).round() / 10.0;
            json!(h)
        });
        let mut row = vec![json!(shown)];
        if opts.by_branch {
            row.push(match t.branch.as_deref() {
                Some(b) => json!(safe_branch(b)),
                None => Value::Null,
            });
        }
        row.extend([
            json!(t.dirty),
            t.push_status.unpushed().map_or(Value::Null, |n| json!(n)),
            json!(t.push_status.name()),
            json!(t.push_status.no_remote()),
            age_hours.unwrap_or(Value::Null),
            t.newest_change.map_or(Value::Null, |at| json!(rfc3339(at))),
        ]);
        table.rows.push(row);
    }
    table.truncate(opts.limit);
    table
}

#[cfg(test)]
#[path = "stranded_tests.rs"]
mod tests;
