//! Command-line interface.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::parser::ValueSource;
use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};

/// Find where your coding agent's tokens go, from its own transcripts.
///
/// Reads Claude Code, Codex, pi, OpenCode, Gemini CLI, Qwen Code, Antigravity, Cline, Cursor
/// and GitHub Copilot transcripts, Hermes Agent, Reformed Agent and OpenClaw session stores,
/// and OTLP/JSON trace files of GenAI spans, on this machine and prints names, counts and sizes. Never prints message text, tool inputs or tool outputs.
#[derive(Parser, Debug)]
#[command(name = "bigsister", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Read the sample transcripts built into bigsister instead of this machine's, from 2026-11-01
    #[arg(
        long,
        global = true,
        conflicts_with_all = [
            "since",
            "claude_root",
            "codex_root",
            "pi_root",
            "opencode_root",
            "gemini_root",
            "qwen_root",
            "antigravity_root",
            "antigravity_cli_root",
            "cline_root",
            "cursor_root",
            "copilot_cli_root",
            "copilot_vscode_root",
            "copilot_app_root",
            "hermes_root",
            "openclaw_root",
            "otlp_root",
        ]
    )]
    pub sample: bool,

    /// Count records at or after this time: 7d, 24h, YYYY-MM-DD (local midnight) or an RFC 3339 time
    #[arg(long, global = true, default_value = "7d", value_name = "WHEN")]
    pub since: String,

    /// Which agent's transcripts to read
    #[arg(long, global = true, value_enum, default_value_t = AgentChoice::All)]
    pub agent: AgentChoice,

    /// Claude Code transcript folder, repeatable [default: ~/.claude/projects]
    #[arg(long, global = true, value_name = "DIR")]
    pub claude_root: Vec<PathBuf>,

    /// Codex transcript folder, repeatable [default: ~/.codex/sessions, ~/.codex/archived_sessions and ~/.codex/session-cleanup-archive]
    #[arg(long, global = true, value_name = "DIR")]
    pub codex_root: Vec<PathBuf>,

    /// pi session folder, repeatable [default: ~/.pi/agent/sessions]
    #[arg(long, global = true, value_name = "DIR")]
    pub pi_root: Vec<PathBuf>,

    /// OpenCode data folder, holding opencode.db, repeatable [default: ~/.local/share/opencode]
    #[arg(long, global = true, value_name = "DIR")]
    pub opencode_root: Vec<PathBuf>,

    /// Gemini CLI session folder, repeatable [default: ~/.gemini/tmp]
    #[arg(long, global = true, value_name = "DIR")]
    pub gemini_root: Vec<PathBuf>,

    /// Qwen Code session folder, repeatable [default: ~/.qwen/projects]
    #[arg(long, global = true, value_name = "DIR")]
    pub qwen_root: Vec<PathBuf>,

    /// Antigravity desktop conversation folder, repeatable [default: ~/.gemini/antigravity/brain]
    #[arg(long, global = true, value_name = "DIR")]
    pub antigravity_root: Vec<PathBuf>,

    /// Antigravity CLI conversation folder, repeatable [default: ~/.gemini/antigravity-cli/brain]
    #[arg(long, global = true, value_name = "DIR")]
    pub antigravity_cli_root: Vec<PathBuf>,
    /// Cline transcript folder, repeatable [default: ~/.cline/data/sessions, ~/.cline/data/tasks, VS Code tasks]
    #[arg(long, global = true, value_name = "DIR")]
    pub cline_root: Vec<PathBuf>,
    /// Cursor project transcript folder, repeatable [default: ~/.cursor/projects]
    #[arg(long, global = true, value_name = "DIR")]
    pub cursor_root: Vec<PathBuf>,
    /// Copilot CLI session folder, repeatable [default: ~/.copilot/session-state]
    #[arg(long, global = true, value_name = "DIR")]
    pub copilot_cli_root: Vec<PathBuf>,
    /// Copilot VS Code workspaceStorage / chatSessions folder, repeatable [default: ~/.config/Code/User/workspaceStorage]
    #[arg(long, global = true, value_name = "DIR")]
    pub copilot_vscode_root: Vec<PathBuf>,
    /// Copilot App SQLite session folder, repeatable [default: ~/.copilot/app]
    #[arg(long, global = true, value_name = "DIR")]
    pub copilot_app_root: Vec<PathBuf>,
    /// Hermes Agent or Reformed Agent home holding state.db or sessions.db, there or in profiles/*, repeatable. Overrides every default [default: ~/.reformed-agent, ~/.hermes-agent-ultra and ~/.hermes (~/AppData/Local/hermes on Windows)]
    #[arg(long, global = true, value_name = "DIR")]
    pub hermes_root: Vec<PathBuf>,
    /// OpenClaw state folder holding agents/*/agent/openclaw-agent.sqlite, repeatable [default: ~/.openclaw]
    #[arg(long, global = true, value_name = "DIR")]
    pub openclaw_root: Vec<PathBuf>,
    /// Folder of OTLP/JSON trace files holding GenAI spans (*.json, *.jsonl, *.jsonl.zst), repeatable; read only when given. A session also read from transcripts counts twice
    #[arg(long, global = true, value_name = "DIR")]
    pub otlp_root: Vec<PathBuf>,

    /// Print one JSON object instead of tables
    #[arg(long, global = true)]
    pub json: bool,

    /// Print the values --json prints for the detectors as one CSV table, a value a record
    #[arg(long, global = true, conflicts_with = "json")]
    pub csv: bool,

    /// Print the report as Markdown, a heading a section and a table for each table, to paste into a pull request or an issue
    #[arg(long, global = true, conflicts_with_all = ["json", "csv"])]
    pub markdown: bool,

    /// Print the report as one self-contained HTML page holding the tables --markdown prints and an SVG bar chart of the ranked section, with no script and nothing fetched, to save as a file
    #[arg(long, global = true, conflicts_with_all = ["json", "csv", "markdown"])]
    pub html: bool,

    /// Emit an allowlisted PII-free summary (counts, percentages and totals only; omits paths, roots, branches, folders, session ids, tool, MCP, skill and hook names, model ids and notes)
    #[arg(
        long,
        global = true,
        conflicts_with_all = ["paths", "by_branch", "by_folder"]
    )]
    pub share: bool,

    /// Exit with 3 when a report section has more than COUNT findings (`pipes` counts unguarded, exit-masked and unmentioned problem runs; `contested` counts contested files; `stranded` counts unattended dirty, unpushed or push-status-unknown work trees; other sections count their table rows, whether or not --limit prints them); SECTION=COUNT, repeatable
    #[arg(long, global = true, value_name = "SECTION=COUNT", value_parser = parse_fail_on)]
    pub fail_on: Vec<(String, usize)>,

    /// Exit with 4 when fewer than N transcript files (an OpenCode session counting as one) hold a record in the window, as files_with_records counts them, summed over every transcript folder the command scans, so one tool's records can meet it for all; 0 sets no minimum; this outranks --fail-on, whose counts mean nothing on too little evidence
    #[arg(long, global = true, value_name = "N")]
    pub min_files: Option<u64>,

    /// Most rows to print in each table
    #[arg(long, global = true, default_value_t = 20, value_name = "N")]
    pub limit: usize,

    /// Also list re-read and contested file paths, live session working folders and stranded unattended work-tree paths
    #[arg(long, global = true)]
    pub paths: bool,

    /// Also give input and output costs by Git branch (models) and Git branch names for stranded --paths
    #[arg(long, global = true)]
    pub by_branch: bool,

    /// Also give input and output costs by the local day of each reply (models only)
    #[arg(long, global = true)]
    pub by_day: bool,

    /// Also give input and output costs by rolling 5-hour UTC billing window (models only)
    #[arg(long, global = true)]
    pub by_block: bool,

    /// Also give input and output costs by transcript folder, such as one Claude config folder for each account (models only)
    #[arg(long, global = true)]
    pub by_folder: bool,

    /// Price every token estimate, and cache writes at their write multipliers, at this one rate in US dollars per million tokens, instead of each model's price (above 0, up to 1000)
    #[arg(long, global = true, value_name = "USD", value_parser = parse_usd_per_mtok)]
    pub usd_per_mtok: Option<f64>,

    /// Price token estimates from this price file instead of the bundled prices: a JSON object of model ids, each with input_cost_per_token in US dollars (LiteLLM's names)
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        conflicts_with = "usd_per_mtok"
    )]
    pub prices: Option<PathBuf>,

    /// Fetch current prices with curl, check them and keep them in the cache folder, where later runs use them until the next fetch. It makes an anonymous HTTPS GET of https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json (following at most 2 HTTPS redirects) with the User-Agent bigsister/<version>, and sends nothing about your transcripts. Nothing is fetched without this flag
    #[arg(long, global = true, conflicts_with_all = ["prices", "usd_per_mtok"])]
    pub prices_update: bool,

    /// Print the report, then print it again each time a transcript file, session store, Antigravity metadata file or --prices file it reads is written, added, truncated or removed, until stopped with Ctrl-C or until the first report after its output closes; a session store whose write-ahead log holds records is refused, so such a store cannot be watched whilst its agent runs; not with --sample, --prices-update, --csv, --html, --fail-on or --min-files, or with live, stranded, diff, baseline or completions
    #[arg(long, global = true)]
    pub on_write: bool,

    /// Seconds between --on-write's checks for writes, from 1 to 3600 [default: 2]; after a write it waits for a check that finds none, or for 5 checks in a row that find one
    #[arg(
        long,
        global = true,
        value_name = "SECONDS",
        value_parser = clap::value_parser!(u64).range(1..=3600)
    )]
    pub on_write_interval: Option<u64>,
}

/// Parses `args`, then refuses a declared conflict that clap missed because the 2 global
/// options stood on opposite sides of the subcommand. Every parse of the command line
/// goes through here, so conflicts are enforced in one place.
///
/// # Errors
///
/// Returns clap's usage error, whose `exit` code is 2.
pub fn parse_from<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let matches = Cli::command().try_get_matches_from(args)?;
    let cli = Cli::from_arg_matches(&matches)?;
    match opposite_side_conflict(&matches) {
        Some(e) => Err(Cli::command().error(clap::error::ErrorKind::ArgumentConflict, e)),
        None => Ok(cli),
    }
}

/// The first pair of global options, given on the command line, that one declares as
/// conflicting with the other.
fn opposite_side_conflict(matches: &ArgMatches) -> Option<String> {
    let command = Cli::command();
    let given = |id: &str| matches.value_source(id) == Some(ValueSource::CommandLine);
    command
        .get_arguments()
        .filter(|arg| arg.is_global_set() && given(arg.get_id().as_str()))
        .find_map(|arg| {
            let other = command
                .get_arg_conflicts_with(arg)
                .into_iter()
                .find(|other| given(other.get_id().as_str()))?;
            let flag = |a: &clap::Arg| a.get_long().unwrap_or_default().to_owned();
            Some(format!(
                "the argument '--{}' cannot be used with '--{}'",
                flag(arg),
                flag(other)
            ))
        })
}

/// A price per million tokens: a finite number above 0 and at most 1000.
fn parse_usd_per_mtok(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(usd) if usd > 0.0 && usd <= 1000.0 => Ok(usd),
        _ => Err("expected a number above 0 and at most 1000".to_owned()),
    }
}

/// A `--fail-on` threshold: a section name and the most findings it may have.
fn parse_fail_on(s: &str) -> Result<(String, usize), String> {
    let (name, count) = s.split_once('=').ok_or("expected SECTION=COUNT")?;
    let count = count.parse().map_err(|_| "COUNT must be a whole number")?;
    Ok((name.to_owned(), count))
}

/// A `--fail-on-delta` threshold: a diff metric name and maximum allowed percentage increase.
fn parse_fail_on_delta(s: &str) -> Result<(String, f64), String> {
    let (name, pct) = s.split_once('=').ok_or("expected METRIC=PCT")?;
    let pct: f64 = pct.parse().map_err(|_| "PCT must be a finite number")?;
    if !pct.is_finite() {
        return Err("PCT must be a finite number".to_owned());
    }
    Ok((name.to_owned(), pct))
}

/// A positive finite number of days for `bigsister stranded --days`.
fn parse_positive_days(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(d) if d.is_finite() && d > 0.0 && d <= 36_500.0 => Ok(d),
        _ => Err("expected a finite number of days above 0 and at most 36500".to_owned()),
    }
}

/// What to report.
#[derive(Subcommand, Debug, Clone, PartialEq)]
pub enum Command {
    /// Every detector, in one pass
    All,
    /// Export an allowlisted PII-free redacted session handoff summary as Markdown (counts, percentages and totals only)
    Handoff,
    /// Compact single-line token, cache and 5-hour billing-window summary for status bars (Claude, Cursor, Copilot, Hermes, OpenClaw, OTLP)
    Statusline,
    /// What loads before the first non-synthetic reply of each main session (Claude)
    Startup,
    /// What each request's input held, by part and MCP server, rebuilt from Claude Code's request log (Claude)
    Context,
    /// Tool schemas loaded against tools called, and skills listed against skills used (Claude)
    Schemas,
    /// Known test, build and lint runs a pipe into a filter hides, exit masks and unmentioned failures (Claude, Codex, pi, OpenCode, Gemini, Qwen, Antigravity, Cline; unmentioned failures Claude Code and Codex only)
    Pipes,
    /// Commands repeated with no edit in between (Claude, Codex, pi, OpenCode, Gemini, Qwen, Antigravity, Cline)
    Polls,
    /// Files read again after a context compaction, or with no change seen (Claude, Codex, pi, OpenCode, Qwen)
    Rereads,
    /// Tool calls by tool: result sizes, errors, error cascades and retry churn (Claude, pi, OpenCode, Gemini, Qwen, Antigravity, Cline, Cursor, Copilot, OpenClaw, OTLP)
    Tools,
    /// Cache writes by cause: new context, or rebuilds after an idle gap, a model switch or otherwise; sub-TTL cache busts, rebuild reasons and rebuilds abnormal against the session's prior cache reads (Claude)
    Cache,
    /// Input and output costs by model, reasoning effort and subagent type, and subagents on their parent's top-priced model (Claude, Cursor, Copilot, Hermes, OpenClaw, OTLP)
    Models,
    /// Hook durations, cancellations and timeouts (Claude)
    Hooks,
    /// Permission decisions on tool calls, allowed and blocked, by cause and tool (Claude)
    Permissions,
    /// Files written by 2 or more distinct sessions during overlapping wall-clock intervals (Claude, Codex, pi, OpenCode, Gemini, Qwen, Antigravity, Cline, Cursor, Copilot, OpenClaw)
    Contested,
    /// Recent and active sessions: live, cut off or idle state, Claude process check and Codex usage limit (Claude, Codex, Antigravity)
    Live {
        /// List only this Claude session, Codex thread or Antigravity conversation id, whatever its age
        #[arg(long, value_name = "ID", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        session: Option<String>,
        /// Claude Code process registry folder [default: ~/.claude/sessions]
        #[arg(long, value_name = "DIR")]
        claude_sessions_root: Option<PathBuf>,
    },
    /// Dirty, unpushed or push-status-unknown Git work trees with no live agent session working in them
    Stranded {
        /// Folder searched up to 3 levels deep for Git repositories and their linked worktrees; repeatable
        #[arg(long = "root", required = true, value_name = "DIR")]
        roots: Vec<PathBuf>,
        /// Ignore dirty, unpushed or push-status-unknown work trees whose newest change is older than this many days (above 0, up to 36500)
        #[arg(long, default_value_t = 3.0, value_name = "DAYS", value_parser = parse_positive_days)]
        days: f64,
        /// Claude Code process registry folder [default: ~/.claude/sessions]
        #[arg(long, value_name = "DIR")]
        claude_sessions_root: Option<PathBuf>,
    },
    /// Compare tokens, cache hit %, sub-TTL cache busts, cost, turns, compactions and waste across 2 session sets, time windows or saved baseline files
    Diff {
        /// Baseline session folder, saved baseline JSON file, or time window (START..END, e.g. 14d..7d)
        before: String,
        /// Comparison session folder, saved baseline JSON file, or time window (START..END, e.g. 7d..now)
        after: String,
        /// Exit with 3 when a diff metric rises by more than PCT percent, rises from 0, or cannot be evaluated (unpriced replies, or no transcript files on a side); METRIC is a row of the diff table; METRIC=PCT, repeatable (e.g. input_usd_est=10)
        #[arg(long, value_name = "METRIC=PCT", value_parser = parse_fail_on_delta)]
        fail_on_delta: Vec<(String, f64)>,
    },
    /// Save a content-free aggregate baseline snapshot so comparisons survive transcript pruning
    Baseline {
        #[command(subcommand)]
        action: BaselineAction,
    },
    /// Generate shell completions for bash, elvish, fish, powershell or zsh
    Completions {
        /// Shell to generate completions for
        shell: clap_complete::Shell,
    },
}

/// Actions under `bigsister baseline`.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum BaselineAction {
    /// Measure the current window (or --sample) and write a content-free JSON baseline snapshot
    Save {
        /// Destination JSON file path
        out: PathBuf,
        /// Optional human-readable label recorded in the baseline
        #[arg(long)]
        label: Option<String>,
    },
}

/// Agent selection for `--agent`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentChoice {
    Claude,
    Codex,
    Pi,
    Opencode,
    Gemini,
    Qwen,
    Antigravity,
    AntigravityDesktop,
    AntigravityCli,
    Cline,
    Cursor,
    CopilotCli,
    CopilotVscode,
    CopilotApp,
    Hermes,
    Openclaw,
    Otlp,
    All,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fail_on_delta_rejects_non_finite_and_missing_eq() {
        assert!(parse_fail_on_delta("turns").is_err());
        assert!(parse_fail_on_delta("turns=abc").is_err());
        assert!(parse_fail_on_delta("turns=NaN").is_err());
        assert!(parse_fail_on_delta("turns=inf").is_err());
        assert_eq!(
            parse_fail_on_delta("turns=12.5").unwrap(),
            ("turns".to_owned(), 12.5)
        );
    }

    #[test]
    fn parse_positive_days_checks_bounds_and_finiteness() {
        for bad in ["0", "-1", "NaN", "inf", "36500.1", "abc"] {
            assert!(parse_positive_days(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_positive_days("0.5").unwrap(), 0.5);
        assert_eq!(parse_positive_days("36500").unwrap(), 36_500.0);
    }
}
