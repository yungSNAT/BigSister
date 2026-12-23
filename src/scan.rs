//! One pass over transcript files, feeding each wanted record to the detectors.

mod feed;
mod files;
mod json_scan;
mod pipeline;
mod prep;
mod prune;
#[cfg(test)]
mod tests;

use feed::{Earlier, Window, scan_file};
pub(crate) use files::{Lines, MAX_LINE, read_error};
use files::{antigravity_logs, cline_logs, first_time, first_time_in, list_files, one_line};
use pipeline::{
    scan_copilot_app, scan_copilot_vscode, scan_files, scan_opencode, scan_sqlite_stores,
};
pub use prune::SlimRecord;
pub(crate) use prune::bits as claude_bits;
pub(crate) use prune::{CompactId, OptLabel, OptU64, SlimAssistant, SlimCacheCreation, SlimUsage};

use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use rayon::prelude::*;
use serde_json::Value;

use crate::gemini::Rewrite;
use crate::prices::Prices;
use crate::report::{Opts, Section};

/// Which agent wrote a transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Agent {
    Claude,
    Codex,
    Pi,
    OpenCode,
    Gemini,
    Qwen,
    Antigravity,
    AntigravityCli,
    Cline,
    Cursor,
    CopilotCli,
    CopilotVscode,
    CopilotApp,
    Hermes,
    OpenClaw,
    /// GenAI spans in OTLP/JSON trace files ([`crate::otlp`]).
    Otlp,
}

impl Agent {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Pi => "pi",
            Agent::OpenCode => "opencode",
            Agent::Gemini => "gemini",
            Agent::Qwen => "qwen",
            Agent::Antigravity => "antigravity-desktop",
            Agent::AntigravityCli => "antigravity-cli",
            Agent::Cline => "cline",
            Agent::Cursor => "cursor",
            Agent::CopilotCli => "copilot-cli",
            Agent::CopilotVscode => "copilot-vscode",
            Agent::CopilotApp => "copilot-app",
            Agent::Hermes => "hermes",
            Agent::OpenClaw => "openclaw",
            Agent::Otlp => "otlp",
        }
    }

    pub(crate) fn is_antigravity(self) -> bool {
        matches!(self, Agent::Antigravity | Agent::AntigravityCli)
    }

    /// Whether the agent's records reach the detectors as Claude Code records: pi's,
    /// OpenCode's, Gemini CLI's, Qwen Code's, Antigravity's, Cline's and OTLP spans are
    /// rewritten into them ([`crate::pi`], [`crate::opencode`], [`crate::gemini`],
    /// [`crate::antigravity`], [`crate::cline`], [`crate::otlp`]).
    #[must_use]
    pub fn claude_shaped(self) -> bool {
        matches!(
            self,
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
                | Agent::Otlp
        )
    }
}

/// One transcript file.
#[derive(Debug, Clone, Copy)]
pub struct Session {
    pub agent: Agent,
    pub subagent: bool,
}

impl Session {
    #[must_use]
    pub fn scope(self) -> &'static str {
        if self.subagent { "subagent" } else { "main" }
    }
}

/// A parsed line and whether its time falls in the window.
pub struct Record<'a> {
    pub value: &'a Value,
    pub in_window: bool,
}

impl Record<'_> {
    /// The record's `type` field, or "" when it has none.
    #[must_use]
    pub fn kind(&self) -> &str {
        self.value.get("type").and_then(Value::as_str).unwrap_or("")
    }
}

/// A waste detector. It sees only lines it wants, parsed once per line.
pub trait Detector {
    fn agents(&self) -> &'static [Agent];
    /// Supplies export identities only when both Claude and OTLP are being scanned.
    fn export_keys(&mut self, _keys: std::rc::Rc<crate::otlp::ExportKeys>) {}
    /// A cheap test on the raw line; only lines that pass are parsed.
    ///
    /// shortcut: the tests look for compact JSON such as `"type":"attachment"`, as
    /// both agents write it. A writer that adds spaces would make every line fail
    /// them; parsing each line first would be the upgrade, at several times the cost.
    fn wants(&self, s: &Session, line: &str) -> bool;
    /// A stateless line filter for parallel pre-parsing, or `None` when any line may be
    /// wanted.
    fn prefilter(&self) -> Option<Prefilter> {
        None
    }
    /// The folder whose transcripts come next, of `agent`, as the report shows it
    /// unshortened; called before each folder a detector reads.
    fn root(&mut self, _agent: Agent, _root: &Path) {}
    fn begin(&mut self, _s: &Session) {}
    /// A pi session continues from an earlier entry than the last: the state of the path
    /// left behind is dropped, and the path to the branch point is replayed as copies.
    /// Counts already made stand.
    fn branch(&mut self, s: &Session) {
        self.begin(s);
    }
    fn record(&mut self, s: &Session, r: &Record<'_>);
    /// Whether the rest of this file can change nothing the detector reports.
    fn done(&self, _s: &Session) -> bool {
        false
    }
    /// Whether `done` always returns `false`, so the whole file can be prepared in parallel.
    fn scans_whole_file(&self) -> bool {
        false
    }
    fn end(&mut self, _s: &Session) {}
    /// A model has read the session's context so far: its uncached input price per
    /// million tokens, or `None` when it has no price or no model did. `in_window` is
    /// whether the reading reply itself falls inside the scan window.
    fn read_by(&mut self, _s: &Session, _usd_per_mtok: Option<f64>, _in_window: bool) {}
    /// Count for `--fail-on`, when distinct from rendered table rows.
    fn gate_findings(&self) -> Option<usize> {
        None
    }
    /// Whether the detector reads Claude Code's request blobs, lines that can be large and
    /// that every other detector is spared.
    fn reads_request_blobs(&self) -> bool {
        false
    }
    /// Whether the detector produces findings only from files that contain at least one
    /// top-level `type == "api-request"` record, so replay can skip its `record` calls on
    /// prepared files that contain none.
    fn needs_api_request(&self) -> bool {
        false
    }
    /// Whether `wants` can be decided from precomputed [`LineHints`] without copying the raw
    /// line into `raw_buf`. Returns `None` when raw line inspection is required.
    fn wants_hints(&self, _s: &Session, _hints: LineHints) -> Option<bool> {
        None
    }
    /// Whether [`Self::wants_hints`] is guaranteed to return `Some` for `(s, hints)`.
    fn hints_skip_raw(&self, _s: &Session, _hints: LineHints) -> bool {
        false
    }
    /// Whether the detector reads only the metadata fields preserved by pruned Claude JSON
    /// parsing on lines free of tool/meta/api-request markers.
    fn allows_claude_pruning(&self) -> bool {
        false
    }
    /// Bitmasks `(exact_bits, check_bits)` over [`claude_bits`] equivalent to `prefilter`
    /// for `Agent::Claude`, enabling a single-pass Aho-Corasick prefilter.
    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        None
    }
    /// Fast path for a slim prepared Claude assistant record (no tool/meta/api-request
    /// content). Only called when all active detectors return `true` from
    /// [`Self::allows_claude_pruning`].
    fn record_slim(&mut self, _s: &Session, _r: &SlimRecord<'_>) {}
    fn section(&self, opts: &Opts) -> Section;
}

/// What the scan saw under one root.
#[derive(Debug, Clone)]
pub struct RootStats {
    pub agent: Agent,
    pub root: PathBuf,
    pub files: u64,
    pub unreadable: u64,
    pub bad_lines: u64,
    /// `*.jsonl.zst` transcripts in the window that do not start with the zstd magic
    /// number, so nothing in them was read.
    pub compressed: u64,
    /// Files holding at least one record whose time falls in the window. With none in
    /// any root, nothing was scanned, whatever `files` says.
    pub files_with_records: u64,
    /// Why files or folders were unreadable, each reason with how many, summing to
    /// `unreadable`. A reason holds no file or table content.
    pub unreadable_reasons: BTreeMap<String, u64>,
    /// Validated Antigravity hierarchy & unique-usage rollups for Antigravity roots.
    pub antigravity_hierarchy: Option<crate::antigravity::summary::AntigravityRootHierarchy>,
}

impl RootStats {
    pub(crate) fn new(agent: Agent, root: PathBuf) -> Self {
        RootStats {
            agent,
            root,
            files: 0,
            unreadable: 0,
            bad_lines: 0,
            compressed: 0,
            files_with_records: 0,
            unreadable_reasons: BTreeMap::new(),
            antigravity_hierarchy: None,
        }
    }

    /// Counts one unreadable file or folder, and why.
    fn count_unreadable(&mut self, reason: String) {
        self.unreadable += 1;
        *self.unreadable_reasons.entry(reason).or_default() += 1;
    }

    /// The value read, or `None` once a failure to read it is counted as `what`.
    fn readable<T>(&mut self, read: std::io::Result<T>, what: &str) -> Option<T> {
        match read {
            Ok(value) => Some(value),
            Err(e) => {
                self.count_unreadable(format!("{what}: {e}"));
                None
            }
        }
    }
}

/// The start of a Claude Code request blob: a message as a request sent it, which only
/// the request log's reader needs; to the rest it repeats transcript content.
const CLAUDE_BLOB_PREFIX: &str = "{\"type\":\"api-request-blob\"";

/// Scans every transcript under each root that a chosen detector reads and that
/// was modified at or after `since`, pricing what each model reads at `prices`. With no
/// `since`, the window starts after every instant: no record is in it, but what cannot
/// be read is still counted.
pub fn scan(
    roots: &[(Agent, PathBuf)],
    since: Option<Timestamp>,
    prices: &Prices,
    dets: &mut [Box<dyn Detector>],
) -> Vec<RootStats> {
    let mut refs: Vec<&mut (dyn Detector + 'static)> = dets.iter_mut().map(Box::as_mut).collect();
    scan_range_dyn(roots, since, None, prices, &mut refs)
}

/// Scans every transcript under each root for records in `[since, until)` using borrowed detectors.
pub(crate) fn scan_range_dyn(
    roots: &[(Agent, PathBuf)],
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    prices: &Prices,
    dets: &mut [&mut (dyn Detector + 'static)],
) -> Vec<RootStats> {
    prepare_overlap(roots.iter().map(|r| r.0), dets, |keys| {
        let exports: Vec<_> = roots
            .iter()
            .filter(|r| r.0 == Agent::Otlp)
            .cloned()
            .collect();
        scan_roots(&exports, since, until, prices, &mut [keys]);
    });
    scan_roots(roots, since, until, prices, dets)
}

fn prepare_overlap(
    agents: impl Iterator<Item = Agent>,
    dets: &mut [&mut (dyn Detector + 'static)],
    scan_exports: impl FnOnce(&mut crate::otlp::ExportKeys),
) {
    let mut native = false;
    let mut otlp = false;
    for agent in agents {
        native |= agent == Agent::Claude;
        otlp |= agent == Agent::Otlp;
    }
    if native && otlp && dets.iter().any(|det| det.agents().contains(&Agent::Otlp)) {
        let mut keys = crate::otlp::ExportKeys::default();
        scan_exports(&mut keys);
        let shared = std::rc::Rc::new(keys);
        for det in dets {
            det.export_keys(shared.clone());
        }
    }
}

fn scan_roots(
    roots: &[(Agent, PathBuf)],
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    prices: &Prices,
    dets: &mut [&mut (dyn Detector + 'static)],
) -> Vec<RootStats> {
    let window = Window {
        since,
        until,
        prices,
    };
    let cutoff = since.map_or(Timestamp::MAX.as_second() + 1, Timestamp::as_second);
    let cutoff = u64::try_from(cutoff)
        .ok()
        .and_then(|s| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(s)))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut out = Vec::new();
    let mut earlier = Earlier::default();
    for (agent, root) in roots
        .iter()
        .filter(|(agent, _)| *agent != Agent::Otlp)
        .chain(roots.iter().filter(|(agent, _)| *agent == Agent::Otlp))
    {
        let active: Vec<usize> = (0..dets.len())
            .filter(|&i| dets[i].agents().contains(agent))
            .collect();
        if active.is_empty() {
            continue;
        }
        for &i in &active {
            dets[i].root(*agent, root);
        }
        let mut st = RootStats::new(*agent, root.clone());
        match *agent {
            Agent::OpenCode => {
                scan_opencode(root, &window, dets, &active, &mut st, &mut earlier);
            }
            Agent::CopilotVscode => {
                scan_copilot_vscode(root, &window, dets, &active, &mut st, &mut earlier);
            }
            Agent::CopilotApp => {
                scan_copilot_app(root, &window, dets, &active, &mut st, &mut earlier);
            }
            Agent::Hermes | Agent::OpenClaw => {
                scan_sqlite_stores(*agent, root, &window, dets, &active, &mut st, &mut earlier);
            }
            _ => {
                let files = prepare_root_files(*agent, root, cutoff, &window, &mut st);
                scan_files(files, &window, dets, &active, &mut st, &mut earlier);
            }
        }
        out.push(st);
    }
    out
}

fn prepare_root_files(
    agent: Agent,
    root: &Path,
    cutoff: SystemTime,
    window: &Window<'_>,
    st: &mut RootStats,
) -> Vec<PathBuf> {
    let mut files = root_files(agent, root, cutoff, st);
    // Antigravity's steps record `created_at`, not `timestamp`, and an OTLP line has
    // no top-level time; neither copies another file, so their files are not sorted.
    if agent.claude_shaped()
        && !agent.is_antigravity()
        && !matches!(agent, Agent::Cline | Agent::Otlp)
    {
        // A copied record keeps its time, so reading by each file's first time reads
        // an original before a copy of part of it, whose first record is later. A pi
        // fork's header is written when it is made, after the entries it copies.
        let mut timed: Vec<(Option<Timestamp>, PathBuf)> =
            files.into_par_iter().map(|p| (first_time(&p), p)).collect();
        timed.sort_by_key(|(t, _)| *t);
        files = timed.into_iter().map(|(_, p)| p).collect();
    }
    if agent.is_antigravity() {
        st.antigravity_hierarchy = Some(crate::antigravity::summary::summarize_root(
            root,
            &files,
            window.since,
            window.until,
        ));
    }
    files
}

pub(crate) fn root_files(
    agent: Agent,
    root: &Path,
    cutoff: SystemTime,
    st: &mut RootStats,
) -> Vec<PathBuf> {
    match agent {
        Agent::Antigravity | Agent::AntigravityCli => antigravity_logs(root, cutoff, st),
        Agent::Cline => cline_logs(root, cutoff, st),
        _ => list_files(root, cutoff, agent == Agent::Otlp, st),
    }
}

/// A transcript held in memory: the agent that wrote it, its path below its root and its
/// text.
#[derive(Clone, Copy)]
pub struct Memory {
    pub agent: Agent,
    pub path: &'static str,
    pub text: &'static str,
}

/// Scans `files` as `scan` scans transcript folders, each agent's files as one root shown
/// as `root`, in the order the agents first appear. A file's modified time plays no part.
pub fn scan_memory(
    files: &[Memory],
    root: &str,
    since: Option<Timestamp>,
    prices: &Prices,
    dets: &mut [Box<dyn Detector>],
) -> Vec<RootStats> {
    let mut refs: Vec<&mut (dyn Detector + 'static)> = dets.iter_mut().map(Box::as_mut).collect();
    scan_memory_range_dyn(files, root, since, None, prices, &mut refs)
}

/// Scans in-memory transcripts for records in `[since, until)` using borrowed detectors.
pub(crate) fn scan_memory_range_dyn(
    files: &[Memory],
    root: &str,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    prices: &Prices,
    dets: &mut [&mut (dyn Detector + 'static)],
) -> Vec<RootStats> {
    prepare_overlap(files.iter().map(|f| f.agent), dets, |keys| {
        let exports: Vec<_> = files
            .iter()
            .filter(|f| f.agent == Agent::Otlp)
            .copied()
            .collect();
        scan_memory_files(&exports, root, since, until, prices, &mut [keys]);
    });
    scan_memory_files(files, root, since, until, prices, dets)
}

fn scan_memory_files(
    files: &[Memory],
    root: &str,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    prices: &Prices,
    dets: &mut [&mut (dyn Detector + 'static)],
) -> Vec<RootStats> {
    let window = Window {
        since,
        until,
        prices,
    };
    let mut agents: Vec<Agent> = Vec::new();
    for f in files {
        if !agents.contains(&f.agent) {
            agents.push(f.agent);
        }
    }
    agents.sort_by_key(|agent| *agent == Agent::Otlp);
    let mut out = Vec::new();
    let mut earlier = Earlier::default();
    for agent in agents {
        let active: Vec<usize> = (0..dets.len())
            .filter(|&i| dets[i].agents().contains(&agent))
            .collect();
        if active.is_empty() {
            continue;
        }
        for &i in &active {
            dets[i].root(agent, Path::new(root));
        }
        let mut st = RootStats::new(agent, PathBuf::from(root));
        // In the order `scan` reads a folder's files.
        let mut mine: Vec<&Memory> = files.iter().filter(|f| f.agent == agent).collect();
        mine.sort_by_key(|f| Path::new(f.path));
        if agent.claude_shaped() && !agent.is_antigravity() && agent != Agent::Cline {
            mine.sort_by_cached_key(|f| first_time_in(Box::new(f.text.as_bytes())));
        }
        for f in mine {
            st.files += 1;
            // An in-memory transcript cannot fail to read.
            let (reader, rewrite) = memory_reader(f);
            let _ = scan_file(
                prep::Transcript::new(reader, rewrite),
                Path::new(f.path),
                &window,
                dets,
                &active,
                &mut st,
                &mut earlier,
            );
        }
        out.push(st);
    }
    out
}

fn memory_reader(file: &Memory) -> (Box<dyn BufRead>, Option<Rewrite>) {
    let reader: Box<dyn BufRead> = Box::new(file.text.as_bytes());
    if file.agent == Agent::Cline {
        (crate::cline::memory_reader(file.text.as_bytes()), None)
    } else if file.agent == Agent::Otlp {
        let reader = if file.path.ends_with(".json") {
            one_line(reader)
        } else {
            reader
        };
        (reader, Some(Rewrite::Otlp(crate::otlp::Otlp::default())))
    } else {
        (reader, None)
    }
}

/// Stateless line filter a detector can offer for parallel pre-parsing.
#[derive(Clone, Copy)]
pub enum Prefilter {
    /// Identical to `wants`, so workers can decide membership without re-scanning.
    Exact(fn(&Session, &str) -> bool),
    /// A superset of `wants`: matching lines are parsed in parallel, then checked with `wants`.
    Superset(fn(&Session, &str) -> bool),
}

/// Precomputed substring flags for a prepared line so stateful Claude detectors can answer
/// `wants` without copying the raw line text into `raw_buf`.
#[derive(Clone, Copy, Default)]
pub struct LineHints(u8);

impl LineHints {
    pub(crate) const ASSISTANT: u8 = 1 << 1;
    pub(crate) const TOOL_USE: u8 = 1 << 2;
    pub(crate) const TOOL_RESULT: u8 = 1 << 3;
    pub(crate) const COMPACT_BOUNDARY: u8 = 1 << 4;
    pub(crate) const ATTACHMENT: u8 = 1 << 5;
    pub(crate) const API_REQUEST_SHAPE: u8 = 1 << 6;

    pub(crate) fn compute(line: &str) -> Self {
        let mut bits = 0u8;
        if line.contains("\"assistant\"") {
            bits |= Self::ASSISTANT;
        }
        if line.contains("\"tool_use\"") {
            bits |= Self::TOOL_USE;
        }
        if line.contains("\"tool_result\"") {
            bits |= Self::TOOL_RESULT;
        }
        if line.contains("\"compact_boundary\"") {
            bits |= Self::COMPACT_BOUNDARY;
        }
        if line.contains("\"type\":\"attachment\"") {
            bits |= Self::ATTACHMENT;
        }
        if line.contains("\"type\":\"api-request-shape\"") {
            bits |= Self::API_REQUEST_SHAPE;
        }
        Self(bits)
    }

    pub(crate) const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    #[must_use]
    pub(crate) fn has(self, flag: u8) -> bool {
        self.0 & flag != 0
    }
}
