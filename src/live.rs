//! Live coding-agent session status (`bigsister live`) and unattended dirty/unpushed
//! Git work-tree detection (`bigsister stranded`).
//!
//! Preserves BigSister's content-free privacy invariant: never prints message text,
//! tool inputs, tool outputs or conversation titles. Working directories and work-tree
//! paths appear only with `--paths`, and Git branch names only with `--by-branch`.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod registry;
pub mod stranded;
pub mod tail;

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::cli::{AgentChoice, Cli};
use crate::report::{Meta, Opts, Section, Table, display_path, rfc3339};
use crate::scan::{Agent, RootStats};
use crate::time::parse_ts;
use crate::{allows_agent, breaches, folder_problem, render_report, verdict, window_start};

/// Bytes read back from the end of a transcript before stopping.
pub const SCAN_CAP: u64 = 64 << 20;

/// Subset of `Agent` variants read by `bigsister live` and `bigsister stranded`.
#[derive(Clone, Copy)]
enum LiveAgent {
    Claude,
    Codex,
    Antigravity,
    AntigravityCli,
}

impl LiveAgent {
    fn agent(self) -> Agent {
        match self {
            Self::Claude => Agent::Claude,
            Self::Codex => Agent::Codex,
            Self::Antigravity => Agent::Antigravity,
            Self::AntigravityCli => Agent::AntigravityCli,
        }
    }
}

/// Turn state, ordered for display: live first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Live,
    CutOff,
    #[default]
    Unknown,
    Idle,
}

impl State {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            State::Live => "live",
            State::CutOff => "cut off",
            State::Unknown => "unknown",
            State::Idle => "idle",
        }
    }
}

/// Primary window of a Codex `token_count` event's `rate_limits`.
#[derive(Debug, Clone)]
pub struct CodexLimit {
    pub used_percent: f64,
    pub window_minutes: Option<i64>,
    pub resets_at: Option<Timestamp>,
    pub at: Option<Timestamp>,
}

/// Content-free metadata for one live or recently modified session.
#[derive(Debug)]
pub struct Session {
    pub agent: Agent,
    pub id: String,
    pub parent: Option<String>,
    pub cwd: Option<String>,
    pub state: State,
    pub state_event: Option<String>,
    pub state_at: Option<String>,
    pub modified: SystemTime,
    pub path: PathBuf,
    pub codex_limit: Option<CodexLimit>,
    pub process: Option<registry::Process>,
    pub limit_stop: bool,
    pub entrypoint: Option<String>,
}

impl Session {
    fn new(agent: Agent, path: &Path, modified: SystemTime) -> Self {
        Self {
            agent,
            id: String::new(),
            parent: None,
            cwd: None,
            state: State::Unknown,
            state_event: None,
            state_at: None,
            modified,
            path: path.to_path_buf(),
            codex_limit: None,
            process: None,
            limit_stop: false,
            entrypoint: None,
        }
    }

    fn decide(&mut self, state: State, event: String, record: &Value) {
        if self.state_event.is_none() {
            self.state = state;
            self.state_event = Some(event);
            self.state_at = record
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_ts)
                .map(rfc3339);
        }
    }
}

fn is_safe_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Sanitises an identifier (session id, parent id, entrypoint or stop reason) using
/// BigSister's safe-token alphabet; anything else becomes `(other)`.
#[must_use]
pub(crate) fn safe_label(s: &str) -> String {
    if is_safe_token(s) {
        s.to_owned()
    } else {
        "(other)".to_owned()
    }
}

/// Sanitises a Git branch name (`/`-separated safe segments up to 128 bytes).
#[must_use]
pub(crate) fn safe_branch(s: &str) -> String {
    let ok = !s.is_empty() && s.len() <= 128 && s.split('/').all(is_safe_token);
    if ok {
        s.to_owned()
    } else {
        "(other)".to_owned()
    }
}

/// Lists non-symlink `*.jsonl` files in `dir` modified at or after `since`, returning
/// non-symlink subfolders.
pub(crate) fn list_jsonl(
    dir: &Path,
    since: SystemTime,
    found: &mut Vec<(PathBuf, SystemTime)>,
    warnings: &mut Vec<String>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return dirs,
        Err(e) => {
            warnings.push(format!("cannot read folder: {e}"));
            return dirs;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => dirs.push(path),
            Ok(meta)
                if !meta.file_type().is_symlink()
                    && meta.is_file()
                    && path.extension().is_some_and(|e| e == "jsonl") =>
            {
                if let Ok(t) = meta.modified()
                    && t >= since
                {
                    found.push((path, t));
                }
            }
            _ => {}
        }
    }
    dirs
}

fn ts_to_sys(ts: Timestamp) -> SystemTime {
    let secs = ts.as_second();
    if secs >= 0 {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs.cast_unsigned())
    } else {
        SystemTime::UNIX_EPOCH
    }
}

/// Runs `bigsister live`.
///
/// # Errors
/// Returns a message when `--sample` is passed, `--since` is invalid, no transcript
/// folder can be read, or `--fail-on` names an absent section.
pub fn run_live(
    cli: &Cli,
    session_filter: Option<&str>,
    claude_sessions_root: Option<&Path>,
) -> Result<(String, u8, Vec<String>), String> {
    if cli.sample {
        return Err("--sample does not apply to live".to_owned());
    }
    let since_ts = window_start(cli)?;
    let home = std::env::home_dir();
    let home_display = home
        .as_ref()
        .map(|h| display_path(&h.display().to_string(), None));
    let (roots, skipped) = resolve_live_roots(cli, home_display.as_deref(), true, true)?;
    let now_sys = SystemTime::now();
    let since_sys = if session_filter.is_some() {
        SystemTime::UNIX_EPOCH
    } else {
        since_ts.map_or(SystemTime::UNIX_EPOCH, ts_to_sys)
    };
    let (sessions, stats, warnings) = scan_live(
        &roots,
        since_sys,
        session_filter,
        claude_sessions_root,
        home.as_deref(),
        now_sys,
    );
    let opts = make_opts(cli, home_display.clone());
    let sections = vec![build_live_section(&sessions, &warnings, now_sys, &opts)];
    let meta = Meta {
        since: since_ts.unwrap_or(Timestamp::MAX),
        roots: &stats,
        skipped_roots: &skipped,
        home: home_display.as_deref(),
        records_scanned: stats.iter().any(|r| r.files_with_records > 0),
    };
    let (code, lines) = verdict(cli, &stats, breaches(cli, &sections, &[])?);
    Ok((render_report(cli, &meta, &sections), code, lines))
}

/// Runs `bigsister stranded`.
///
/// # Errors
/// Returns a message when `--sample` is passed, `--since` is invalid, a `--root` folder
/// does not exist, or `--fail-on` names an absent section.
pub fn run_stranded(
    cli: &Cli,
    work_roots: &[PathBuf],
    days: f64,
    claude_sessions_root: Option<&Path>,
) -> Result<(String, u8, Vec<String>), String> {
    if cli.sample {
        return Err("--sample does not apply to stranded".to_owned());
    }
    for root in work_roots {
        if !root.is_dir() {
            return Err(format!("stranded root not found: {}", root.display()));
        }
    }
    let since_ts = window_start(cli)?;
    let home = std::env::home_dir();
    let home_display = home
        .as_ref()
        .map(|h| display_path(&h.display().to_string(), None));
    let (roots, skipped) = resolve_live_roots(cli, home_display.as_deref(), false, false)?;
    let now_ts = Timestamp::now();
    let now_sys = SystemTime::now();
    let since_sys = since_ts.map_or(SystemTime::UNIX_EPOCH, ts_to_sys);
    let (sessions, stats, _) = scan_live(
        &roots,
        since_sys,
        None,
        claude_sessions_root,
        home.as_deref(),
        now_sys,
    );
    let active_since = now_sys
        .checked_sub(Duration::from_secs_f64(days * 86_400.0))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let opts = make_opts(cli, home_display.clone());
    let (section, unattended) =
        stranded::inspect_roots(work_roots, active_since, &sessions, now_ts, &opts);
    let sections = vec![section];
    let gate = [("stranded", unattended)];
    let meta = Meta {
        since: since_ts.unwrap_or(Timestamp::MAX),
        roots: &stats,
        skipped_roots: &skipped,
        home: home_display.as_deref(),
        records_scanned: !work_roots.is_empty(),
    };
    let (code, lines) = verdict(cli, &stats, breaches(cli, &sections, &gate)?);
    Ok((render_report(cli, &meta, &sections), code, lines))
}

fn make_opts(cli: &Cli, home: Option<String>) -> Opts {
    Opts {
        limit: cli.limit,
        paths: cli.paths,
        by_branch: cli.by_branch,
        by_day: cli.by_day,
        by_folder: cli.by_folder,
        home,
        usd_per_mtok: cli.usd_per_mtok,
        prices_source: None,
    }
}

type LiveRoots = (Vec<(LiveAgent, PathBuf)>, Vec<String>);

fn live_root_specs(cli: &Cli) -> [(LiveAgent, &[PathBuf], &'static str); 4] {
    [
        (LiveAgent::Claude, &cli.claude_root, ".claude/projects"),
        (LiveAgent::Codex, &cli.codex_root, ".codex/sessions"),
        (
            LiveAgent::Antigravity,
            &cli.antigravity_root,
            ".gemini/antigravity/brain",
        ),
        (
            LiveAgent::AntigravityCli,
            &cli.antigravity_cli_root,
            ".gemini/antigravity-cli/brain",
        ),
    ]
}

fn resolve_live_roots(
    cli: &Cli,
    home: Option<&str>,
    require_any: bool,
    include_antigravity: bool,
) -> Result<LiveRoots, String> {
    let (mut roots, mut skipped) = (Vec::new(), Vec::new());
    for (live_agent, explicit, default) in live_root_specs(cli) {
        let is_ag = matches!(
            live_agent,
            LiveAgent::Antigravity | LiveAgent::AntigravityCli
        );
        if (is_ag && !include_antigravity) || !allows_agent(cli, live_agent.agent()) {
            continue;
        }
        let given = !explicit.is_empty();
        let paths = match (given, home) {
            (true, _) => explicit.to_vec(),
            (false, Some(h)) => vec![PathBuf::from(h).join(default)],
            (false, None) => continue,
        };
        for path in paths {
            let Some(problem) = folder_problem(&path) else {
                roots.push((live_agent, path));
                continue;
            };
            let shown = display_path(&path.display().to_string(), home);
            let msg = format!(
                "{} transcript folder {problem}: {shown}",
                live_agent.agent().name()
            );
            if given || !matches!(cli.agent, AgentChoice::All | AgentChoice::Antigravity) {
                return Err(msg);
            }
            skipped.push(msg);
        }
    }
    if require_any && roots.is_empty() && !skipped.is_empty() {
        return Err(skipped.join("; "));
    }
    Ok((roots, skipped))
}

fn scan_live(
    roots: &[(LiveAgent, PathBuf)],
    since: SystemTime,
    only: Option<&str>,
    claude_sessions_root: Option<&Path>,
    home: Option<&Path>,
    now: SystemTime,
) -> (Vec<Session>, Vec<RootStats>, Vec<String>) {
    let mut sessions = Vec::new();
    let mut stats = Vec::new();
    let mut warnings = Vec::new();
    for (live_agent, root) in roots {
        let (root_sessions, rs) = scan_root(*live_agent, root, since, only, now, &mut warnings);
        sessions.extend(root_sessions);
        stats.push(rs);
    }
    annotate_claude_processes(&mut sessions, claude_sessions_root, home, &mut warnings);
    sessions.sort_by(|a, b| a.state.cmp(&b.state).then(b.modified.cmp(&a.modified)));
    (sessions, stats, warnings)
}

fn scan_root(
    live_agent: LiveAgent,
    root: &Path,
    since: SystemTime,
    only: Option<&str>,
    now: SystemTime,
    warnings: &mut Vec<String>,
) -> (Vec<Session>, RootStats) {
    let agent = live_agent.agent();
    let mut rs = RootStats::new(agent, root.to_path_buf());
    let found = match live_agent {
        LiveAgent::Claude => claude::find(root, since, warnings),
        LiveAgent::Codex => codex::find(root, since, warnings),
        LiveAgent::Antigravity | LiveAgent::AntigravityCli => {
            antigravity::find(root, since, warnings)
        }
    };
    let mut out = Vec::new();
    for (path, modified) in found {
        if only.is_some_and(|id| !matches_jsonl_session(live_agent, &path, id)) {
            continue;
        }
        rs.files += 1;
        match read_one(live_agent, &path, modified) {
            Ok(s) => {
                rs.files_with_records += 1;
                out.push(s);
            }
            Err(e) => {
                rs.unreadable += 1;
                warnings.push(format!("cannot read transcript: {e}"));
            }
        }
    }
    if matches!(
        live_agent,
        LiveAgent::Antigravity | LiveAgent::AntigravityCli
    ) {
        antigravity::annotate(root, agent, &mut out, now);
        if let Some(id) = only {
            out.retain(|s| s.id == id);
            let n = u64::try_from(out.len()).unwrap_or(u64::MAX);
            rs.files = n;
            rs.files_with_records = n;
        }
    }
    (out, rs)
}

fn read_one(agent: LiveAgent, path: &Path, modified: SystemTime) -> io::Result<Session> {
    match agent {
        LiveAgent::Claude => claude::read(path, modified),
        LiveAgent::Codex => codex::read(path, modified),
        LiveAgent::Antigravity | LiveAgent::AntigravityCli => {
            Ok(antigravity::read(agent.agent(), path, modified))
        }
    }
}

fn matches_jsonl_session(agent: LiveAgent, path: &Path, id: &str) -> bool {
    let Some(stem) = path
        .file_name()
        .and_then(|n| n.to_str()?.strip_suffix(".jsonl"))
    else {
        return false;
    };
    match agent {
        LiveAgent::Claude => stem == id || stem.strip_prefix("agent-") == Some(id),
        LiveAgent::Codex => {
            stem == id
                || stem
                    .strip_prefix("rollout-")
                    .and_then(|r| r.strip_suffix(id))
                    .is_some_and(|mid| mid.len() == 20 && mid.ends_with('-'))
        }
        LiveAgent::Antigravity | LiveAgent::AntigravityCli => true,
    }
}

fn annotate_claude_processes(
    sessions: &mut [Session],
    explicit: Option<&Path>,
    home: Option<&Path>,
    warnings: &mut Vec<String>,
) {
    if !sessions.iter().any(|s| s.agent == Agent::Claude) {
        return;
    }
    if !cfg!(windows) {
        for s in sessions.iter_mut().filter(|s| s.agent == Agent::Claude) {
            s.process = Some(registry::Process::Unknown);
        }
        return;
    }
    let dir = explicit
        .map(Path::to_path_buf)
        .or_else(|| home.map(|h| h.join(".claude").join("sessions")));
    let Some(dir) = dir else {
        return;
    };
    let reg = registry::read(&dir, warnings);
    for s in sessions.iter_mut().filter(|s| s.agent == Agent::Claude) {
        let mut proc_state = reg.process(s.parent.as_deref().unwrap_or(&s.id));
        if proc_state == registry::Process::None
            && s.entrypoint.as_deref() != Some(registry::REGISTERED_ENTRYPOINT)
        {
            proc_state = registry::Process::Unknown;
        }
        s.process = Some(proc_state);
        if proc_state == registry::Process::None && s.state == State::Live {
            s.state = State::CutOff;
        }
    }
}

fn build_live_section(
    sessions: &[Session],
    warnings: &[String],
    now: SystemTime,
    opts: &Opts,
) -> Section {
    let table = build_live_table(sessions, now, opts);
    let count = |st: State| sessions.iter().filter(|s| s.state == st).count();
    let limit_stops = sessions.iter().filter(|s| s.limit_stop).count();
    let mut summary = vec![
        ("sessions".to_owned(), json!(sessions.len())),
        ("live".to_owned(), json!(count(State::Live))),
        ("cut_off".to_owned(), json!(count(State::CutOff))),
        ("idle".to_owned(), json!(count(State::Idle))),
        ("unknown".to_owned(), json!(count(State::Unknown))),
        ("limit_stops".to_owned(), json!(limit_stops)),
    ];
    let mut notes = Vec::new();
    if let Some(lim) = newest_codex_limit(sessions) {
        add_codex_limit_summary(&mut summary, &mut notes, lim);
    }
    if !opts.paths && sessions.iter().any(|s| s.cwd.is_some()) {
        notes.push("Pass --paths to include each session's working folder.".to_owned());
    }
    notes.extend(warnings.iter().cloned());
    Section {
        name: "live",
        title: "Recent and active sessions (Claude, Codex, Antigravity)",
        summary,
        tables: vec![table],
        notes,
    }
}

fn build_live_table(sessions: &[Session], now: SystemTime, opts: &Opts) -> Table {
    let mut cols = vec![
        "agent",
        "id",
        "state",
        "process",
        "age_minutes",
        "parent",
        "entrypoint",
        "limit_stop",
        "state_event",
        "state_at",
        "modified",
    ];
    if opts.paths {
        cols.push("cwd");
    }
    let mut table = Table::new("Sessions, live first then most recently modified", cols);
    for s in sessions {
        let age = now
            .duration_since(s.modified)
            .map_or(0, |d| d.as_secs() / 60);
        let modified = Timestamp::try_from(s.modified).ok().map(rfc3339);
        let mut row = vec![
            json!(s.agent.name()),
            json!(s.id),
            json!(s.state.name()),
            s.process.map_or(Value::Null, |p| json!(p.name())),
            json!(age),
            s.parent.as_deref().map_or(Value::Null, |p| json!(p)),
            s.entrypoint.as_deref().map_or(Value::Null, |e| json!(e)),
            json!(s.limit_stop),
            s.state_event.as_deref().map_or(Value::Null, |e| json!(e)),
            s.state_at.as_deref().map_or(Value::Null, |t| json!(t)),
            modified.map_or(Value::Null, |m| json!(m)),
        ];
        if opts.paths {
            let cwd = s
                .cwd
                .as_deref()
                .map(|c| display_path(c, opts.home.as_deref()));
            row.push(cwd.map_or(Value::Null, |c| json!(c)));
        }
        table.rows.push(row);
    }
    table.truncate(opts.limit);
    table
}

fn newest_codex_limit(sessions: &[Session]) -> Option<&CodexLimit> {
    sessions
        .iter()
        .filter_map(|s| s.codex_limit.as_ref())
        .max_by_key(|l| l.at)
}

fn add_codex_limit_summary(
    summary: &mut Vec<(String, Value)>,
    notes: &mut Vec<String>,
    lim: &CodexLimit,
) {
    let resets = lim.resets_at.map(rfc3339);
    let at = lim.at.map(rfc3339);
    summary.push((
        "codex_limit_used_percent".to_owned(),
        json!(lim.used_percent),
    ));
    summary.push((
        "codex_limit_window_minutes".to_owned(),
        lim.window_minutes.map_or(Value::Null, |m| json!(m)),
    ));
    summary.push((
        "codex_limit_resets_at".to_owned(),
        resets.as_deref().map_or(Value::Null, |s| json!(s)),
    ));
    summary.push((
        "codex_limit_at".to_owned(),
        at.as_deref().map_or(Value::Null, |s| json!(s)),
    ));
    let window = match lim.window_minutes {
        Some(m) if m > 0 && m % 1440 == 0 => format!("{}-day", m / 1440),
        Some(m) => format!("{m}-minute"),
        None => "current".to_owned(),
    };
    notes.push(format!(
        "codex limit: {}% of the {window} window used, resets {} (seen {})",
        lim.used_percent,
        resets.as_deref().unwrap_or("at an unknown time"),
        at.as_deref().unwrap_or("at an unknown time"),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_labels_and_branches_reject_unsafe_text() {
        assert_eq!(safe_label("claude-desktop"), "claude-desktop");
        assert_eq!(safe_label("secret value"), "(other)");
        assert_eq!(safe_label(""), "(other)");
        assert_eq!(safe_branch("ryan/live-sessions"), "ryan/live-sessions");
        assert_eq!(safe_branch("bad branch/name"), "(other)");
        assert_eq!(safe_branch("feat/(other)"), "(other)");
        assert_eq!(safe_branch(""), "(other)");
        assert_eq!(State::Live.name(), "live");
        assert_eq!(State::CutOff.name(), "cut off");
        assert_eq!(State::Unknown.name(), "unknown");
        assert_eq!(State::Idle.name(), "idle");
    }

    #[test]
    fn codex_limit_window_formatting() {
        for (mins, expected) in [
            (Some(10080), "7-day"),
            (Some(300), "300-minute"),
            (None, "current"),
        ] {
            let lim = CodexLimit {
                used_percent: 42.0,
                window_minutes: mins,
                resets_at: None,
                at: None,
            };
            let mut sum = Vec::new();
            let mut notes = Vec::new();
            add_codex_limit_summary(&mut sum, &mut notes, &lim);
            assert!(notes[0].contains(expected), "{}", notes[0]);
        }
    }

    #[test]
    fn list_jsonl_ts_and_helpers_handle_edges() {
        let dir = std::env::temp_dir().join(format!("bigsister-live-u-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("note.txt");
        std::fs::write(&note, "x").unwrap();

        let (mut found, mut warnings) = (Vec::new(), Vec::new());
        assert!(
            list_jsonl(
                &dir.join("missing"),
                SystemTime::UNIX_EPOCH,
                &mut found,
                &mut warnings
            )
            .is_empty()
        );
        assert!(warnings.is_empty());
        assert!(list_jsonl(&note, SystemTime::UNIX_EPOCH, &mut found, &mut warnings).is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(list_jsonl(&dir, SystemTime::UNIX_EPOCH, &mut found, &mut warnings).is_empty());
        assert!(found.is_empty());

        assert_eq!(
            ts_to_sys(Timestamp::from_second(-5).unwrap()),
            SystemTime::UNIX_EPOCH
        );
        let mut sessions = vec![Session::new(
            Agent::Claude,
            Path::new("s1.jsonl"),
            SystemTime::UNIX_EPOCH,
        )];
        annotate_claude_processes(&mut sessions, None, None, &mut warnings);
        assert_eq!(sessions[0].process.is_none(), cfg!(windows));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matches_jsonl_session_handles_subagents_stems_and_rollout_uuids() {
        let cases = [
            (LiveAgent::Claude, "/a/s1.jsonl", "s1", true),
            (LiveAgent::Claude, "/a/agent-s1.jsonl", "s1", true),
            (LiveAgent::Claude, "/a/other-s1.jsonl", "s1", false),
            (LiveAgent::Claude, "/a/s1.txt", "s1", false),
            (
                LiveAgent::Codex,
                "/a/rollout-2026-11-03T07-00-00-01a10000-0001.jsonl",
                "01a10000-0001",
                true,
            ),
            (
                LiveAgent::Codex,
                "/a/rollout-2026-11-03T07-00-00-01a10000-0001.jsonl",
                "rollout-2026-11-03T07-00-00-01a10000-0001",
                true,
            ),
            (
                LiveAgent::Codex,
                "/a/rollout-2026-11-03T07-00-00-01a10000-0001.jsonl",
                "0001",
                false,
            ),
            (LiveAgent::Antigravity, "/a/transcript.jsonl", "any", true),
        ];
        for (agent, p, id, ok) in cases {
            assert_eq!(matches_jsonl_session(agent, Path::new(p), id), ok, "{p}");
        }
    }

    #[test]
    fn resolve_live_roots_handles_defaults_missing_and_home_none() {
        use clap::Parser;
        let home = std::env::temp_dir().join(format!("bigsister-live-h-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let home_str = home.to_string_lossy().into_owned();

        let cli = Cli::parse_from(["bigsister", "live"]);
        assert!(resolve_live_roots(&cli, Some(&home_str), true, true).is_err());
        let (roots, skipped) = resolve_live_roots(&cli, Some(&home_str), false, true).unwrap();
        assert!(roots.is_empty());
        assert_eq!(skipped.len(), 4);
        let (_, skipped_str) = resolve_live_roots(&cli, Some(&home_str), false, false).unwrap();
        assert_eq!(skipped_str.len(), 2);
        let (roots_none, skipped_none) = resolve_live_roots(&cli, None, true, true).unwrap();
        assert!(roots_none.is_empty() && skipped_none.is_empty());

        let one = Cli::parse_from(["bigsister", "--agent", "claude", "live"]);
        assert!(resolve_live_roots(&one, Some(&home_str), true, true).is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn scan_live_preserves_multi_root_and_filtered_antigravity_children() {
        let dir = std::env::temp_dir().join(format!("bigsister-live-agm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (r1, r2) = (dir.join("r1"), dir.join("r2"));
        for rel in [
            "r1/p1/.system_generated/logs",
            "r1/p1/.system_generated/subagents",
            "r1/c1/.system_generated/logs",
            "r2/p2/.system_generated/logs",
        ] {
            std::fs::create_dir_all(dir.join(rel)).unwrap();
        }
        for rel in [
            "r1/p1/.system_generated/logs/transcript.jsonl",
            "r1/c1/.system_generated/logs/transcript.jsonl",
            "r2/p2/.system_generated/logs/transcript.jsonl",
        ] {
            std::fs::write(dir.join(rel), "{}\n").unwrap();
        }
        std::fs::write(
            r1.join("p1/.system_generated/subagents/c1.json"),
            r#"{"conversationId":"c1"}"#,
        )
        .unwrap();

        let roots = vec![(LiveAgent::Antigravity, r1), (LiveAgent::Antigravity, r2)];
        let now = SystemTime::now();
        let (all, _, _) = scan_live(&roots, SystemTime::UNIX_EPOCH, None, None, None, now);
        let c1 = all.iter().find(|s| s.id == "c1").expect("c1");
        assert_eq!(c1.parent.as_deref(), Some("p1"));
        let (one, stats, _) =
            scan_live(&roots, SystemTime::UNIX_EPOCH, Some("p1"), None, None, now);
        assert_eq!(
            (one.len(), one[0].id.as_str(), stats[0].files),
            (1, "p1", 1)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_live_records_unreadable_transcript_warning() {
        let dir = std::env::temp_dir().join(format!("bigsister-live-ur-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let file = proj.join("locked.jsonl");
        std::fs::write(&file, "{}\n").unwrap();

        #[cfg(windows)]
        let _lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file)
                .unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let roots = vec![(LiveAgent::Claude, dir.clone())];
        let (sessions, stats, warnings) = scan_live(
            &roots,
            SystemTime::UNIX_EPOCH,
            None,
            None,
            None,
            SystemTime::now(),
        );
        #[cfg(windows)]
        drop(_lock);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(sessions.is_empty());
        assert_eq!(stats[0].unreadable, 1);
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("cannot read transcript:"))
        );
    }
}
