//! Read-only stranded Git work-tree detection: finds dirty or unpushed Git work trees
//! under explicit `--root` folders that no live coding-agent session is currently
//! working in.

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

/// Inspected Git state for one work tree.
#[derive(Debug, Default)]
pub struct Tree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub dirty: usize,
    pub unpushed: usize,
    pub no_remote: bool,
    pub newest_change: Option<Timestamp>,
    pub attended: bool,
}

/// Discovers and inspects Git work trees under `roots` against live `sessions`,
/// screening out trees whose newest dirty file or unpushed commit predates `active_since`.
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
    let inspected: Vec<Tree> = all
        .into_par_iter()
        .filter_map(|p| inspect_tree(&p, &live_cwds))
        .filter(|t| t.dirty > 0 || t.unpushed > 0)
        .collect();
    let (mut trees, screened): (Vec<Tree>, Vec<Tree>) = inspected
        .into_iter()
        .partition(|t| t.newest_change.is_none_or(|ts| ts >= active_ts));
    trees.sort_by(|a, b| {
        b.newest_change
            .cmp(&a.newest_change)
            .then_with(|| a.path.cmp(&b.path))
    });
    build_section(&trees, screened.len(), live_cwds.len(), now, opts)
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
    for root in roots {
        if root.is_dir() {
            walk(root, 0, &mut found);
        }
    }
    let linked: Vec<PathBuf> = found.iter().flat_map(|p| linked_worktrees(p)).collect();
    found.extend(linked);
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|p| seen.insert(path_key(&p.to_string_lossy())))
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

fn linked_worktrees(tree: &Path) -> Vec<PathBuf> {
    let worktrees_dir = tree.join(".git").join("worktrees");
    let Ok(entries) = fs::read_dir(worktrees_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(text) = fs::read_to_string(entry.path().join("gitdir")) else {
            continue;
        };
        let raw = PathBuf::from(text.trim());
        let gitfile = if raw.is_absolute() {
            raw
        } else {
            clean_path(&entry.path().join(raw))
        };
        if let Some(parent) = gitfile.parent()
            && parent.is_dir()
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
            Component::ParentDir => {
                out.pop();
            }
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
            "--branch",
            "-z",
        ],
    )?;
    let (branch, has_upstream, ahead, dirty_paths) = parse_status(&raw);
    let mut newest = newest_dirty_time(tree, &dirty_paths);
    let (unpushed, no_remote) = if !has_upstream || ahead > 0 {
        check_unpushed(tree, &mut newest)
    } else {
        (0, false)
    };
    let tkey = path_key(&tree.to_string_lossy());
    let attended = live_cwds.iter().any(|cwd| path_inside(cwd, &tkey));
    Some(Tree {
        path: tree.to_path_buf(),
        branch,
        dirty: dirty_paths.len(),
        unpushed,
        no_remote,
        newest_change: newest,
        attended,
    })
}

fn run_git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn parse_status(raw: &[u8]) -> (Option<String>, bool, usize, Vec<String>) {
    let mut branch = None;
    let mut has_upstream = false;
    let mut saw_ab = false;
    let mut ahead = 0;
    let mut dirty = Vec::new();
    let mut parts = raw.split(|&b| b == 0).peekable();
    while let Some(part) = parts.next() {
        let line = String::from_utf8_lossy(part);
        if let Some(head) = line.strip_prefix("# branch.head ") {
            if head != "(detached)" {
                branch = Some(head.to_owned());
            }
        } else if line.starts_with("# branch.upstream ") {
            has_upstream = true;
        } else if let Some(ab) = line.strip_prefix("# branch.ab +") {
            saw_ab = true;
            ahead = ab
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if let Some(path) = dirty_entry(&line) {
            if line.starts_with("2 ") {
                let _ = parts.next();
            }
            dirty.push(path.to_owned());
        }
    }
    (branch, has_upstream && saw_ab, ahead, dirty)
}

fn dirty_entry(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("? ") {
        return Some(rest);
    }
    if line.starts_with("1 ") {
        return line.splitn(9, ' ').nth(8);
    }
    if line.starts_with("2 ") {
        return line
            .splitn(10, ' ')
            .nth(9)
            .map(|s| s.split('\t').next().unwrap_or(s));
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

fn check_unpushed(tree: &Path, newest: &mut Option<Timestamp>) -> (usize, bool) {
    let has_remote = run_git(tree, &["for-each-ref", "--count=1", "refs/remotes"])
        .is_some_and(|b| !b.is_empty());
    if !has_remote {
        return (0, true);
    }
    let count: usize = run_git(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"])
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if count > 0
        && let Some(ts) = run_git(
            tree,
            &["log", "-1", "--format=%ct", "HEAD", "--not", "--remotes"],
        )
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .and_then(|secs| Timestamp::from_second(secs).ok())
    {
        *newest = Some(newest.map_or(ts, |cur| cur.max(ts)));
    }
    (count, false)
}

pub(crate) fn path_key(raw: &str) -> String {
    let norm = raw.replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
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
    let unpushed_trees = trees.iter().filter(|t| t.unpushed > 0).count();
    let mut by_status = Table::new(
        "Work trees by attendance status",
        vec!["status", "trees", "dirty_files", "unpushed_commits"],
    );
    for (label, group) in [("unattended", &unattended), ("attended", &attended)] {
        let d: usize = group.iter().map(|t| t.dirty).sum();
        let u: usize = group.iter().map(|t| t.unpushed).sum();
        by_status
            .rows
            .push(vec![json!(label), json!(group.len()), json!(d), json!(u)]);
    }
    let mut tables = vec![by_status];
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
    let section = Section {
        name: "stranded",
        title: "Dirty or unpushed Git work trees with no live session",
        summary: vec![
            ("unattended_trees".to_owned(), json!(unattended.len())),
            ("attended_trees".to_owned(), json!(attended.len())),
            ("dirty_trees".to_owned(), json!(dirty_trees)),
            ("unpushed_trees".to_owned(), json!(unpushed_trees)),
            ("screened_trees".to_owned(), json!(screened)),
            ("live_sessions".to_owned(), json!(live_count)),
        ],
        tables,
        notes,
    };
    (section, unattended.len())
}

fn unattended_table(unattended: &[&Tree], now: Timestamp, opts: &Opts) -> Table {
    let mut cols = vec!["path"];
    if opts.by_branch {
        cols.push("branch");
    }
    cols.extend([
        "dirty",
        "unpushed",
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
            json!(t.unpushed),
            json!(t.no_remote),
            age_hours.unwrap_or(Value::Null),
            t.newest_change.map_or(Value::Null, |at| json!(rfc3339(at))),
        ]);
        table.rows.push(row);
    }
    table.truncate(opts.limit);
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_and_path_containment() {
        let raw = [
            "# branch.head feature/test",
            "# branch.upstream origin/feature/test",
            "# branch.ab +2 -0",
            "1 M. N... 100644 100644 100644 a b src/a.rs",
            "2 R. N... 100644 100644 100644 a b R100 src/new.rs",
            "src/old.rs",
            "? untracked.txt",
            "u UU N... 100644 100644 100644 100644 a b c conflict.rs",
            "",
        ]
        .join("\0")
        .into_bytes();
        let (branch, up, ahead, dirty) = parse_status(&raw);
        assert_eq!(branch.as_deref(), Some("feature/test"));
        assert!(up);
        assert_eq!(ahead, 2);
        assert_eq!(
            dirty,
            ["src/a.rs", "src/new.rs", "untracked.txt", "conflict.rs"]
        );

        let detached = b"# branch.head (detached)\0";
        assert_eq!(parse_status(detached).0, None);
        let gone = b"# branch.head feat\0# branch.upstream origin/feat\0";
        assert!(!parse_status(gone).1);
        assert!(dirty_entry("# branch.oid 123").is_none());

        assert!(path_inside("/work/repo/sub", "/work/repo"));
        assert!(path_inside("/work/repo", "/work/repo"));
        assert!(!path_inside("/work/repo2", "/work/repo"));
        assert_eq!(clean_path(Path::new("./a/b/../d")), PathBuf::from("a/d"));
    }

    #[test]
    fn walk_and_table_cover_depth_skip_broken_git_and_detached_branch() {
        let dir = std::env::temp_dir().join(format!("bigsister-str-u-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("target/nested")).unwrap();
        fs::create_dir_all(dir.join("a/b/c/d")).unwrap();
        fs::create_dir_all(dir.join("fake-repo/.git/worktrees/broken")).unwrap();
        fs::create_dir_all(dir.join("fake-repo/.git/worktrees/rel")).unwrap();
        fs::create_dir_all(dir.join("rel-wt")).unwrap();
        fs::write(
            dir.join("fake-repo/.git/worktrees/rel/gitdir"),
            "../../../../rel-wt/.git\n",
        )
        .unwrap();
        let reg = dir.join("not-a-dir");
        fs::write(&reg, "x").unwrap();

        let mut found = BTreeSet::new();
        walk(&reg, 0, &mut found);
        assert!(found.is_empty());

        let trees = discover(std::slice::from_ref(&dir));
        assert_eq!(trees.len(), 2);
        assert!(inspect_tree(&trees[0], &[]).is_none());

        let t = Tree {
            path: dir.join("detached"),
            branch: None,
            dirty: 1,
            unpushed: 0,
            no_remote: false,
            newest_change: None,
            attended: false,
        };
        let mut opts = Opts {
            limit: 10,
            paths: true,
            by_branch: true,
            by_day: false,
            by_folder: false,
            home: None,
            usd_per_mtok: None,
            prices_source: None,
        };
        let tbl = unattended_table(&[&t], Timestamp::now(), &opts);
        assert_eq!(tbl.rows[0][1], Value::Null);
        opts.by_branch = false;
        assert_eq!(
            unattended_table(&[&t], Timestamp::now(), &opts).rows[0].len(),
            6
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
