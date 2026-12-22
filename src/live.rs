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
mod report;
pub mod stranded;
pub mod tail;

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde_json::Value;

use crate::cli::{AgentChoice, Cli};
use crate::report::{Meta, Opts, display_path, rfc3339};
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
    let sections = vec![report::build_live_section(
        &sessions, &warnings, now_sys, &opts,
    )];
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
        by_block: cli.by_block,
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

#[cfg(test)]
mod tests;
