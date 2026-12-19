//! Files written by 2 or more distinct sessions during overlapping wall-clock intervals.
//!
//! Tracks each session's `[first_write, last_write]` interval per canonicalised path and
//! flags only files whose per-session write intervals intersect across at least 2 distinct
//! sessions. Sequential handoffs and edits within a single session never trigger.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use super::{codex_call_line, compaction, tool_uses};
use crate::report::{Opts, Section, Table, display_path};
use crate::scan::{Agent, Detector, Prefilter, Record, Session};
use crate::shell::normalise_path;
use crate::time::parse_ts;

const AGENT_COLUMNS: [&str; 4] = ["agents", "contested_files", "writes", "overlap_secs"];
const PATH_COLUMNS: [&str; 5] = ["path", "sessions", "writes", "overlap_secs", "agents"];

const WRITE_AGENTS: &[Agent] = &[
    Agent::Claude,
    Agent::Codex,
    Agent::Pi,
    Agent::OpenCode,
    Agent::Gemini,
    Agent::Qwen,
    Agent::Antigravity,
    Agent::AntigravityCli,
    Agent::Cline,
    Agent::Cursor,
    Agent::CopilotCli,
    Agent::CopilotVscode,
    Agent::CopilotApp,
    Agent::OpenClaw,
];

struct SessionWrite {
    agent: Agent,
    first: Timestamp,
    last: Timestamp,
    writes: u64,
}

/// Files written concurrently by 2 or more distinct sessions.
#[derive(Default)]
pub struct Contested {
    /// Latest absolute working directory recorded for the active session, if any.
    cwd: Option<String>,
    /// Active session's `(first_write, last_write, write_count)` by canonicalised path.
    current: HashMap<String, (Timestamp, Timestamp, u64)>,
    /// Completed per-session write intervals by canonicalised path.
    by_path: BTreeMap<String, Vec<SessionWrite>>,
}

fn contested_prefilter(s: &Session, line: &str) -> bool {
    if s.agent == Agent::Codex {
        codex_call_line(line)
            || line.contains("\"session_meta\"")
            || line.contains("\"turn_context\"")
    } else {
        line.contains("\"tool_use\"") || line.contains("\"cwd\"")
    }
}

fn is_drive_prefix(norm: &str) -> bool {
    norm.len() >= 2 && norm.as_bytes()[0].is_ascii_alphabetic() && norm.as_bytes()[1] == b':'
}

fn is_absolute_norm(norm: &str) -> bool {
    norm.starts_with('/') || (is_drive_prefix(norm) && norm.as_bytes().get(2) == Some(&b'/'))
}

fn is_drive_relative(norm: &str) -> bool {
    is_drive_prefix(norm) && norm.as_bytes().get(2) != Some(&b'/')
}

/// Lexically canonicalises an already-normalised absolute path, returning `None` for non-absolute
/// paths. When `allow_root` is true, `/` and `c:/` are preserved (for working directories); when
/// false, root-only paths return `None` so directories themselves are never flagged as file writes.
fn canonical_abs(norm: &str, allow_root: bool) -> Option<String> {
    if !is_absolute_norm(norm) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    let mut drive: Option<&str> = None;
    for (idx, seg) in norm.split('/').enumerate() {
        if idx == 0 && is_drive_prefix(seg) && seg.len() == 2 {
            drive = Some(seg);
            continue;
        }
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(seg),
        }
    }
    if parts.is_empty() {
        if !allow_root {
            return None;
        }
        return Some(match drive {
            Some(d) => format!("{d}/"),
            None => "/".to_owned(),
        });
    }
    Some(match drive {
        Some(d) => format!("{d}/{}", parts.join("/")),
        None => format!("/{}", parts.join("/")),
    })
}

fn canonical_cwd(raw: &str) -> Option<String> {
    let norm = normalise_path(raw);
    canonical_abs(&norm, true)
}

/// Resolves `path` to a canonical absolute file path, joining relative paths against `cwd`.
/// Drive-relative Windows paths (`c:foo`) and relative paths without an absolute `cwd` return
/// empty so distinct repositories never collide.
fn resolve_path(path: &str, cwd: Option<&str>) -> String {
    let norm = normalise_path(path);
    if norm.is_empty() || is_drive_relative(&norm) {
        return String::new();
    }
    if is_absolute_norm(&norm) {
        return canonical_abs(&norm, false).unwrap_or_default();
    }
    let Some(base) = cwd else {
        return String::new();
    };
    let joined = if base.ends_with('/') {
        format!("{base}{norm}")
    } else {
        format!("{base}/{norm}")
    };
    canonical_abs(&joined, false).unwrap_or_default()
}

impl Contested {
    fn update_cwd(&mut self, s: &Session, r: &Record<'_>) {
        let field = if s.agent == Agent::Codex {
            r.value.get("payload").and_then(|p| p.get("cwd"))
        } else {
            r.value.get("cwd")
        };
        if let Some(val) = field
            && !val.is_null()
        {
            self.cwd = val.as_str().and_then(canonical_cwd);
        }
    }

    fn note_write(&mut self, path: &str, at: Timestamp, block_cwd: Option<&Value>) {
        let resolved_block_cwd;
        let base = if let Some(val) = block_cwd.filter(|v| !v.is_null()) {
            resolved_block_cwd = val.as_str().and_then(canonical_cwd);
            resolved_block_cwd.as_deref()
        } else {
            self.cwd.as_deref()
        };
        let key = resolve_path(path, base);
        if key.is_empty() {
            return;
        }
        self.current
            .entry(key)
            .and_modify(|(first, last, count)| {
                if at < *first {
                    *first = at;
                }
                if at > *last {
                    *last = at;
                }
                *count += 1;
            })
            .or_insert((at, at, 1));
    }

    fn flush_session(&mut self, agent: Agent) {
        for (path, (first, last, writes)) in self.current.drain() {
            self.by_path.entry(path).or_default().push(SessionWrite {
                agent,
                first,
                last,
                writes,
            });
        }
    }

    fn findings(&self) -> Vec<(usize, u64, &str, i64, String)> {
        let mut out = Vec::new();
        for (path, sessions) in &self.by_path {
            if sessions.len() < 2 {
                continue;
            }
            let (participants, overlap_secs) = overlap_summary(sessions);
            if participants.len() < 2 {
                continue;
            }
            let writes: u64 = participants.iter().map(|&i| sessions[i].writes).sum();
            let agents: BTreeSet<&'static str> = participants
                .iter()
                .map(|&i| sessions[i].agent.name())
                .collect();
            let agent_list = agents.into_iter().collect::<Vec<_>>().join(", ");
            out.push((
                participants.len(),
                writes,
                path.as_str(),
                overlap_secs,
                agent_list,
            ));
        }
        out
    }

    fn agent_table(raw: &[(usize, u64, &str, i64, String)], limit: usize) -> Table {
        let mut by_agent: BTreeMap<&str, (u64, u64, i64)> = BTreeMap::new();
        for (_, writes, _, overlap_secs, agents) in raw {
            let entry = by_agent.entry(agents.as_str()).or_default();
            entry.0 += 1;
            entry.1 += *writes;
            entry.2 += *overlap_secs;
        }
        let mut rows: Vec<(u64, u64, i64, &str)> = by_agent
            .into_iter()
            .map(|(agents, (files, writes, secs))| (files, writes, secs, agents))
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.3.cmp(b.3)));
        let mut table = Table::new("By agent", AGENT_COLUMNS.to_vec());
        for (files, writes, secs, agents) in rows {
            table.rows.push(vec![
                json!(agents),
                json!(files),
                json!(writes),
                json!(secs),
            ]);
        }
        table.truncate(limit);
        table
    }

    fn path_table(raw: &[(usize, u64, &str, i64, String)], opts: &Opts) -> Table {
        let mut rows: Vec<(usize, u64, String, i64, &str)> = raw
            .iter()
            .map(|(sessions, writes, path, secs, agents)| {
                (
                    *sessions,
                    *writes,
                    display_path(path, opts.home.as_deref()),
                    *secs,
                    agents.as_str(),
                )
            })
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
        let mut table = Table::new("Contested paths", PATH_COLUMNS.to_vec());
        for (sessions, writes, shown, secs, agents) in rows {
            table.rows.push(vec![
                json!(shown),
                json!(sessions),
                json!(writes),
                json!(secs),
                json!(agents),
            ]);
        }
        table.truncate(opts.limit);
        table
    }
}

/// Union duration (in whole seconds, summing sub-second intervals before truncating) of all
/// pairwise overlapping intervals `[a.first, a.last]` and `[b.first, b.last]` across distinct
/// sessions, plus the indices of sessions participating in at least one overlap.
fn overlap_summary(sessions: &[SessionWrite]) -> (Vec<usize>, i64) {
    let mut intervals: Vec<(Timestamp, Timestamp)> = Vec::new();
    let mut involved = vec![false; sessions.len()];
    for i in 0..sessions.len() {
        for j in (i + 1)..sessions.len() {
            let start = sessions[i].first.max(sessions[j].first);
            let end = sessions[i].last.min(sessions[j].last);
            if start <= end {
                involved[i] = true;
                involved[j] = true;
                intervals.push((start, end));
            }
        }
    }
    let participants: Vec<usize> = involved
        .into_iter()
        .enumerate()
        .filter_map(|(idx, hit)| hit.then_some(idx))
        .collect();
    if intervals.is_empty() {
        return (participants, 0);
    }
    intervals.sort_unstable();
    let mut merged: Vec<(Timestamp, Timestamp)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        if let Some((_, cur_end)) = merged.last_mut()
            && start <= *cur_end
        {
            if end > *cur_end {
                *cur_end = end;
            }
        } else {
            merged.push((start, end));
        }
    }
    let total: SignedDuration = merged
        .into_iter()
        .map(|(s, e)| (e - s).max(SignedDuration::ZERO))
        .sum();
    (participants, total.as_secs())
}

impl Detector for Contested {
    fn agents(&self) -> &'static [Agent] {
        WRITE_AGENTS
    }

    fn wants(&self, s: &Session, line: &str) -> bool {
        contested_prefilter(s, line)
    }

    fn scans_whole_file(&self) -> bool {
        true
    }

    fn prefilter(&self) -> Option<Prefilter> {
        Some(Prefilter::Exact(contested_prefilter))
    }

    fn allows_claude_pruning(&self) -> bool {
        true
    }

    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        use crate::scan::claude_bits as b;
        Some((b::TOOL_USE_Q | b::CWD_Q, 0))
    }

    fn begin(&mut self, _s: &Session) {
        self.cwd = None;
        self.current.clear();
    }

    fn branch(&mut self, _s: &Session) {}

    fn record(&mut self, s: &Session, r: &Record<'_>) {
        self.update_cwd(s, r);
        if !r.in_window {
            return;
        }
        let Some(at) = r
            .value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts)
        else {
            return;
        };
        if s.agent == Agent::Codex {
            for path in compaction::codex_patch_paths(r) {
                self.note_write(&path, at, None);
            }
        } else {
            for b in tool_uses(r) {
                let block_cwd = b.get("input").and_then(|i| i.get("cwd"));
                for path in compaction::claude_edit_paths(b) {
                    self.note_write(&path, at, block_cwd);
                }
            }
        }
    }

    fn record_slim(&mut self, _s: &Session, r: &crate::scan::SlimRecord<'_>) {
        match &r.data.cwd {
            crate::scan::OptLabel::Missing => {}
            crate::scan::OptLabel::Str(s) => self.cwd = canonical_cwd(s.as_str()),
            crate::scan::OptLabel::Invalid => self.cwd = None,
        }
    }

    fn end(&mut self, s: &Session) {
        self.flush_session(s.agent);
    }

    fn gate_findings(&self) -> Option<usize> {
        Some(self.findings().len())
    }

    fn section(&self, opts: &Opts) -> Section {
        let raw = self.findings();
        let total_writes: u64 = raw.iter().map(|f| f.1).sum();
        let mut tables = vec![Self::agent_table(&raw, opts.limit)];
        if opts.paths {
            tables.push(Self::path_table(&raw, opts));
        }
        let mut notes = Vec::new();
        if !raw.is_empty() {
            notes.push(
                "Counts files whose per-session [first_write, last_write] intervals overlap across 2 or more distinct sessions; sequential edits never trigger."
                    .to_owned(),
            );
            if !opts.paths {
                notes.push("Pass --paths to list each contested file path.".to_owned());
            }
        }
        Section {
            name: "contested",
            title: "Contested files (concurrent writes across sessions)",
            summary: vec![
                ("contested_files".to_owned(), json!(raw.len())),
                ("contested_writes".to_owned(), json!(total_writes)),
            ],
            tables,
            notes,
        }
    }
}

#[cfg(test)]
#[path = "contested_tests.rs"]
mod tests;
