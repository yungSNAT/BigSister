//! BigSister: where a coding agent's tokens and checks go, from its own transcripts.

pub mod antigravity;
pub mod cli;
pub mod cline;
pub mod copilot_app;
pub mod copilot_cli;
pub mod copilot_vscode;
pub mod cursor;
pub mod detectors;
pub mod diff;
pub mod gemini;
pub mod hermes;
pub mod live;
pub mod openclaw;
pub mod opencode;
pub mod otlp;
pub mod pi;
pub mod prices;
pub mod programs;
pub mod ranked;
pub mod report;
pub mod sample;
pub mod scan;
pub mod shell;
pub(crate) mod sqlite_snapshot;
pub mod statusline;
pub mod time;
pub mod watch;

use std::path::PathBuf;

use cli::{AgentChoice, Cli};
use report::{Meta, Opts};
use scan::Agent;

/// Runs the chosen detectors and returns the rendered report, the exit code and a message for
/// each reason the gate failed: 4 when `--min-files` is not met, which outranks the `--fail-on`
/// thresholds, else 3 when a section exceeds its threshold, else 0.
///
/// # Errors
/// Returns a message when `--since` is invalid, no transcript folder can be read, or `--fail-on`
/// names a section the report lacks, or it or `--min-files` goes with `diff` or `completions`.
pub fn run(cli: &Cli) -> Result<(String, u8, Vec<String>), String> {
    if let Some(done) = run_non_detector(cli)? {
        return Ok(done);
    }
    if cli.command == cli::Command::Handoff && (cli.paths || cli.by_branch || cli.by_folder) {
        return Err(
            "handoff omits paths, branches and folders; drop --paths, --by-branch and --by-folder"
                .to_owned(),
        );
    }
    let since = window_start(cli)?;
    let home = std::env::home_dir().map(|h| report::display_path(&h.display().to_string(), None));
    let prices = std::rc::Rc::new(read_prices(cli, home.as_deref())?);
    let mut dets = detectors::build(
        cli.command.clone(),
        &std::rc::Rc::new(programs::Programs::from_env()),
        &prices,
    );
    let (stats, skipped) = read_transcripts(cli, home.as_deref(), since, &prices, &mut dets)?;
    let opts = Opts {
        limit: cli.limit,
        paths: cli.paths,
        by_branch: cli.by_branch,
        by_day: cli.by_day,
        by_block: cli.by_block,
        by_folder: cli.by_folder,
        home: home.clone(),
        usd_per_mtok: cli.usd_per_mtok,
        prices_source: prices.source(),
    };
    let (mut sections, gate) = build_sections(cli, &prices, &dets, &stats, &opts);
    if matches!(cli.command, cli::Command::All | cli::Command::Handoff) {
        sections.insert(0, ranked_section(cli, &prices, &dets, &opts));
    }
    let meta = Meta {
        since: since.unwrap_or(jiff::Timestamp::MAX),
        roots: &stats,
        skipped_roots: &skipped,
        home: home.as_deref(),
        records_scanned: stats.iter().any(|r| r.files_with_records > 0),
    };
    let (code, lines) = verdict(cli, &stats, breaches(cli, &sections, &gate)?);
    Ok((render_report(cli, &meta, &sections), code, lines))
}

fn run_non_detector(cli: &Cli) -> Result<Option<(String, u8, Vec<String>)>, String> {
    match &cli.command {
        cli::Command::Completions { shell } => {
            reject_gate(cli)?;
            Ok(Some((completions(*shell), 0, Vec::new())))
        }
        cli::Command::Diff {
            before,
            after,
            fail_on_delta,
        } => {
            reject_gate(cli)?;
            diff::run(cli, before, after, fail_on_delta).map(Some)
        }
        cli::Command::Baseline {
            action: cli::BaselineAction::Save { out, label },
        } => {
            reject_gate(cli)?;
            diff::save_baseline(cli, out, label.as_deref()).map(|s| Some((s, 0, Vec::new())))
        }
        cli::Command::Live {
            session,
            claude_sessions_root,
        } => live::run_live(cli, session.as_deref(), claude_sessions_root.as_deref()).map(Some),
        cli::Command::Stranded {
            roots,
            days,
            claude_sessions_root,
        } => live::run_stranded(cli, roots, *days, claude_sessions_root.as_deref()).map(Some),
        cli::Command::Statusline => statusline::run(cli).map(Some),
        _ => Ok(None),
    }
}

/// The exit code and its messages: 4 when fewer files than `--min-files` hold a record in the
/// window, since a count over too little evidence means nothing, else 3 on any breach, else 0.
pub(crate) fn verdict(
    cli: &Cli,
    stats: &[scan::RootStats],
    breaches: Vec<String>,
) -> (u8, Vec<String>) {
    let files: u64 = stats.iter().map(|r| r.files_with_records).sum();
    match cli.min_files {
        Some(min) if files < min => (
            4,
            vec![format!(
                "too few transcript files hold a record in the window: {files}, fewer than the {min} --min-files requires"
            )],
        ),
        _ if !breaches.is_empty() => (3, breaches),
        _ => (0, Vec::new()),
    }
}

fn reject_gate(cli: &Cli) -> Result<(), String> {
    let given: Vec<&str> = [
        ("--fail-on", !cli.fail_on.is_empty()),
        ("--min-files", cli.min_files.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, present)| present.then_some(name))
    .collect();
    if given.is_empty() {
        return Ok(());
    }
    let verb = if given.len() == 1 { "does" } else { "do" };
    Err(format!(
        "{} {verb} not apply to diff or completions",
        given.join(" and ")
    ))
}

/// The `--fail-on` thresholds exceeded. Detectors may supply a deduplicated gate count (e.g.
/// unique problem runs in `pipes`); otherwise sections count table rows, including `--limit` omitted.
pub(crate) fn breaches(
    cli: &Cli,
    sections: &[report::Section],
    gate: &[(&'static str, usize)],
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (name, max) in &cli.fail_on {
        let section = sections
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("--fail-on: no section named {name} in this report"))?;
        let found = section_findings(section, gate);
        if found > *max {
            out.push(format!("{name} has {found} findings, more than {max}"));
        }
    }
    Ok(out)
}

/// How `--fail-on` counts `section`: `pipes` counts deduplicated problem runs supplied via
/// `gate`; other sections count table rows including omitted.
fn section_findings(section: &report::Section, gate: &[(&'static str, usize)]) -> usize {
    if let Some((_, count)) = gate.iter().find(|(name, _)| *name == section.name) {
        return *count;
    }
    section
        .tables
        .iter()
        .map(|t| t.rows.len() + t.omitted)
        .sum()
}

fn build_sections(
    cli: &Cli,
    prices: &prices::Prices,
    dets: &[Box<dyn scan::Detector>],
    stats: &[scan::RootStats],
    opts: &Opts,
) -> (Vec<report::Section>, Vec<(&'static str, usize)>) {
    let scanned: Vec<Agent> = stats.iter().map(|s| s.agent).collect();
    let mut gate = Vec::new();
    let sections = dets
        .iter()
        .map(|d| {
            let mut s = d.section(opts);
            if let Some(count) = d.gate_findings() {
                gate.push((s.name, count));
            }
            price(cli, prices, &mut s);
            if !d.agents().iter().any(|a| scanned.contains(a)) {
                let names: Vec<&str> = d.agents().iter().map(|a| a.name()).collect();
                s.notes.insert(
                    0,
                    format!(
                        "Reads {} transcripts only, and none were scanned.",
                        names.join(" and ")
                    ),
                );
            }
            s
        })
        .collect();
    (sections, gate)
}

/// The ranked figures, which sum every row of their sections, not the rows --limit keeps.
fn ranked_section(
    cli: &Cli,
    prices: &prices::Prices,
    dets: &[Box<dyn scan::Detector>],
    opts: &Opts,
) -> report::Section {
    let whole = Opts {
        limit: usize::MAX,
        ..opts.clone()
    };
    let priced: Vec<_> = dets
        .iter()
        .map(|d| {
            let mut s = d.section(&whole);
            price(cli, prices, &mut s);
            s
        })
        .collect();
    let mut ranked = ranked::section(&priced, opts);
    // The basis every priced section names.
    ranked.summary.extend(
        priced
            .iter()
            .flat_map(|s| &s.summary)
            .find(|(k, _)| k == "usd_basis")
            .cloned(),
    );
    ranked
}

pub(crate) fn render_report(cli: &Cli, meta: &Meta<'_>, sections: &[report::Section]) -> String {
    if cli.share || cli.command == cli::Command::Handoff {
        let (roots, safe_sections) = report::share::sanitise(meta, sections);
        let safe_meta = Meta {
            since: meta.since,
            roots: &roots,
            skipped_roots: &[],
            home: None,
            records_scanned: meta.records_scanned,
        };
        if cli.command == cli::Command::Handoff && !cli.json && !cli.csv && !cli.html {
            return report::share::handoff_markdown(&safe_meta, &safe_sections);
        }
        return render_format(cli, &safe_meta, &safe_sections);
    }
    render_format(cli, meta, sections)
}

fn render_format(cli: &Cli, meta: &Meta<'_>, sections: &[report::Section]) -> String {
    if cli.json {
        report::json(meta, sections)
    } else if cli.csv {
        report::csv(sections)
    } else if cli.markdown {
        report::markdown(meta, sections)
    } else if cli.html {
        report::html(meta, sections)
    } else {
        report::text(meta, sections)
    }
}

fn completions(shell: clap_complete::Shell) -> String {
    let mut script = Vec::new();
    clap_complete::generate(
        shell,
        &mut <Cli as clap::CommandFactory>::command(),
        "bigsister",
        &mut script,
    );
    String::from_utf8_lossy(&script).into_owned()
}

/// Where the window starts: `--since`, or the sample's own start with `--sample`.
pub(crate) fn window_start(cli: &Cli) -> Result<Option<jiff::Timestamp>, String> {
    let when = if cli.sample {
        sample::SINCE
    } else {
        &cli.since
    };
    time::parse_since(when, jiff::Timestamp::now())
}

/// Scans the transcripts the chosen detectors read: the sample's with `--sample`, else
/// those in the transcript folders, with notes on default folders that are missing.
fn read_transcripts(
    cli: &Cli,
    home: Option<&str>,
    since: Option<jiff::Timestamp>,
    prices: &prices::Prices,
    dets: &mut [Box<dyn scan::Detector>],
) -> Result<(Vec<scan::RootStats>, Vec<String>), String> {
    let read: Vec<Agent> = dets.iter().flat_map(|d| d.agents()).copied().collect();
    if cli.sample {
        let files: Vec<scan::Memory> = sample::FILES
            .iter()
            .filter(|f| read.contains(&f.agent) && allows_agent(cli, f.agent))
            .copied()
            .collect();
        return Ok((
            scan::scan_memory(&files, sample::ROOT, since, prices, dets),
            Vec::new(),
        ));
    }
    if cli.agent == AgentChoice::Otlp && cli.otlp_root.is_empty() {
        return Err("--agent otlp reads only the folder --otlp-root gives".to_owned());
    }
    let (roots, skipped) = resolve_roots(cli, &read, home)?;
    Ok((scan::scan(&roots, since, prices, dets), skipped))
}

/// The prices of the price file `--prices` names; the bundled prices with
/// `--usd-per-mtok`; else those `--prices-update` fetches or an earlier fetch kept, or the
/// bundled prices, with a warning on standard error for each problem met.
pub(crate) fn read_prices(cli: &Cli, home: Option<&str>) -> Result<prices::Prices, String> {
    if let Some(path) = &cli.prices {
        let shown = report::display_path(&path.display().to_string(), home);
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read price file {shown}: {e}"))?;
        return prices::Prices::from_file(&text, &shown);
    }
    if cli.usd_per_mtok.is_some() {
        return Ok(prices::Prices::bundled());
    }
    let (prices, warnings) = prices::update::current(
        prices::update::cache_dir().as_deref(),
        cli.prices_update.then_some(prices::update::curl),
        prices::update::usable_days,
        home,
    );
    for warning in warnings {
        eprintln!("bigsister: {}", printable(&warning));
    }
    Ok(prices)
}

/// The most characters of a warning printed.
const WARNING_CHARS: usize = 300;

/// `warning`, which can quote a fetched file, as printed: each control character, and
/// each character that reorders or hides text (bidirectional marks, embeddings,
/// overrides and isolates, zero-width and invisible characters, line and paragraph
/// separators, the deprecated format characters, the byte order mark), as `?`, and at most
/// [`WARNING_CHARS`] characters, then `...`.
pub(crate) fn printable(warning: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    let mut shown: String = warning
        .chars()
        .take(WARNING_CHARS)
        .map(|c| if hidden(c) { '?' } else { c })
        .collect();
    if warning.chars().nth(WARNING_CHARS).is_some() {
        shown.push_str("...");
    }
    shown
}

/// Prices a section at `--usd-per-mtok`'s one rate, or names the prices in use in its note.
pub(crate) fn price(cli: &Cli, prices: &prices::Prices, s: &mut report::Section) {
    let basis = if let Some(usd) = cli.usd_per_mtok {
        report::price(s, usd);
        "usd_per_mtok"
    } else {
        let named = prices.note();
        for note in s.notes.iter_mut().filter(|n| *n == prices::NOTE) {
            note.clone_from(&named);
        }
        prices.basis()
    };
    let dollars = |c: &str| c.ends_with("_usd_est");
    if s.summary.iter().any(|(k, _)| dollars(k))
        || s.tables
            .iter()
            .any(|t| t.columns.iter().any(|c| dollars(c)))
    {
        s.summary
            .push(("usd_basis".to_owned(), serde_json::json!(basis)));
    }
}

type Roots = (Vec<(Agent, PathBuf)>, Vec<String>);

/// Whether `--agent` allows `agent`.
pub(crate) fn allows_agent(cli: &Cli, agent: Agent) -> bool {
    match cli.agent {
        AgentChoice::All => true,
        AgentChoice::Claude => agent == Agent::Claude,
        AgentChoice::Codex => agent == Agent::Codex,
        AgentChoice::Pi => agent == Agent::Pi,
        AgentChoice::Opencode => agent == Agent::OpenCode,
        AgentChoice::Gemini => agent == Agent::Gemini,
        AgentChoice::Qwen => agent == Agent::Qwen,
        AgentChoice::Antigravity => {
            matches!(agent, Agent::Antigravity | Agent::AntigravityCli)
        }
        AgentChoice::AntigravityDesktop => agent == Agent::Antigravity,
        AgentChoice::AntigravityCli => agent == Agent::AntigravityCli,
        AgentChoice::Cline => agent == Agent::Cline,
        AgentChoice::Cursor => agent == Agent::Cursor,
        AgentChoice::CopilotCli => agent == Agent::CopilotCli,
        AgentChoice::CopilotVscode => agent == Agent::CopilotVscode,
        AgentChoice::CopilotApp => agent == Agent::CopilotApp,
        AgentChoice::Hermes => agent == Agent::Hermes,
        AgentChoice::Openclaw => agent == Agent::OpenClaw,
        AgentChoice::Otlp => agent == Agent::Otlp,
    }
}

/// The single agent `--agent` names, or `None` for multi-source choices (`All`, `Antigravity`).
pub(crate) fn single_agent(cli: &Cli) -> Option<Agent> {
    match cli.agent {
        AgentChoice::All | AgentChoice::Antigravity => None,
        AgentChoice::Claude => Some(Agent::Claude),
        AgentChoice::Codex => Some(Agent::Codex),
        AgentChoice::Pi => Some(Agent::Pi),
        AgentChoice::Opencode => Some(Agent::OpenCode),
        AgentChoice::Gemini => Some(Agent::Gemini),
        AgentChoice::Qwen => Some(Agent::Qwen),
        AgentChoice::AntigravityDesktop => Some(Agent::Antigravity),
        AgentChoice::AntigravityCli => Some(Agent::AntigravityCli),
        AgentChoice::Cline => Some(Agent::Cline),
        AgentChoice::Cursor => Some(Agent::Cursor),
        AgentChoice::CopilotCli => Some(Agent::CopilotCli),
        AgentChoice::CopilotVscode => Some(Agent::CopilotVscode),
        AgentChoice::CopilotApp => Some(Agent::CopilotApp),
        AgentChoice::Hermes => Some(Agent::Hermes),
        AgentChoice::Openclaw => Some(Agent::OpenClaw),
        AgentChoice::Otlp => Some(Agent::Otlp),
    }
}

/// Each agent, the folders its option gives and its usual folder under the home folder.
fn candidates(cli: &Cli) -> [(Agent, &[PathBuf], &'static str); 16] {
    [
        (Agent::Claude, &cli.claude_root, ".claude/projects"),
        (Agent::Codex, &cli.codex_root, ".codex/sessions"),
        (Agent::Pi, &cli.pi_root, ".pi/agent/sessions"),
        (Agent::OpenCode, &cli.opencode_root, ".local/share/opencode"),
        (Agent::Gemini, &cli.gemini_root, ".gemini/tmp"),
        (Agent::Qwen, &cli.qwen_root, ".qwen/projects"),
        (
            Agent::Antigravity,
            &cli.antigravity_root,
            ".gemini/antigravity/brain",
        ),
        (
            Agent::AntigravityCli,
            &cli.antigravity_cli_root,
            ".gemini/antigravity-cli/brain",
        ),
        (Agent::Cline, &cli.cline_root, ".cline/data/sessions"),
        (Agent::Cursor, &cli.cursor_root, ".cursor/projects"),
        (
            Agent::CopilotCli,
            &cli.copilot_cli_root,
            ".copilot/session-state",
        ),
        (
            Agent::CopilotVscode,
            &cli.copilot_vscode_root,
            ".config/Code/User/workspaceStorage",
        ),
        (Agent::CopilotApp, &cli.copilot_app_root, ".copilot/app"),
        (
            Agent::Hermes,
            &cli.hermes_root,
            if cfg!(windows) {
                "AppData/Local/hermes"
            } else {
                ".hermes"
            },
        ),
        (Agent::OpenClaw, &cli.openclaw_root, ".openclaw"),
        (Agent::Otlp, &cli.otlp_root, ""),
    ]
}

/// The transcript folders to scan for agents that `--agent` allows and the chosen
/// detectors read, and notes on default folders that are missing.
pub(crate) fn resolve_roots(
    cli: &Cli,
    read: &[Agent],
    home: Option<&str>,
) -> Result<Roots, String> {
    let wanted = |a: Agent| read.contains(&a) && allows_agent(cli, a);
    let mut roots = Vec::new();
    let mut skipped = Vec::new();
    for (agent, explicit, default) in candidates(cli) {
        if !wanted(agent) {
            continue;
        }
        let given = !explicit.is_empty();
        if !given && matches!(agent, Agent::Cline | Agent::Hermes) {
            add_defaults(agent, default, home, cli, &mut roots, &mut skipped)?;
            continue;
        }
        let paths = if given {
            explicit.to_vec()
        } else if agent == Agent::Otlp {
            // OTLP files have no usual folder: they are read only from one given.
            continue;
        } else {
            vec![PathBuf::from(home.ok_or("cannot find the home folder")?).join(default)]
        };
        for path in paths {
            let Some(problem) = folder_problem(&path) else {
                roots.push((agent, path));
                continue;
            };
            let shown = report::display_path(&path.display().to_string(), home);
            let message = format!("{} transcript folder {problem}: {shown}", agent.name());
            if given || !matches!(cli.agent, AgentChoice::All | AgentChoice::Antigravity) {
                return Err(message);
            }
            skipped.push(message);
        }
    }
    if wanted(Agent::Codex)
        && cli.codex_root.is_empty()
        && let Some(h) = home
    {
        add_codex_archive(h, &mut roots, &mut skipped);
    }
    overlap(&roots, home)?;
    // With no folder tried, as for `hooks --agent codex`, each section notes that
    // none of its transcripts were scanned.
    if roots.is_empty() && !skipped.is_empty() {
        return Err(format!(
            "{}. To see a report on sample transcripts, run: bigsister all --sample",
            skipped.join("; ")
        ));
    }
    Ok((roots, skipped))
}

/// Refuses 2 folders of one agent when one is the other or inside it, as their
/// transcripts would count twice.
fn overlap(roots: &[(Agent, PathBuf)], home: Option<&str>) -> Result<(), String> {
    // Compared as the file system resolves them, so `a/../a` or a link is the folder itself.
    let real: Vec<PathBuf> = roots
        .iter()
        .map(|(_, path)| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        .collect();
    for (i, (agent, a)) in roots.iter().enumerate() {
        for (j, (other, b)) in roots.iter().enumerate().skip(i + 1) {
            if agent == other && (real[i].starts_with(&real[j]) || real[j].starts_with(&real[i])) {
                let shown = |p: &PathBuf| report::display_path(&p.display().to_string(), home);
                return Err(format!(
                    "{} transcript folders overlap: {} and {}",
                    agent.name(),
                    shown(a),
                    shown(b)
                ));
            }
        }
    }
    Ok(())
}

/// Why a transcript folder cannot be scanned, if it cannot.
pub(crate) fn folder_problem(path: &std::path::Path) -> Option<&'static str> {
    if !path.is_dir() {
        Some("not found")
    } else if std::fs::read_dir(path).is_err() {
        Some("unreadable")
    } else {
        None
    }
}

/// Codex moves older sessions out of `sessions` into `archived_sessions` and
/// `session-cleanup-archive`, so the default reads all three. Missing archive
/// folders are normal and need no note.
fn add_codex_archive(home: &str, roots: &mut Vec<(Agent, PathBuf)>, skipped: &mut Vec<String>) {
    for rel in [".codex/archived_sessions", ".codex/session-cleanup-archive"] {
        let path = PathBuf::from(home).join(rel);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                if std::fs::read_dir(&path).is_ok() {
                    roots.push((Agent::Codex, path));
                } else {
                    let shown = report::display_path(&path.display().to_string(), Some(home));
                    skipped.push(format!("codex transcript folder unreadable: {shown}"));
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                let shown = report::display_path(&path.display().to_string(), Some(home));
                skipped.push(format!("codex transcript folder unreadable: {shown}"));
            }
        }
    }
}

/// Missing alternatives need no note when a default folder is readable.
fn add_defaults(
    agent: Agent,
    default: &str,
    home: Option<&str>,
    cli: &Cli,
    roots: &mut Vec<(Agent, PathBuf)>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let all_agents = cli.agent == AgentChoice::All;
    let home = home.ok_or("cannot find the home folder")?;
    let mut paths = vec![PathBuf::from(home).join(default)];
    if agent == Agent::Cline {
        paths.push(PathBuf::from(home).join(".cline/data/tasks"));
        paths.push(vscode_cline_tasks_root(home));
    } else {
        paths.push(PathBuf::from(home).join(".reformed-agent"));
        // Reformed Agent's earlier home, which an upgrade in place keeps using.
        paths.push(PathBuf::from(home).join(".hermes-agent-ultra"));
    }
    let mut found = false;
    let mut unreadable = Vec::new();
    let mut first_missing = None;
    for path in paths {
        match folder_problem(&path) {
            None => {
                add_default(agent, path, home, roots, skipped);
                found = true;
            }
            Some(problem) => {
                let shown = report::display_path(&path.display().to_string(), Some(home));
                let msg = format!("{} transcript folder {problem}: {shown}", agent.name());
                if problem == "unreadable" {
                    unreadable.push(msg);
                } else if first_missing.is_none() {
                    first_missing = Some(msg);
                }
            }
        }
    }
    if !found
        && !all_agents
        && let Some(msg) = unreadable.first().or(first_missing.as_ref())
    {
        return Err(msg.clone());
    }
    if !unreadable.is_empty() {
        skipped.extend(unreadable);
    } else if !found && let Some(msg) = first_missing {
        skipped.push(msg);
    }
    Ok(())
}

/// Adds a default folder that is there. One that links to a folder already added is left
/// out, and of 2 where one is inside the other, only the outer is read, with a note.
fn add_default(
    agent: Agent,
    path: PathBuf,
    home: &str,
    roots: &mut Vec<(Agent, PathBuf)>,
    skipped: &mut Vec<String>,
) {
    let real = |p: &PathBuf| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
    let shown = |p: &PathBuf| report::display_path(&p.display().to_string(), Some(home));
    let mut inside = |inner: &PathBuf, outer: &PathBuf| {
        skipped.push(format!(
            "{} transcript folder {} is inside {} and is not read separately",
            agent.name(),
            shown(inner),
            shown(outer)
        ));
    };
    let new = real(&path);
    let added = roots.iter().filter(|(a, _)| *a == agent);
    for (_, outer) in added {
        let other = real(outer);
        if new.starts_with(&other) {
            if new != other {
                inside(&path, outer);
            }
            return;
        }
    }
    roots.retain(|(a, inner)| {
        let keep = *a != agent || !real(inner).starts_with(&new);
        if !keep {
            inside(inner, &path);
        }
        keep
    });
    roots.push((agent, path));
}

fn vscode_cline_tasks_root(home: &str) -> PathBuf {
    vscode_config_base(home).join("Code/User/globalStorage/saoudrizwan.claude-dev/tasks")
}

#[cfg(windows)]
fn vscode_config_base(home: &str) -> PathBuf {
    config_root(
        std::env::var_os("APPDATA").as_deref(),
        home,
        "AppData/Roaming",
    )
}

#[cfg(target_os = "macos")]
fn vscode_config_base(home: &str) -> PathBuf {
    PathBuf::from(home).join("Library/Application Support")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn vscode_config_base(home: &str) -> PathBuf {
    config_root(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        home,
        ".config",
    )
}

#[cfg(not(target_os = "macos"))]
fn config_root(env_val: Option<&std::ffi::OsStr>, home: &str, fallback: &str) -> PathBuf {
    env_val
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(|| PathBuf::from(home).join(fallback))
}

#[cfg(test)]
mod codex_archive_tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigsister-codex-archive-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_codex_archive_handles_absent_file_and_valid_dirs() {
        let dir = scratch_dir("absent-valid");
        let home = dir.to_str().unwrap();
        let mut roots = Vec::new();
        let mut skipped = Vec::new();
        // Absent archive directories stay silent.
        add_codex_archive(home, &mut roots, &mut skipped);
        assert!(roots.is_empty());
        assert!(skipped.is_empty());

        // Non-directory entry at archive path is ignored silently; real dir is discovered.
        std::fs::create_dir_all(dir.join(".codex/session-cleanup-archive")).unwrap();
        std::fs::write(dir.join(".codex/archived_sessions"), b"not-a-dir").unwrap();
        add_codex_archive(home, &mut roots, &mut skipped);
        assert_eq!(roots.len(), 1);
        assert!(roots[0].1.ends_with("session-cleanup-archive"));
        assert!(skipped.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn of_default_folders_inside_one_another_only_the_outer_is_read() {
        let dir = scratch_dir("nested-defaults");
        // As a run gives it, with forward slashes on Windows too.
        let home = &report::display_path(dir.to_str().unwrap(), None);
        let [outer, inner, apart] = ["a", "a/b", "ab"].map(|rel| dir.join(rel));
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::create_dir_all(&apart).unwrap();
        let other = (Agent::Cline, inner.clone());
        let read = |paths: &[&PathBuf]| {
            let (mut roots, mut skipped) = (vec![other.clone()], Vec::new());
            for path in paths {
                add_default(
                    Agent::Hermes,
                    (*path).clone(),
                    home,
                    &mut roots,
                    &mut skipped,
                );
            }
            // Another agent's folder stays, wherever it is.
            assert_eq!(roots.remove(0), other);
            let roots: Vec<PathBuf> = roots.into_iter().map(|(_, path)| path).collect();
            (roots, skipped)
        };
        let note = "hermes transcript folder ~/a/b is inside ~/a and is not read separately";
        let noted = || vec![note.to_owned()];
        assert_eq!(read(&[&outer, &inner]), (vec![outer.clone()], noted()));
        assert_eq!(read(&[&inner, &outer]), (vec![outer.clone()], noted()));
        assert_eq!(read(&[&outer, &outer]), (vec![outer.clone()], Vec::new()));
        assert_eq!(read(&[&outer, &apart]), (vec![outer, apart], Vec::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn add_codex_archive_reports_unreadable_directory_and_metadata_errors() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir("unreadable");
        let home = dir.to_str().unwrap();
        let archive = dir.join(".codex/session-cleanup-archive");
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o000)).unwrap();
        let archive_denied = std::fs::read_dir(&archive).is_err();

        let mut roots = Vec::new();
        let mut skipped = Vec::new();
        add_codex_archive(home, &mut roots, &mut skipped);
        std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(skipped.len(), usize::from(archive_denied));
        assert_eq!(roots.len(), usize::from(!archive_denied));

        // Unsearchable parent triggers metadata PermissionDenied (non-NotFound Err branch).
        let codex_dir = dir.join(".codex");
        std::fs::set_permissions(&codex_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let parent_denied = std::fs::metadata(&archive).is_err();
        let mut roots2 = Vec::new();
        let mut skipped2 = Vec::new();
        add_codex_archive(home, &mut roots2, &mut skipped2);
        std::fs::set_permissions(&codex_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(skipped2.len(), if parent_denied { 2 } else { 0 });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_agent_maps_all_choices_and_returns_none_for_multi_source() {
        let cases = [
            (AgentChoice::All, None),
            (AgentChoice::Antigravity, None),
            (AgentChoice::Claude, Some(Agent::Claude)),
            (AgentChoice::Codex, Some(Agent::Codex)),
            (AgentChoice::Pi, Some(Agent::Pi)),
            (AgentChoice::Opencode, Some(Agent::OpenCode)),
            (AgentChoice::Gemini, Some(Agent::Gemini)),
            (AgentChoice::Qwen, Some(Agent::Qwen)),
            (AgentChoice::AntigravityDesktop, Some(Agent::Antigravity)),
            (AgentChoice::AntigravityCli, Some(Agent::AntigravityCli)),
            (AgentChoice::Cline, Some(Agent::Cline)),
            (AgentChoice::Cursor, Some(Agent::Cursor)),
            (AgentChoice::CopilotCli, Some(Agent::CopilotCli)),
            (AgentChoice::CopilotVscode, Some(Agent::CopilotVscode)),
            (AgentChoice::CopilotApp, Some(Agent::CopilotApp)),
            (AgentChoice::Hermes, Some(Agent::Hermes)),
            (AgentChoice::Openclaw, Some(Agent::OpenClaw)),
            (AgentChoice::Otlp, Some(Agent::Otlp)),
        ];
        for (choice, expected) in cases {
            let mut cli: Cli = clap::Parser::parse_from(["bigsister", "all"]);
            cli.agent = choice;
            assert_eq!(single_agent(&cli), expected);
        }
    }
}
