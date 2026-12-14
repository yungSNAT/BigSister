//! Feeding one transcript's records to the detectors.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead};
use std::path::Path;

use jiff::Timestamp;
use serde_json::Value;

use super::files::Lines;
use super::prep::{ParsedRecord, Prep, PrepareOpts, PreparedEvent};
use super::prune::{CompactId, SlimAssistant, SlimRecord};
use super::{Agent, Detector, LineHints, Prefilter, Record, RootStats, Session};
use crate::detectors::codex_usage::TimestampProvenance;
use crate::gemini::Rewrite;
use crate::prices::Prices;
use crate::time::parse_ts;

/// What every transcript of a scan is read against.
pub(super) struct Window<'a> {
    /// `None` starts the window after every instant.
    pub(super) since: Option<Timestamp>,
    /// Exclusive upper bound, or `None` for open-ended scans.
    pub(super) until: Option<Timestamp>,
    pub(super) prices: &'a Prices,
}

/// The `uuid` of each Claude Code or pi record parsed in an earlier file, and the message
/// id of each Claude Code reply. Gemini CLI, Qwen Code and OpenCode sessions do not copy
/// records across files and use per-session short IDs such as `g-0`, so they are not
/// stored or checked here.
#[derive(Default)]
pub(super) struct Earlier {
    /// Claude Code's, all together: a resumed session does not name the file it copies.
    claude: HashSet<CompactId>,
    /// Claude Code's reply message ids: a reply's block can be written again in another
    /// file under a new uuid.
    replies: HashSet<CompactId>,
    /// pi's, by session file name: a fork's header names the file it copies, whose own
    /// uuids include those it copied in turn.
    pi: HashMap<String, HashSet<CompactId>>,
}

impl Earlier {
    /// Holds the `uuids` and reply message ids `replies` of `agent`'s file `path`, draining
    /// the caller's scratch sets so their backing allocations can be reused.
    pub(super) fn extend_drain(
        &mut self,
        agent: Agent,
        path: &Path,
        uuids: &mut HashSet<CompactId>,
        replies: &mut HashSet<CompactId>,
    ) {
        match agent {
            Agent::Claude => {
                self.claude.extend(uuids.drain());
                self.replies.extend(replies.drain());
            }
            Agent::Pi => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.pi.insert(name.into_owned(), std::mem::take(uuids));
                replies.clear();
            }
            Agent::Codex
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
            | Agent::Otlp => {
                uuids.clear();
                replies.clear();
            }
        }
    }

    /// Holds the `uuids` and reply message ids `replies` of `agent`'s file `path`, once it
    /// is read.
    pub(super) fn add(
        &mut self,
        agent: Agent,
        path: &Path,
        mut uuids: HashSet<CompactId>,
        mut replies: HashSet<CompactId>,
    ) {
        self.extend_drain(agent, path, &mut uuids, &mut replies);
    }
}

/// Reads a transcript from `reader`, each line through `rewrite` for an agent whose lines
/// are rewritten into Claude Code records.
#[expect(
    clippy::too_many_arguments,
    reason = "the transcript's reader, rewrite and path, and the scan's state"
)]
pub(super) fn scan_file(
    reader: Box<dyn BufRead>,
    rewrite: Option<Rewrite>,
    path: &Path,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) -> io::Result<()> {
    let mut lines = Lines::new(reader);
    let Some(first) = lines.next_line()? else {
        st.bad_lines += lines.over_long;
        return Ok(());
    };
    let first = first.trim_start_matches('\u{feff}').trim_end().to_owned();
    let agent = st.agent;
    let subagent = if agent.is_antigravity() {
        st.antigravity_hierarchy
            .as_ref()
            .is_some_and(|h| h.is_subagent_path(&st.root, path))
    } else {
        is_subagent(agent, path, &first)
    };
    let session = Session { agent, subagent };
    let prefilters: Option<Vec<Prefilter>> = (active.len() <= 64)
        .then(|| active.iter().map(|&i| dets[i].prefilter()).collect())
        .flatten();
    for &i in active {
        dets[i].begin(&session);
    }
    let opts = PrepareOpts::simple(
        agent,
        prefilters.as_deref(),
        window.prices,
        usize::MAX,
        usize::MAX,
    );
    let mut prep = Prep::new(session, &opts, rewrite);
    let mut feed = Feed::new(session, window, earlier, dets, active, st);
    prep.drain_into(&first, &mut feed);
    let result = loop {
        if feed.active.iter().all(|&i| feed.dets[i].done(&session)) {
            break Ok(());
        }
        match lines.next_line() {
            Ok(Some(line)) => prep.drain_into(line.trim_end(), &mut feed),
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    let over_long = seek_window(&mut lines, &mut feed, result.is_ok());
    let (uuids, replies) = feed.finish(over_long, None);
    earlier.add(agent, path, uuids, replies);
    result
}

/// Reads the rest of a file its detectors stopped early, such as `startup` at a session
/// that began before the window, only for a record time in the window, so that the file
/// still counts as holding records in the window, when `seek` allows. Returns the lines
/// skipped for length before it, which are the file's.
fn seek_window(lines: &mut Lines, feed: &mut Feed<'_, '_>, seek: bool) -> u64 {
    let over_long = lines.over_long;
    while seek && !feed.saw_record {
        let Ok(Some(line)) = lines.next_line() else {
            break;
        };
        feed.saw_record = raw_timestamp(&line).is_some_and(|t| feed.covers(Some(t)));
    }
    over_long
}

// shortcut: a Claude subagent is told apart by its `subagents` folder and a Codex one
// by `parent_thread_id` in its first record, as both agents lay them out in November
// 2026. A layout change makes subagents count as main sessions; a record field naming
// the parent would be the upgrade. pi, Gemini CLI and Qwen Code sessions count as main
// sessions: Gemini CLI's subagent header field and Qwen Code's parent record are unread.
pub(super) fn is_subagent(agent: Agent, path: &Path, first: &str) -> bool {
    match agent {
        Agent::Claude => path.components().any(|c| c.as_os_str() == "subagents"),
        Agent::Codex => serde_json::from_str::<Value>(first).is_ok_and(|v| {
            v.pointer("/payload/parent_thread_id")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty())
        }),
        Agent::Pi
        | Agent::Gemini
        | Agent::Qwen
        | Agent::Cursor
        | Agent::CopilotCli
        | Agent::CopilotVscode
        | Agent::CopilotApp
        | Agent::Otlp => false,
        Agent::OpenCode | Agent::Cline | Agent::Antigravity | Agent::AntigravityCli => {
            serde_json::from_str::<Value>(first)
                .is_ok_and(|v| v.get("subagent") == Some(&Value::Bool(true)))
        }
    }
}

pub(super) struct Feed<'a, 'b> {
    session: Session,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    prices: &'a Prices,
    last_time: Option<Timestamp>,
    /// Whether a record's time in the file fell in the window.
    saw_record: bool,
    /// The model the latest Codex `turn_context` names, if any.
    codex_model: Option<String>,
    /// The `uuid` of each Claude record parsed so far in the file.
    uuids: HashSet<CompactId>,
    /// The message id of each Claude Code reply parsed so far in the file.
    replies: HashSet<CompactId>,
    earlier: &'a Earlier,
    /// A pi session's parent file name, when its header named one.
    pi_parent: Option<String>,
    /// Whether the lines fed are a pi path given again, which count nowhere.
    replaying: bool,
    dets: &'a mut [&'b mut (dyn Detector + 'static)],
    active: &'a [usize],
    wanting_buf: Vec<usize>,
    skip_api_request_detectors: bool,
    pub(super) st: &'a mut RootStats,
}

impl<'a, 'b> Feed<'a, 'b> {
    #[expect(
        clippy::too_many_arguments,
        reason = "reuses feed scratch sets across files"
    )]
    pub(super) fn with_scratch(
        session: Session,
        window: &Window<'a>,
        earlier: &'a Earlier,
        dets: &'a mut [&'b mut (dyn Detector + 'static)],
        active: &'a [usize],
        st: &'a mut RootStats,
        uuids: HashSet<CompactId>,
        replies: HashSet<CompactId>,
    ) -> Self {
        Feed {
            session,
            since: window.since,
            until: window.until,
            prices: window.prices,
            last_time: None,
            saw_record: false,
            codex_model: None,
            uuids,
            replies,
            earlier,
            pi_parent: None,
            replaying: false,
            dets,
            active,
            wanting_buf: Vec::with_capacity(active.len()),
            skip_api_request_detectors: false,
            st,
        }
    }

    pub(super) fn new(
        session: Session,
        window: &Window<'a>,
        earlier: &'a Earlier,
        dets: &'a mut [&'b mut (dyn Detector + 'static)],
        active: &'a [usize],
        st: &'a mut RootStats,
    ) -> Self {
        Self::with_scratch(
            session,
            window,
            earlier,
            dets,
            active,
            st,
            HashSet::new(),
            HashSet::new(),
        )
    }

    pub(super) fn set_skip_api_request_detectors(&mut self, skip: bool) {
        self.skip_api_request_detectors = skip;
    }

    /// Notes the time of the latest record read.
    fn at(&mut self, t: Timestamp) {
        self.last_time = Some(t);
        self.saw_record |= self.in_window();
    }

    fn in_window(&self) -> bool {
        self.covers(self.last_time)
    }

    /// Whether time `t` falls in the window.
    fn covers(&self, t: Option<Timestamp>) -> bool {
        let after_since = self.since.zip(t).is_some_and(|(s, t)| t >= s);
        let before_until = self.until.zip(t).is_none_or(|(u, t)| t < u);
        after_since && before_until
    }

    pub(super) fn apply_event(
        &mut self,
        event: &PreparedEvent,
        raw_buf: &str,
        slim_buf: &[SlimAssistant],
    ) {
        match event {
            PreparedEvent::PiParent(parent) => self.pi_parent = parent.clone(),
            PreparedEvent::Branch(path) => {
                for &i in self.active {
                    self.dets[i].branch(&self.session);
                }
                self.replaying = true;
                for ev in path {
                    self.apply_event(ev, raw_buf, slim_buf);
                }
                self.replaying = false;
            }
            PreparedEvent::Timestamp(t) => self.at(*t),
            PreparedEvent::SlimUser { uuid, timestamp } => {
                if let Some(id) = uuid
                    && !self.uuids.insert(id.clone())
                {
                    return;
                }
                if let Some(t) = *timestamp {
                    self.at(t);
                }
            }
            PreparedEvent::Candidate(c) => {
                let raw = &raw_buf[c.raw.clone()];
                self.fill_wanting(raw, c.hints, c.blob, c.exact_mask, c.check_mask);
                if c.blob && self.wanting_buf.is_empty() {
                    return;
                }
                if c.codex_model
                    && let Some(ParsedRecord::Value(value)) = c.parsed.as_ref()
                {
                    self.codex_model(value);
                }
                if self.wanting_buf.is_empty() && c.reply.is_none() {
                    if let Some(t) = c.raw_ts.or_else(|| raw_timestamp(raw)) {
                        self.at(t);
                    }
                    return;
                }
                match c.parsed.as_ref() {
                    Some(ParsedRecord::Value(value)) => self.dispatch_value(value, c.reply),
                    Some(ParsedRecord::Slim(idx)) => self.dispatch_slim(&slim_buf[*idx], c.reply),
                    None => self.st.bad_lines += 1,
                }
            }
        }
    }

    fn dispatch_value(&mut self, value: &Value, reply: Option<Option<f64>>) {
        let Some(copied) = self.copied(value) else {
            return;
        };
        if let Some(t) = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts)
        {
            self.at(t);
        }
        let in_window = !copied && self.in_window();
        // A reply reads the results before it; a copy of one reads nothing.
        if let Some(price) = reply
            && !copied
        {
            self.read_by(price, in_window);
        }
        let rec = Record { value, in_window };
        for &i in &self.wanting_buf {
            if self.skip_api_request_detectors && self.dets[i].needs_api_request() {
                continue;
            }
            self.dets[i].record(&self.session, &rec);
        }
    }

    fn dispatch_slim(&mut self, slim: &SlimAssistant, reply: Option<Option<f64>>) {
        let Some(copied) = self.copied_slim(slim) else {
            return;
        };
        if let Some(t) = slim.timestamp {
            self.at(t);
        }
        let in_window = !copied && self.in_window();
        if let Some(price) = reply
            && !copied
        {
            self.read_by(price, in_window);
        }
        let rec = SlimRecord {
            data: slim,
            in_window,
        };
        for &i in &self.wanting_buf {
            if self.skip_api_request_detectors && self.dets[i].needs_api_request() {
                continue;
            }
            self.dets[i].record_slim(&self.session, &rec);
        }
    }

    fn copied_slim(&mut self, slim: &SlimAssistant) -> Option<bool> {
        let Some(uuid) = slim.uuid.as_ref() else {
            return Some(false);
        };
        if !self.uuids.insert(uuid.clone()) {
            return None;
        }
        let reply = slim.msg_id.as_ref().filter(|_| slim.is_assistant);
        if let Some(id) = reply {
            self.replies.insert(id.clone());
        }
        Some(
            self.earlier.claude.contains(uuid)
                || reply.is_some_and(|id| self.earlier.replies.contains(id)),
        )
    }

    pub(super) fn finish(
        mut self,
        extra_bad: u64,
        read_err: Option<&str>,
    ) -> (HashSet<CompactId>, HashSet<CompactId>) {
        self.st.bad_lines += extra_bad;
        self.st.files_with_records += u64::from(self.saw_record);
        // A Codex turn's model reads its results; a Claude result no reply read stays
        // unpriced.
        if self.session.agent == Agent::Codex {
            self.read_by(self.codex_price(None, || None), self.in_window());
        }
        for &i in self.active {
            self.dets[i].end(&self.session);
        }
        if let Some(reason) = read_err {
            self.st.count_unreadable(reason.to_owned());
        }
        (self.uuids, self.replies)
    }

    /// Fills `self.wanting_buf` with the active detectors that want `line`; a request
    /// blob goes only to those that read request blobs.
    fn fill_wanting(
        &mut self,
        line: &str,
        hints: LineHints,
        blob: bool,
        exact_mask: u64,
        check_mask: u64,
    ) {
        self.wanting_buf.clear();
        for (slot, &i) in self.active.iter().enumerate() {
            let exact = slot < 64 && exact_mask & (1u64 << slot) != 0;
            let check = slot >= 64 || check_mask & (1u64 << slot) != 0;
            if exact {
                self.wanting_buf.push(i);
            } else if check && (!blob || self.dets[i].reads_request_blobs()) {
                let wanted = if !blob && self.session.agent.claude_shaped() {
                    self.dets[i]
                        .wants_hints(&self.session, hints)
                        .unwrap_or_else(|| self.dets[i].wants(&self.session, line))
                } else {
                    self.dets[i].wants(&self.session, line)
                };
                if wanted {
                    self.wanting_buf.push(i);
                }
            }
        }
    }

    /// Whether a parsed record copies an earlier file's record, or `None` when it
    /// repeats one of this file's. Only Claude Code and pi carry cross-file copies:
    /// Claude Code can write a record again later in its file with the same uuid (skipped),
    /// start a resumed session's file with copies of an earlier file's records, or write a
    /// reply's block in another file under a new uuid; pi forks copy the file named in
    /// their header, or replay a branch path within a file. Gemini CLI, Qwen Code and
    /// OpenCode never copy across files, so their per-session short IDs never collide.
    fn copied(&mut self, value: &Value) -> Option<bool> {
        if self.replaying {
            return Some(true);
        }
        if !matches!(self.session.agent, Agent::Claude | Agent::Pi) {
            return Some(false);
        }
        let Some(uuid) = value.get("uuid").and_then(Value::as_str) else {
            return Some(false);
        };
        let uuid_id = CompactId::from_str(uuid);
        if !self.uuids.insert(uuid_id.clone()) {
            return None;
        }
        Some(if self.session.agent == Agent::Pi {
            self.pi_parent
                .as_deref()
                .and_then(|name| self.earlier.pi.get(name))
                .is_some_and(|uuids| uuids.contains(&uuid_id))
        } else {
            let reply = value
                .pointer("/message/id")
                .and_then(Value::as_str)
                .filter(|_| value.get("type").and_then(Value::as_str) == Some("assistant"))
                .map(CompactId::from_str);
            if let Some(id) = &reply {
                self.replies.insert(id.clone());
            }
            self.earlier.claude.contains(&uuid_id)
                || reply
                    .as_ref()
                    .is_some_and(|id| self.earlier.replies.contains(id))
        })
    }

    fn read_by(&mut self, usd_per_mtok: Option<f64>, in_window: bool) {
        for &i in self.active {
            self.dets[i].read_by(&self.session, usd_per_mtok, in_window);
        }
    }

    fn codex_model(&mut self, v: &Value) {
        let in_window = self.in_window();
        let event_ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts);
        match v.get("type").and_then(Value::as_str) {
            // Codex writes a model call's usage as the call completes, so the call
            // read the results before it, in a prompt of `input_tokens`.
            //
            // shortcut: a tool can finish whilst the call that asked for it is
            // still writing, so its result comes before that call's usage record
            // and is priced at a prompt that lacks it (6 of 92,410 results in
            // 895 real rollouts in November 2026). Only a tier boundary between
            // the 2 prompts changes the price; pairing each result's call_id
            // with the call that made it would be the upgrade.
            Some("token_usage_record") => {
                let price = self.codex_price(event_ts, || {
                    v.pointer("/payload/usage/input_tokens")
                        .and_then(Value::as_u64)
                });
                self.read_by(price, in_window);
            }
            Some("turn_context") => {
                let ended = self.codex_price(None, || None);
                self.read_by(ended, in_window);
                self.codex_model = v
                    .pointer("/payload/model")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            _ => {}
        }
    }

    /// The price of the current Codex turn's model, for a call whose prompt size
    /// `prompt_tokens` gives.
    fn codex_price(
        &self,
        event_ts: Option<Timestamp>,
        prompt_tokens: impl FnOnce() -> Option<u64>,
    ) -> Option<f64> {
        let (ts, provenance) = match event_ts {
            Some(ts) => (Some(ts), TimestampProvenance::Event),
            None => match self.last_time {
                Some(ts) => (Some(ts), TimestampProvenance::StreamPrevious),
                None => (None, TimestampProvenance::Unknown),
            },
        };
        self.prices
            .usd_per_mtok_at(self.codex_model.as_deref()?, ts, provenance, prompt_tokens)
    }
}

pub(super) fn claude_model_name(line: &str) -> Option<&str> {
    const KEY: &str = "\"message\":{\"model\":\"";
    match line.find(KEY) {
        Some(at) => real_model(line[at + KEY.len()..].split('"').next().unwrap_or("")),
        None => message_model(line),
    }
}

/// `message.model` when another key or a space comes before it, read by parsing the line:
/// Claude Code writes `model` first, but other writers order and space keys as they like.
pub(super) fn message_model(line: &str) -> Option<&str> {
    type Object<'a> = HashMap<&'a str, &'a serde_json::value::RawValue>;
    if !line.contains("\"model\"") {
        return None;
    }
    let record: Object<'_> = serde_json::from_str(line).ok()?;
    let message: Object<'_> = serde_json::from_str(record.get("message")?.get()).ok()?;
    real_model(serde_json::from_str(message.get("model")?.get()).ok()?)
}

/// Claude Code writes a synthetic reply itself; no model read anything.
pub(super) fn real_model(model: &str) -> Option<&str> {
    (model != "<synthetic>").then_some(model)
}

pub(super) fn codex_model_line(line: &str) -> bool {
    line.contains("\"type\":\"turn_context\"") || line.contains("\"type\":\"token_usage_record\"")
}

/// A record's top-level `timestamp`, read without parsing the line: Codex writes
/// it as the first key, Claude near the end after the message.
///
/// shortcut: in a Claude line, a nested object after the top-level key that has its
/// own `timestamp` is read instead. Only records without a timestamp of their own
/// take this time; parsing every line would be exact but slower.
pub(super) fn raw_timestamp(line: &str) -> Option<Timestamp> {
    const KEY: &str = "\"timestamp\":\"";
    let at = if line.strip_prefix('{').is_some_and(|r| r.starts_with(KEY)) {
        1
    } else {
        line.rfind(KEY)?
    };
    let rest = &line[at + KEY.len()..];
    parse_ts(&rest[..rest.find('"')?])
}
