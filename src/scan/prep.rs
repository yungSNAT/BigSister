//! Reading transcripts ahead in parallel batches, and the in-memory and OpenCode scans.

use std::cell::RefCell;
use std::fs::File;
use std::io::{BufRead, Read};
use std::path::Path;

use jiff::Timestamp;
use serde_json::Value;

use super::feed::{
    Feed, claude_model_name, codex_model_line, has_late_model, is_subagent, raw_timestamp,
};
use super::files::{Lines, Open, one_line, open, open_cline, read_error};
use super::prune::{
    ClaudeLineScan, CompactId, SlimAssistant, SlimParse, SlimUsage, parse_slim_assistant,
    parse_slim_user,
};
use super::{Agent, CLAUDE_BLOB_PREFIX, LineHints, Prefilter, RootStats, Session};
use crate::antigravity::Antigravity;
use crate::gemini::{Gemini, Rewrite};
use crate::prices::Prices;

/// Maximum prepared events or raw-buffer bytes per file before falling back to streaming.
pub(super) const MAX_PREP_EVENTS: usize = 65_536;
pub(super) const MAX_PREP_RAW_BYTES: usize = 32 << 20;

/// Why opening or indexing a transcript failed before lines were read.
pub(super) enum OpenError {
    NotZstd,
    Unreadable(String),
}

fn open_err(e: Open) -> OpenError {
    match e {
        Open::NotZstd => OpenError::NotZstd,
        Open::Io(reason) => OpenError::Unreadable(reason),
    }
}

/// The reader and metadata shared by streaming and parallel scans.
pub(super) struct Transcript {
    pub(super) reader: Box<dyn BufRead>,
    pub(super) rewrite: Option<Rewrite>,
    pub(super) subagent: bool,
}

impl Transcript {
    pub(super) fn new(reader: Box<dyn BufRead>, rewrite: Option<Rewrite>) -> Self {
        Self {
            reader,
            rewrite,
            subagent: false,
        }
    }
}

pub(super) fn open_for_agent(
    root: &Path,
    path: &Path,
    agent: Agent,
) -> Result<Transcript, OpenError> {
    if agent == Agent::Cline {
        let (reader, mtime) = open_cline(root, path).map_err(open_err)?;
        return crate::cline::jsonl_reader(reader, mtime)
            .map(|r| Transcript::new(r, None))
            .map_err(OpenError::Unreadable);
    }
    let reader = open(path).map_err(open_err)?;
    match agent {
        Agent::Gemini => {
            let (reader, index) =
                indexed(reader, path, Gemini::index).map_err(OpenError::Unreadable)?;
            return Ok(Transcript {
                reader,
                subagent: index.subagent,
                rewrite: Some(Rewrite::Gemini(index)),
            });
        }
        Agent::Antigravity | Agent::AntigravityCli => indexed(reader, path, Antigravity::index)
            .map(|(r, index)| (r, Some(Rewrite::Antigravity(index))))
            .map_err(OpenError::Unreadable),
        Agent::Cursor => indexed(reader, path, crate::cursor::Cursor::index)
            .map(|(r, index)| (r, Some(Rewrite::Cursor(index))))
            .map_err(OpenError::Unreadable),
        Agent::CopilotCli => indexed(reader, path, crate::copilot_cli::CopilotCli::index)
            .map(|(r, index)| (r, Some(Rewrite::CopilotCli(Box::new(index)))))
            .map_err(OpenError::Unreadable),
        Agent::Qwen => {
            let (reader, subagent) =
                indexed(reader, path, crate::gemini::index_qwen).map_err(OpenError::Unreadable)?;
            return Ok(Transcript {
                reader,
                subagent,
                rewrite: Some(Rewrite::Qwen),
            });
        }
        Agent::Otlp if path.extension().is_some_and(|x| x == "json") => Ok((
            one_line(reader),
            Some(Rewrite::Otlp(crate::otlp::Otlp::default())),
        )),
        Agent::Otlp => Ok((reader, Some(Rewrite::Otlp(crate::otlp::Otlp::default())))),
        _ => Ok((reader, None)),
    }
    .map(|(r, rewrite)| Transcript::new(r, rewrite))
}

pub(super) fn record_open_error(st: &mut RootStats, err: &OpenError) {
    match err {
        OpenError::NotZstd => st.compressed += 1,
        OpenError::Unreadable(reason) => {
            st.files += 1;
            st.count_unreadable(reason.clone());
        }
    }
}

pub(super) struct PrepareOpts<'a> {
    pub(super) agent: Agent,
    pub(super) root: &'a Path,
    pub(super) prefilters: Option<&'a [Prefilter]>,
    pub(super) claude_bits: Option<&'a [(u64, u64)]>,
    pub(super) hints_skip_raw_mask: u64,
    pub(super) api_request_mask: u64,
    pub(super) allow_claude_pruning: bool,
    pub(super) prices: &'a Prices,
    pub(super) max_events: usize,
    pub(super) max_raw_bytes: usize,
    pub(super) antigravity_hierarchy:
        Option<&'a crate::antigravity::summary::AntigravityRootHierarchy>,
}

impl<'a> PrepareOpts<'a> {
    pub(super) fn simple(
        agent: Agent,
        prefilters: Option<&'a [Prefilter]>,
        prices: &'a Prices,
        max_events: usize,
        max_raw_bytes: usize,
    ) -> Self {
        Self {
            agent,
            root: Path::new(""),
            prefilters,
            claude_bits: None,
            hints_skip_raw_mask: 0,
            api_request_mask: 0,
            allow_claude_pruning: false,
            prices,
            max_events,
            max_raw_bytes,
            antigravity_hierarchy: None,
        }
    }
}

pub(super) enum PreparedFile {
    OpenErr(OpenError),
    Empty(u64),
    TooLarge,
    Ready(ReadyFile),
}

pub(super) struct ReadyFile {
    pub(super) session: Session,
    pub(super) bad_lines: u64,
    pub(super) raw_buf: String,
    pub(super) slim: Vec<SlimAssistant>,
    pub(super) events: Vec<PreparedEvent>,
    pub(super) read_err: Option<String>,
    pub(super) has_api_request: bool,
}

pub(super) enum PreparedEvent {
    PiParent(Option<String>),
    Branch(Vec<PreparedEvent>),
    Timestamp(Timestamp),
    SlimUser {
        uuid: Option<CompactId>,
        timestamp: Option<Timestamp>,
    },
    Candidate(Candidate),
}

pub(super) enum ParsedRecord {
    Value(Value),
    Slim(usize),
}

pub(super) struct Candidate {
    pub(super) raw: std::ops::Range<usize>,
    pub(super) raw_ts: Option<Timestamp>,
    pub(super) hints: LineHints,
    pub(super) blob: bool,
    pub(super) codex_model: bool,
    pub(super) exact_mask: u64,
    pub(super) check_mask: u64,
    pub(super) reply: Option<Option<f64>>,
    pub(super) parsed: Option<ParsedRecord>,
}

struct LineScan<'a> {
    blob: bool,
    codex_model: bool,
    exact_mask: u64,
    check_mask: u64,
    claude_model: Option<&'a str>,
    /// No model where `claude_model_name` looks, but a `"model"` key elsewhere.
    late_model: bool,
    claude_scan: Option<ClaudeLineScan>,
    prunable: bool,
}

pub(super) struct Prep<'a> {
    session: Session,
    opts: &'a PrepareOpts<'a>,
    pi: Option<crate::pi::Tree>,
    rewrite: Option<Rewrite>,
    bad_lines: u64,
    raw_buf: String,
    slim: Vec<SlimAssistant>,
    events: Vec<PreparedEvent>,
    event_count: usize,
    retained_bytes: usize,
    has_api_request: bool,
    allow_prune: bool,
    pruned_any: bool,
    has_tool_or_compact: bool,
}

impl<'a> Prep<'a> {
    pub(super) fn new(
        session: Session,
        opts: &'a PrepareOpts<'a>,
        rewrite: Option<Rewrite>,
    ) -> Self {
        Self::with_buffers(session, opts, rewrite, false, PrepBuffers::default())
    }

    fn with_buffers(
        session: Session,
        opts: &'a PrepareOpts<'a>,
        rewrite: Option<Rewrite>,
        allow_prune: bool,
        bufs: PrepBuffers,
    ) -> Self {
        Prep {
            session,
            opts,
            pi: (session.agent == Agent::Pi).then(crate::pi::Tree::default),
            rewrite,
            bad_lines: 0,
            raw_buf: bufs.raw_buf,
            slim: bufs.slim,
            events: bufs.events,
            event_count: 0,
            retained_bytes: 0,
            has_api_request: false,
            allow_prune: allow_prune && opts.allow_claude_pruning && session.agent == Agent::Claude,
            pruned_any: false,
            has_tool_or_compact: false,
        }
    }

    fn over_budget(&self) -> bool {
        self.event_count > self.opts.max_events || self.retained_bytes > self.opts.max_raw_bytes
    }

    pub(super) fn drain_into(&mut self, line: &str, feed: &mut Feed<'_, '_>) {
        self.raw_buf.clear();
        self.slim.clear();
        self.take(line);
        feed.st.bad_lines += std::mem::take(&mut self.bad_lines);
        for event in &self.events {
            feed.apply_event(event, &self.raw_buf, &self.slim);
        }
        self.events.clear();
        self.event_count = 0;
        self.retained_bytes = 0;
    }

    fn take(&mut self, line: &str) {
        if let Some(rewrite) = self.rewrite.as_mut() {
            let mut out = Vec::new();
            self.bad_lines += rewrite.read_scoped(line, &mut out, &mut self.session.subagent);
            for l in &out {
                let mut events = std::mem::take(&mut self.events);
                self.push_line(l, &mut events);
                self.events = events;
            }
            return;
        }
        let Some(tree) = self.pi.as_mut() else {
            let mut events = std::mem::take(&mut self.events);
            self.push_line(line, &mut events);
            self.events = events;
            return;
        };
        if line.is_empty() {
            return;
        }
        let prev_parent = tree.parent.clone();
        let Some(read) = tree.read(line) else {
            self.bad_lines += 1;
            return;
        };
        if tree.parent != prev_parent {
            self.events
                .push(PreparedEvent::PiParent(tree.parent.clone()));
            self.event_count += 1;
        }
        if let Some(path) = read.branch {
            let mut branch = Vec::new();
            for old in &path {
                if self.over_budget() {
                    return;
                }
                self.push_line(old, &mut branch);
            }
            self.events.push(PreparedEvent::Branch(branch));
            self.event_count += 1;
        }
        let mut events = std::mem::take(&mut self.events);
        self.push_line(&read.line, &mut events);
        self.events = events;
    }

    fn match_masks(&self, line: &str, blob: bool) -> (u64, u64) {
        let Some(prefilters) = self.opts.prefilters else {
            return (0, u64::MAX);
        };
        let (mut exact, mut check) = (0u64, 0u64);
        for (slot, pf) in prefilters.iter().enumerate() {
            let bit = 1u64 << slot;
            match *pf {
                Prefilter::Exact(f) => {
                    if f(&self.session, line) {
                        if blob {
                            check |= bit;
                        } else {
                            exact |= bit;
                        }
                    }
                }
                Prefilter::Superset(f) => {
                    if f(&self.session, line) {
                        check |= bit;
                    }
                }
            }
        }
        (exact, check)
    }

    fn match_masks_from_scan(scan_mask: u64, bits_table: &[(u64, u64)]) -> (u64, u64) {
        let (mut exact, mut check) = (0u64, 0u64);
        for (slot, &(eb, cb)) in bits_table.iter().enumerate() {
            let bit = 1u64 << slot;
            if eb != 0 && scan_mask & eb != 0 {
                exact |= bit;
            } else if cb != 0 && scan_mask & cb != 0 {
                check |= bit;
            }
        }
        (exact, check)
    }

    fn is_slim_user(&self, scan: &LineScan<'_>, line: &str) -> bool {
        scan.prunable
            && scan.check_mask == 0
            && scan.claude_model.is_none()
            && !scan.late_model
            && (scan.exact_mask & !self.opts.api_request_mask) == 0
            && scan
                .claude_scan
                .is_some_and(|sc| sc.mask & super::prune::bits::ASSISTANT_Q == 0)
            && !line.contains("$serde_json::private::")
    }

    /// A reply's model where Claude Code writes it, and otherwise whether a later `"model"`
    /// key may name one in the line's parsed record.
    fn claude_model<'l>(
        &self,
        line: &'l str,
        blob: bool,
        claude_scan: Option<ClaudeLineScan>,
    ) -> (Option<&'l str>, bool) {
        if blob || !self.session.agent.claude_shaped() {
            return (None, false);
        }
        let model = claude_scan.map_or_else(|| claude_model_name(line), |sc| sc.model_name(line));
        (model, model.is_none() && has_late_model(line))
    }

    fn push_line(&mut self, line: &str, out: &mut Vec<PreparedEvent>) {
        if line.is_empty() {
            return;
        }
        let blob = self.session.agent == Agent::Claude && line.starts_with(CLAUDE_BLOB_PREFIX);
        if !blob && !line.ends_with('}') {
            self.bad_lines += 1;
            return;
        }
        let claude_scan = (self.session.agent == Agent::Claude
            && !blob
            && (self.opts.claude_bits.is_some() || self.allow_prune))
            .then(|| ClaudeLineScan::scan(line));
        let (exact_mask, check_mask) = match (claude_scan, self.opts.claude_bits) {
            (Some(sc), Some(bits_table)) => Self::match_masks_from_scan(sc.mask, bits_table),
            _ => self.match_masks(line, blob),
        };
        let codex_model = self.session.agent == Agent::Codex && codex_model_line(line);
        let (claude_model, late_model) = self.claude_model(line, blob, claude_scan);
        if (exact_mask | check_mask) == 0 && !codex_model && claude_model.is_none() && !late_model {
            if !blob && push_timestamp(out, line) {
                self.event_count += 1;
            }
            return;
        }
        if self.allow_prune && claude_scan.is_some_and(ClaudeLineScan::has_tool_or_compact) {
            self.has_tool_or_compact = true;
        }
        let scan = LineScan {
            blob,
            codex_model,
            exact_mask,
            check_mask,
            claude_model,
            late_model,
            claude_scan,
            prunable: self.allow_prune
                && !blob
                && claude_scan.is_some_and(ClaudeLineScan::can_prune),
        };
        if self.is_slim_user(&scan, line) {
            self.push_slim_user(line, out);
            return;
        }
        let cand = self.build_candidate(line, scan);
        out.push(PreparedEvent::Candidate(cand));
        self.event_count += 1;
    }

    fn push_slim_user(&mut self, line: &str, out: &mut Vec<PreparedEvent>) {
        self.pruned_any = true;
        if let Some(u) = parse_slim_user(line) {
            self.retained_bytes += u.heap_bytes();
            out.push(PreparedEvent::SlimUser {
                uuid: u.uuid,
                timestamp: u.timestamp,
            });
            self.event_count += 1;
        } else {
            self.bad_lines += 1;
        }
    }

    fn build_candidate(&mut self, line: &str, scan: LineScan<'_>) -> Candidate {
        let parsed = self.parse_record(line, scan.prunable);
        // A model after another key of `message` comes from the record parsed anyway.
        let late = || match parsed.as_ref()? {
            ParsedRecord::Value(v) => v.pointer("/message/model")?.as_str(),
            ParsedRecord::Slim(idx) => self.slim[*idx].model.as_ref().map(CompactId::as_str),
        };
        let reply = scan
            .claude_model
            .or_else(|| {
                scan.late_model
                    .then(late)
                    .flatten()
                    .filter(|m| *m != "<synthetic>")
            })
            .map(|model| self.claude_reply_price(model, line, parsed.as_ref()));
        let hints = if scan.check_mask != 0 && self.session.agent.claude_shaped() && !scan.blob {
            scan.claude_scan
                .map_or_else(|| LineHints::compute(line), ClaudeLineScan::hints)
        } else {
            LineHints::default()
        };
        let skip_raw = scan.check_mask != 0
            && self.session.agent.claude_shaped()
            && !scan.blob
            && !hints.has(LineHints::TOOL_RESULT)
            && (scan.check_mask & !self.opts.hints_skip_raw_mask) == 0;
        let (raw, raw_ts) = if scan.check_mask != 0 && !skip_raw {
            let start = self.raw_buf.len();
            self.raw_buf.push_str(line);
            self.retained_bytes += line.len();
            (start..self.raw_buf.len(), None)
        } else {
            if matches!(parsed, Some(ParsedRecord::Value(_))) {
                self.retained_bytes += line.len();
            }
            let ts = (scan.exact_mask == 0 && reply.is_none())
                .then(|| raw_timestamp(line))
                .flatten();
            (0..0, ts)
        };
        Candidate {
            raw,
            raw_ts,
            hints,
            blob: scan.blob,
            codex_model: scan.codex_model,
            exact_mask: scan.exact_mask,
            check_mask: scan.check_mask,
            reply,
            parsed,
        }
    }

    fn parse_record(&mut self, line: &str, prunable: bool) -> Option<ParsedRecord> {
        if !line.ends_with('}') {
            return None;
        }
        if prunable && !self.has_tool_or_compact {
            match parse_slim_assistant(line) {
                SlimParse::Parsed(a) => {
                    self.pruned_any = true;
                    self.retained_bytes += a.heap_bytes();
                    let idx = self.slim.len();
                    self.slim.push(a);
                    return Some(ParsedRecord::Slim(idx));
                }
                SlimParse::Invalid => return None,
                SlimParse::Fallback => {}
            }
        }
        let v = serde_json::from_str::<Value>(line).ok()?;
        if v.get("type").and_then(Value::as_str) == Some("api-request") {
            self.has_api_request = true;
        }
        Some(ParsedRecord::Value(v))
    }

    fn claude_reply_price(
        &self,
        model: &str,
        line: &str,
        parsed: Option<&ParsedRecord>,
    ) -> Option<f64> {
        let ts = match parsed {
            Some(ParsedRecord::Value(v)) => v
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(crate::time::parse_ts),
            Some(ParsedRecord::Slim(idx)) => self.slim[*idx].timestamp,
            None => super::feed::raw_timestamp(line),
        };
        let provenance = if ts.is_some() {
            crate::detectors::codex_usage::TimestampProvenance::Event
        } else {
            crate::detectors::codex_usage::TimestampProvenance::Unknown
        };
        self.opts.prices.usd_per_mtok_at(model, ts, provenance, || {
            parsed.and_then(|p| match p {
                ParsedRecord::Value(v) => crate::detectors::startup::input_tokens(v),
                ParsedRecord::Slim(idx) => self.slim[*idx]
                    .usage
                    .as_ref()
                    .and_then(SlimUsage::input_tokens),
            })
        })
    }
}

fn push_timestamp(out: &mut Vec<PreparedEvent>, line: &str) -> bool {
    let Some(t) = raw_timestamp(line) else {
        return false;
    };
    match out.last_mut() {
        Some(PreparedEvent::Timestamp(prev)) => {
            *prev = t;
            false
        }
        _ => {
            out.push(PreparedEvent::Timestamp(t));
            true
        }
    }
}

#[derive(Default)]
pub(super) struct PrepBuffers {
    pub(super) raw_buf: String,
    pub(super) slim: Vec<SlimAssistant>,
    pub(super) events: Vec<PreparedEvent>,
}

impl PrepBuffers {
    fn reset_for_reuse(&mut self) {
        self.raw_buf.clear();
        self.slim.clear();
        self.events.clear();
        self.raw_buf.shrink_to(1 << 20);
        self.slim.shrink_to(4096);
        self.events.shrink_to(8192);
    }
}

thread_local! {
    static FILE_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(super) fn prepare_file(path: &Path, opts: &PrepareOpts<'_>) -> PreparedFile {
    prepare_file_inner(
        path,
        opts,
        opts.allow_claude_pruning,
        PrepBuffers::default(),
    )
}

pub(super) fn prepare_file_with_bufs(
    path: &Path,
    opts: &PrepareOpts<'_>,
    mut bufs: PrepBuffers,
) -> PreparedFile {
    bufs.reset_for_reuse();
    prepare_file_inner(path, opts, opts.allow_claude_pruning, bufs)
}

fn prepare_plain_str(
    path: &Path,
    opts: &PrepareOpts<'_>,
    allow_prune: bool,
    bufs: PrepBuffers,
    text: &str,
    known_child: bool,
) -> PreparedFile {
    let mut iter = text.split('\n');
    let first = iter
        .next()
        .unwrap_or("")
        .trim_start_matches('\u{feff}')
        .trim_end();
    let rewrite = (opts.agent == Agent::Qwen).then_some(Rewrite::Qwen);
    let session = Session {
        agent: opts.agent,
        subagent: known_child || is_subagent(opts.agent, path, first),
    };
    let mut prep = Prep::with_buffers(session, opts, rewrite, allow_prune, bufs);
    prep.take(first);
    let session = prep.session;
    for line in iter {
        if prep.over_budget() {
            return PreparedFile::TooLarge;
        }
        prep.take(line.trim_end());
        if prep.session.subagent != session.subagent {
            break;
        }
    }
    if prep.over_budget() {
        return PreparedFile::TooLarge;
    }
    // A late parent record can change earlier prefilter decisions. Replay once
    // from the bounded buffer with the child's scope known from the start.
    if prep.session.subagent != session.subagent || (prep.has_api_request && prep.pruned_any) {
        let mut reused = PrepBuffers {
            raw_buf: prep.raw_buf,
            slim: prep.slim,
            events: prep.events,
        };
        reused.reset_for_reuse();
        return prepare_plain_str(path, opts, false, reused, text, prep.session.subagent);
    }
    PreparedFile::Ready(ReadyFile {
        session,
        bad_lines: prep.bad_lines,
        raw_buf: prep.raw_buf,
        slim: prep.slim,
        events: prep.events,
        read_err: None,
        has_api_request: prep.has_api_request,
    })
}

fn try_read_plain_file(
    path: &Path,
    opts: &PrepareOpts<'_>,
    allow_prune: bool,
    bufs: PrepBuffers,
) -> Result<PreparedFile, PrepBuffers> {
    if !matches!(
        opts.agent,
        Agent::Claude | Agent::Codex | Agent::Pi | Agent::Qwen
    ) || path.extension().is_some_and(|x| x == "zst")
    {
        return Err(bufs);
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return Ok(PreparedFile::OpenErr(OpenError::Unreadable(format!(
                "a file cannot be opened: {e}"
            ))));
        }
    };
    let max_file = opts.max_raw_bytes.min(crate::scan::MAX_LINE as usize - 1);
    let meta = match file.metadata() {
        Ok(m) if m.is_file() && m.len() <= max_file as u64 => m,
        _ => return Err(bufs),
    };
    let limit = (max_file + 1) as u64;
    let hint_len = usize::try_from(meta.len()).unwrap_or(0).saturating_add(1);
    FILE_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.reserve(hint_len);
        let res = if (&mut file).take(limit).read_to_end(&mut buf).is_ok()
            && (buf.len() as u64) < limit
            && let Ok(text) = std::str::from_utf8(buf.strip_suffix(b"\n").unwrap_or(&buf))
        {
            Ok(if buf.is_empty() {
                PreparedFile::Empty(0)
            } else {
                prepare_plain_str(path, opts, allow_prune, bufs, text, false)
            })
        } else {
            Err(bufs)
        };
        buf.clear();
        buf.shrink_to(1 << 20);
        res
    })
}

fn prepare_file_inner(
    path: &Path,
    opts: &PrepareOpts<'_>,
    allow_prune: bool,
    bufs: PrepBuffers,
) -> PreparedFile {
    let bufs = match try_read_plain_file(path, opts, allow_prune, bufs) {
        Ok(done) => return done,
        Err(bufs) => bufs,
    };
    let transcript = match open_for_agent(opts.root, path, opts.agent) {
        Ok(transcript) => transcript,
        Err(err) => return PreparedFile::OpenErr(err),
    };
    let mut lines = Lines::new(transcript.reader);
    let first = match lines.next_line() {
        Ok(Some(line)) => line.trim_start_matches('\u{feff}').trim_end().to_owned(),
        Ok(None) => return PreparedFile::Empty(lines.over_long),
        Err(e) => return PreparedFile::OpenErr(OpenError::Unreadable(read_error(&e))),
    };
    let subagent = if opts.agent.is_antigravity() {
        opts.antigravity_hierarchy
            .is_some_and(|h| h.is_subagent_path(opts.root, path))
    } else {
        transcript.subagent || is_subagent(opts.agent, path, &first)
    };
    let session = Session {
        agent: opts.agent,
        subagent,
    };
    let mut prep = Prep::with_buffers(session, opts, transcript.rewrite, allow_prune, bufs);
    prep.take(&first);
    let read_err = loop {
        if prep.over_budget() {
            return PreparedFile::TooLarge;
        }
        match lines.next_line() {
            Ok(Some(line)) => prep.take(line.trim_end()),
            Ok(None) => break None,
            Err(e) => break Some(read_error(&e)),
        }
    };
    if prep.has_api_request && prep.pruned_any {
        return prepare_file_inner(path, opts, false, PrepBuffers::default());
    }
    prep.bad_lines += lines.over_long;
    PreparedFile::Ready(ReadyFile {
        session,
        bad_lines: prep.bad_lines,
        raw_buf: prep.raw_buf,
        slim: prep.slim,
        events: prep.events,
        read_err,
        has_api_request: prep.has_api_request,
    })
}

/// Indexes file `path` from `reader` with `note`, then opens it again for the second pass,
/// or says why either cannot be read.
pub(super) fn indexed<T: Default>(
    reader: Box<dyn BufRead>,
    path: &Path,
    note: fn(&mut T, &str),
) -> Result<(Box<dyn BufRead>, T), String> {
    let mut lines = Lines::new(reader);
    let mut index = T::default();
    while let Some(line) = lines.next_line().map_err(|e| read_error(&e))? {
        note(&mut index, &line);
    }
    let reader = open(path).map_err(|e| match e {
        Open::Io(reason) => reason,
        Open::NotZstd => "it changed whilst it was read".to_owned(),
    })?;
    Ok((reader, index))
}
