//! Files read again after a context compaction that were read before it, and files
//! read again unchanged within a session.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::codex::codex_call_with;
use super::compaction::{self, Health};
use super::tools::printed;
use super::{
    ClaudeCalls, CodexCalls, EST_NOTE, codex_call_line, codex_output, est_tokens, input_str,
    name_of, result_chars, tool_results, tool_uses,
};
use crate::prices::{self, Priced};
use crate::report::{Opts, Section, Table, display_path, median, ratio};
use crate::scan::{Agent, Detector, Record, Session};
use crate::shell::{FileAccess, Step, file_accesses, may_write, normalise_path, read_targets};

const COLUMNS: [&str; 13] = [
    "agent",
    "scope",
    "sessions_compacted",
    "compactions",
    "reads",
    "rereads",
    "reread_chars",
    "reread_tokens_est",
    "reread_usd_est",
    "unpriced_tokens_est",
    "rereads_per_compaction",
    "reread_share",
    "unchanged_rereads",
];

/// The columns of the table by compaction trigger.
const TRIGGER_COLUMNS: [&str; 11] = [
    "agent",
    "trigger",
    "compactions",
    "median_pre_compaction_tokens",
    "max_pre_compaction_tokens",
    "rereads",
    "reread_chars",
    "reread_tokens_est",
    "reread_usd_est",
    "unpriced_tokens_est",
    "rereads_per_compaction",
];

/// The trigger of a compaction whose record names none.
const NOT_RECORDED: &str = "not recorded";

/// Compactions of one trigger, and the re-reads after them.
#[derive(Default)]
struct Trigger {
    compactions: u64,
    /// The `preTokens` of each compaction that records it.
    // nosemgrep: codacy.yaml.security.hard-coded-tokens -- a count of model tokens, not a credential
    pre_tokens: Vec<u64>,
    rereads: u64,
    reread_chars: u64,
    reread_priced: Priced,
}

#[derive(Default, Clone, Copy)]
struct Counts {
    sessions: u64,
    compactions: u64,
    reads: u64,
    rereads: u64,
    reread_chars: u64,
    /// The part of `reread_chars` a priced model read.
    reread_priced: Priced,
    unchanged_rereads: u64,
}

/// Re-reads per compaction.
#[derive(Default)]
pub struct Rereads {
    before: HashSet<String>,
    current: HashSet<String>,
    /// By path, the ranges read since the session's last compaction and the last write
    /// that may have changed the file.
    seen: HashMap<String, HashSet<String>>,
    compacted_in_window: bool,
    /// Claude calls that re-read and whose result has not been read yet, by
    /// `tool_use` id.
    claude: ClaudeCalls<String>,
    /// Codex `exec` calls that re-read and whose output has not been read yet.
    codex: CodexCalls<()>,
    totals: BTreeMap<(Agent, &'static str), Counts>,
    paths: HashMap<String, u64>,
    /// Re-read characters of this file that no model has read yet, with their rows.
    unread: Vec<(Agent, &'static str, String, u64)>,
    /// The trigger of the session's latest compaction, which its re-reads count toward.
    trigger: String,
    triggers: BTreeMap<(Agent, String), Trigger>,
    health: Health,
}

fn rereads_prefilter(s: &Session, line: &str) -> bool {
    match s.agent {
        Agent::Codex => {
            line.contains("\"type\":\"compacted\"")
                || super::tool_prefilter(s, line)
                || super::codex_turn_line(line)
        }
        _ => {
            line.contains("\"compact_boundary\"")
                || line.contains("\"assistant\"")
                || super::tool_prefilter(s, line)
        }
    }
}

impl Detector for Rereads {
    fn agents(&self) -> &'static [Agent] {
        &[
            Agent::Claude,
            Agent::Codex,
            Agent::Pi,
            Agent::OpenCode,
            Agent::Qwen,
        ]
    }

    fn wants(&self, s: &Session, line: &str) -> bool {
        match s.agent {
            Agent::Claude
            | Agent::Pi
            | Agent::OpenCode
            | Agent::Gemini
            | Agent::Qwen
            | Agent::Antigravity
            | Agent::AntigravityCli
            | Agent::Cline
            | Agent::Cursor
            | Agent::CopilotCli
            | Agent::CopilotVscode
            | Agent::CopilotApp
            | Agent::Hermes
            | Agent::OpenClaw
            | Agent::Otlp => {
                line.contains("\"compact_boundary\"")
                    || line.contains("\"tool_use\"")
                    || self.claude.wants(line)
                    || self.health.wants_claude(line)
            }
            Agent::Codex => {
                line.contains("\"type\":\"compacted\"")
                    || codex_call_line(line)
                    || self.codex.wants(line)
                    || self.health.wants_codex(line)
            }
        }
    }

    fn scans_whole_file(&self) -> bool {
        true
    }

    fn prefilter(&self) -> Option<crate::scan::Prefilter> {
        Some(crate::scan::Prefilter::Superset(rereads_prefilter))
    }

    fn wants_hints(&self, s: &Session, h: crate::scan::LineHints) -> Option<bool> {
        if !s.agent.claude_shaped() || h.has(crate::scan::LineHints::TOOL_RESULT) {
            return None;
        }
        Some(
            h.has(crate::scan::LineHints::COMPACT_BOUNDARY)
                || h.has(crate::scan::LineHints::TOOL_USE)
                || (self.health.wants_claude_assistant()
                    && h.has(crate::scan::LineHints::ASSISTANT)),
        )
    }

    fn hints_skip_raw(&self, s: &Session, h: crate::scan::LineHints) -> bool {
        s.agent.claude_shaped() && !h.has(crate::scan::LineHints::TOOL_RESULT)
    }

    fn allows_claude_pruning(&self) -> bool {
        true
    }

    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        use crate::scan::claude_bits as b;
        Some((
            0,
            b::COMPACT_Q | b::TOOL_USE_Q | b::TOOL_RESULT_Q | b::ASSISTANT_Q,
        ))
    }

    fn begin(&mut self, _s: &Session) {
        self.before.clear();
        self.current.clear();
        self.seen.clear();
        self.compacted_in_window = false;
        self.claude.clear();
        self.unread.clear();
        self.trigger.clear();
        self.health.begin();
    }

    fn branch(&mut self, _s: &Session) {
        // The session stays compacted if its left path was.
        self.before.clear();
        self.current.clear();
        self.seen.clear();
        self.claude.clear();
        self.unread.clear();
        self.health.branch();
    }

    fn read_by(&mut self, _s: &Session, usd_per_mtok: Option<f64>, _in_window: bool) {
        for (agent, scope, trigger, n) in self.unread.drain(..) {
            let c = self.totals.entry((agent, scope)).or_default();
            c.reread_priced.add(n, usd_per_mtok);
            let t = self.triggers.entry((agent, trigger)).or_default();
            t.reread_priced.add(n, usd_per_mtok);
        }
    }

    fn record(&mut self, s: &Session, r: &Record<'_>) {
        let boundary = if s.agent.claude_shaped() {
            r.kind() == "system"
                && r.value.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
        } else {
            r.kind() == "compacted"
        };
        if boundary {
            self.boundary(s, r);
            return;
        }
        match s.agent {
            Agent::Claude
            | Agent::Pi
            | Agent::OpenCode
            | Agent::Gemini
            | Agent::Qwen
            | Agent::Antigravity
            | Agent::AntigravityCli
            | Agent::Cline
            | Agent::Cursor
            | Agent::CopilotCli
            | Agent::CopilotVscode
            | Agent::CopilotApp
            | Agent::Hermes
            | Agent::OpenClaw
            | Agent::Otlp => self.claude_shaped(s, r),
            Agent::Codex => self.codex(s, r),
        }
    }

    fn end(&mut self, s: &Session) {
        self.codex.end();
        if self.compacted_in_window {
            self.totals
                .entry((s.agent, s.scope()))
                .or_default()
                .sessions += 1;
        }
    }

    fn section(&self, opts: &Opts) -> Section {
        let mut table = Table::new("By agent and scope", COLUMNS.to_vec());
        for ((agent, scope), c) in &self.totals {
            table.rows.push(vec![
                json!(agent.name()),
                json!(scope),
                json!(c.sessions),
                json!(c.compactions),
                json!(c.reads),
                json!(c.rereads),
                json!(c.reread_chars),
                json!(est_tokens(c.reread_chars)),
                json!(c.reread_priced.usd()),
                json!(c.reread_priced.unpriced_tokens(c.reread_chars)),
                ratio(c.rereads, c.compactions),
                ratio(c.rereads, c.reads),
                json!(c.unchanged_rereads),
            ]);
        }
        table.truncate(opts.limit);
        let mut tables = vec![table];
        if opts.paths {
            tables.push(self.path_table(opts));
        }
        tables.push(self.trigger_table(opts));
        tables.push(self.health.table(opts));
        Section {
            name: "rereads",
            title: "files read again after a context compaction, or with no change seen since the last read",
            summary: std::iter::once((
                "codex_outputs_not_paired".to_owned(),
                json!(self.codex.unpaired),
            ))
            .chain(self.health.summary())
            .collect(),
            tables,
            notes: vec![
                "A re-read is a file read after a compaction that was read before it and not yet since.".to_owned(),
                "Reread share divides re-reads by every read in the window, in compacted sessions or not.".to_owned(),
                "An unchanged re-read reads a path and range already read in the session, since its last compaction, with no call between that may have changed the file: an edit or write of that path; a Bash or PowerShell command other than a reader, ls, wc, grep, rg, pwd, stat, diff, echo or git log, status, diff, show or blame, or one that redirects output to a file; or any other tool call not known only to read, such as a subagent or an MCP tool. A range is the offset, limit and pages of a Read, or the whole command of a shell reader, so pages of a file are not re-reads. A change made by the user or a background process between 2 reads cannot be seen, so such a read still counts.".to_owned(),
                compaction::HEALTH_NOTE.to_owned(),
                "By compaction trigger: the trigger is the compactMetadata trigger Claude Code records on each compaction, such as auto or manual, printed as tool names are ((other) for any other text); Codex, pi, OpenCode and Qwen record none. Pre-compaction tokens are the preTokens it records, measured, not estimated: the median (by nearest rank, so the lower of 2 middle values) and largest of the row's compactions that record them; a row none of whose compactions records them shows null. A re-read, with its result, counts toward the trigger of the latest compaction before its call in its session.".to_owned(),
                "Reread chars count the visible result of each call that re-read a file, once per call. The result can be longer or shorter than the file. For Codex this includes the text an exec cell printed or a direct shell returned with a matching command and call ID. Codex outputs not paired counts re-read calls with no matching result.".to_owned(),
                EST_NOTE.to_owned(),
                prices::NOTE.to_owned(),
            ],
        }
    }
}

impl Rereads {
    /// Unrounded aggregate re-read waste USD across all agent/scope totals.
    pub(crate) fn exact_reread_usd(&self, rate: Option<f64>) -> f64 {
        self.totals
            .values()
            .map(|c| c.reread_priced.exact_usd(c.reread_chars, rate))
            .sum()
    }

    /// Notes the edits of a Claude `tool_use` block, and forgets the reads it may have
    /// changed.
    fn wrote(&mut self, s: &Session, b: &Value, in_window: bool) {
        for path in compaction::claude_edit_paths(b) {
            self.edit(s, &path, in_window);
        }
        let name = name_of(b);
        let clears = match name {
            "Bash" | "PowerShell" => may_write(input_str(b, "command").unwrap_or("")),
            _ => !compaction::CLAUDE_EDIT_TOOLS.contains(&name) && !reads_only(s.agent, name),
        };
        if clears {
            self.seen.clear();
        }
    }

    /// Reads a Claude-shaped record's reads, or the output of a call that re-read.
    fn claude_shaped(&mut self, s: &Session, r: &Record<'_>) {
        self.health.on_assistant(s, r);
        for b in tool_uses(r) {
            let id = b.get("id").and_then(Value::as_str);
            let fresh = self.claude.note(id);
            let mut reread = false;
            for (path, range) in claude_reads(b) {
                reread |= self.read(s, &path, &range, r.in_window, true);
            }
            self.wrote(s, b, r.in_window);
            if reread
                && fresh
                && let Some(id) = id
            {
                self.claude.wait(id, self.trigger.clone());
            }
        }
        for b in tool_results(r) {
            let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
            if let Some(trigger) = self.claude.take(id) {
                let size = result_chars(b.get("content").unwrap_or(&Value::Null));
                self.returned(s, &trigger, size);
            }
        }
    }

    fn edit(&mut self, s: &Session, path: &str, in_window: bool) {
        self.health.on_edit(s, path, in_window);
        self.seen.remove(&normalise_path(path));
    }

    fn command(&mut self, s: &Session, cmd: &str, in_window: bool, track: bool) -> bool {
        let mut reread = false;
        for path in read_targets(cmd) {
            reread |= self.read(s, &path, cmd, in_window, track);
        }
        if may_write(cmd) {
            self.seen.clear();
        }
        reread
    }

    /// A function call holds either a single command or a patch.
    fn codex_function(&mut self, s: &Session, r: &Record<'_>, cmd: Option<&str>) -> bool {
        if let Some(cmd) = cmd {
            return self.command(s, cmd, r.in_window, true);
        }
        let paths = compaction::codex_patch_paths(r);
        if paths.is_empty() {
            self.seen.clear();
        }
        for path in paths {
            self.edit(s, &path, r.in_window);
        }
        false
    }

    /// Reads a Codex call's reads, or the output of a call that re-read.
    fn codex(&mut self, s: &Session, r: &Record<'_>) {
        self.health.on_codex_record(r);
        let mut reread = false;
        let call = codex_call_with(r, |input, call| {
            let (writes, uncertain) = compaction::cell_edits(input, &READ_ONLY_TOOLS);
            if uncertain {
                self.seen.clear();
            }
            for action in file_accesses(input, writes) {
                match action {
                    FileAccess::Write(path) => self.edit(s, &path, r.in_window),
                    FileAccess::Read(path) => {
                        reread |= self.read(s, &path, "", r.in_window, !uncertain);
                    }
                    FileAccess::Command(cmd) => {
                        reread |= self.command(s, &cmd, r.in_window, !uncertain);
                        call.steps.push(Step::Command(cmd));
                    }
                }
            }
        });
        if let Some(call) = call {
            if !call.exec {
                reread = self.codex_function(s, r, call.commands().next());
            }
            // A cell prints one total. A direct shell needs its command item.
            let runs = reread.then(|| if call.exec { Vec::new() } else { vec![()] });
            self.codex.call(r, &call, runs);
        } else if let Some(p) = r.value.get("payload")
            && matches!(
                p.get("type").and_then(Value::as_str),
                Some("function_call" | "custom_tool_call")
            )
        {
            if !reads_only(s.agent, name_of(p)) {
                self.seen.clear();
            }
        } else {
            let size = if let Some(out) = codex_output(r) {
                self.codex.take(&out).then_some(out.chars)
            } else {
                self.codex
                    .results(r, None)
                    .pop()
                    .map(|(_, p)| p.printed_chars)
            };
            if let Some(chars) = size {
                // Codex records no trigger, so its current one is the call's.
                let trigger = self.trigger.clone();
                self.returned(s, &trigger, chars);
            }
        }
    }

    fn boundary(&mut self, s: &Session, r: &Record<'_>) {
        self.health.on_boundary(s, r);
        let meta = r.value.get("compactMetadata");
        self.trigger = meta
            .and_then(|m| m.get("trigger"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map_or_else(|| NOT_RECORDED.to_owned(), printed);
        if r.in_window {
            self.compacted_in_window = true;
            self.totals
                .entry((s.agent, s.scope()))
                .or_default()
                .compactions += 1;
            let t = self.trigger_counts(s);
            t.compactions += 1;
            t.pre_tokens.extend(
                meta.and_then(|m| m.get("preTokens"))
                    .and_then(Value::as_u64),
            );
        }
        let current = std::mem::take(&mut self.current);
        self.before.extend(current);
        self.seen.clear();
    }

    /// Adds the size of the result of a call that re-read under `trigger`, the trigger of
    /// the compaction before the call.
    fn returned(&mut self, s: &Session, trigger: &str, size: u64) {
        self.totals
            .entry((s.agent, s.scope()))
            .or_default()
            .reread_chars += size;
        self.triggers
            .entry((s.agent, trigger.to_owned()))
            .or_default()
            .reread_chars += size;
        self.unread
            .push((s.agent, s.scope(), trigger.to_owned(), size));
    }

    /// Notes one read of `range` of a file and says whether it is a re-read counted in
    /// the window.
    fn read(&mut self, s: &Session, raw: &str, range: &str, in_window: bool, track: bool) -> bool {
        let path = normalise_path(raw);
        if path.is_empty() {
            return false;
        }
        self.health.on_read(s, &path, in_window);
        // The cell can interleave reads with writes whose targets are unknown.
        let unchanged = track
            && !self
                .seen
                .entry(path.clone())
                .or_default()
                .insert(range.trim().to_owned());
        let mut reread = false;
        if in_window {
            let c = self.totals.entry((s.agent, s.scope())).or_default();
            c.reads += 1;
            c.unchanged_rereads += u64::from(unchanged);
            if !self.current.contains(&path) && self.before.contains(&path) {
                c.rereads += 1;
                *self.paths.entry(path.clone()).or_default() += 1;
                reread = true;
            }
        }
        if reread {
            self.trigger_counts(s).rereads += 1;
        }
        self.current.insert(path);
        reread
    }

    /// The counts of the trigger of the session's latest compaction.
    fn trigger_counts(&mut self, s: &Session) -> &mut Trigger {
        self.triggers
            .entry((s.agent, self.trigger.clone()))
            .or_default()
    }

    /// Compactions and the re-reads after them by agent and trigger, most compactions
    /// first.
    fn trigger_table(&self, opts: &Opts) -> Table {
        let mut triggers: Vec<_> = self.triggers.iter().collect();
        triggers.sort_by(|a, b| {
            b.1.compactions
                .cmp(&a.1.compactions)
                .then_with(|| a.0.cmp(b.0))
        });
        let mut table = Table::new("By compaction trigger", TRIGGER_COLUMNS.to_vec());
        table.rows = triggers
            .into_iter()
            .map(|((agent, trigger), t)| {
                let pre = |v: u64| {
                    if t.pre_tokens.is_empty() {
                        Value::Null
                    } else {
                        json!(v)
                    }
                };
                vec![
                    json!(agent.name()),
                    json!(trigger),
                    json!(t.compactions),
                    pre(median(&t.pre_tokens)),
                    pre(t.pre_tokens.iter().copied().max().unwrap_or(0)),
                    json!(t.rereads),
                    json!(t.reread_chars),
                    json!(est_tokens(t.reread_chars)),
                    json!(t.reread_priced.usd()),
                    json!(t.reread_priced.unpriced_tokens(t.reread_chars)),
                    ratio(t.rereads, t.compactions),
                ]
            })
            .collect();
        table.truncate(opts.limit);
        table
    }

    fn path_table(&self, opts: &Opts) -> Table {
        let mut paths: Vec<(&String, &u64)> = self.paths.iter().collect();
        paths.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let mut table = Table::new("Most re-read paths", vec!["path", "rereads"]);
        table.rows = paths
            .into_iter()
            .map(|(p, n)| vec![json!(display_path(p, opts.home.as_deref())), json!(n)])
            .collect();
        table.truncate(opts.limit);
        table
    }
}

/// Tools known to change no file, by name whatever the case: any other tool call, such
/// as a subagent or an MCP tool, may change any file.
const READ_ONLY_TOOLS: [&str; 11] = [
    "Read",
    "Grep",
    "Glob",
    "LS",
    "find",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
    "BashOutput",
    "update_plan",
    "view_image",
];

fn reads_only(agent: Agent, name: &str) -> bool {
    // A built-in name on one agent can name a custom tool on another.
    if matches!(
        (agent, name),
        (
            Agent::Claude,
            "TaskGet" | "TaskList" | "ToolSearch" | "EnterPlanMode" | "ExitPlanMode"
        ) | (Agent::OpenCode, "list")
            | (
                Agent::Qwen,
                "list_directory" | "read_many_files" | "web_fetch" | "web_search"
            )
    ) {
        return true;
    }
    READ_ONLY_TOOLS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// The paths one Claude `tool_use` block reads, each with its range: a `Read`'s offset
/// and limit, or a shell reader's command.
fn claude_reads(b: &Value) -> Vec<(String, String)> {
    match name_of(b) {
        "Read" => input_str(b, "file_path")
            .map(|p| {
                let at = |k| b.pointer(&format!("/input/{k}")).unwrap_or(&Value::Null);
                let range = format!("{} {} {}", at("offset"), at("limit"), at("pages"));
                (p.to_owned(), range)
            })
            .into_iter()
            .collect(),
        "Bash" => {
            let cmd = input_str(b, "command").unwrap_or("");
            read_targets(cmd)
                .into_iter()
                .map(|p| (p, cmd.to_owned()))
                .collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "rereads_tests.rs"]
mod tests;
