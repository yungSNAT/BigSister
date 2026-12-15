//! Files written by 2 or more distinct sessions during overlapping wall-clock intervals.
//!
//! Tracks each session's `[first_write, last_write]` interval per canonicalised path and
//! flags only files whose per-session write intervals intersect across at least 2 distinct
//! sessions. Sequential handoffs and edits within a single session never trigger.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::Timestamp;
use serde_json::{Value, json};

use super::{codex_call_line, compaction, tool_uses};
use crate::report::{Opts, Section, Table, display_path};
use crate::scan::{Agent, Detector, LineHints, Prefilter, Record, Session};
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
    /// Active session's `(first_write, last_write, write_count)` by canonicalised path.
    current: HashMap<String, (Timestamp, Timestamp, u64)>,
    /// Completed per-session write intervals by canonicalised path.
    by_path: BTreeMap<String, Vec<SessionWrite>>,
}

fn contested_prefilter(s: &Session, line: &str) -> bool {
    if s.agent == Agent::Codex {
        codex_call_line(line)
    } else {
        line.contains("\"tool_use\"")
    }
}

/// Lexically canonicalises `path` after `normalise_path`: collapses duplicate slashes,
/// `.` segments and `..` segments whilst preserving leading `/` or a drive prefix.
fn canonical_path(path: &str) -> String {
    let norm = normalise_path(path);
    if norm.is_empty() {
        return String::new();
    }
    let abs = norm.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    let mut drive: Option<&str> = None;
    for (idx, seg) in norm.split('/').enumerate() {
        if idx == 0 && seg.len() == 2 && seg.as_bytes()[1] == b':' {
            drive = Some(seg);
            continue;
        }
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else if !abs && drive.is_none() {
                    parts.push("..");
                }
            }
            _ => parts.push(seg),
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    match drive {
        Some(d) => format!("{d}/{}", parts.join("/")),
        None if abs => format!("/{}", parts.join("/")),
        None => parts.join("/"),
    }
}

impl Contested {
    fn note_write(&mut self, path: &str, at: Timestamp) {
        let key = canonical_path(path);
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

/// Union duration (in whole seconds) of all pairwise overlapping intervals `[a.first, a.last]`
/// and `[b.first, b.last]` across distinct sessions, plus the indices of sessions participating
/// in at least one overlap.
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
    let total_secs: i64 = merged
        .into_iter()
        .map(|(s, e)| (e - s).as_secs().max(0))
        .sum();
    (participants, total_secs)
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

    fn wants_hints(&self, s: &Session, h: LineHints) -> Option<bool> {
        s.agent.claude_shaped().then(|| h.has(LineHints::TOOL_USE))
    }

    fn hints_skip_raw(&self, s: &Session, _h: LineHints) -> bool {
        s.agent.claude_shaped()
    }

    fn allows_claude_pruning(&self) -> bool {
        true
    }

    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        Some((crate::scan::claude_bits::TOOL_USE_Q, 0))
    }

    fn begin(&mut self, _s: &Session) {
        self.current.clear();
    }

    fn branch(&mut self, _s: &Session) {}

    fn record(&mut self, s: &Session, r: &Record<'_>) {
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
                self.note_write(&path, at);
            }
        } else {
            for b in tool_uses(r) {
                for path in compaction::claude_edit_paths(b) {
                    self.note_write(&path, at);
                }
            }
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
mod tests {
    use super::*;
    use serde_json::json;

    fn claude_edit(ts: &str, path: &str) -> Value {
        json!({
            "type": "assistant",
            "timestamp": ts,
            "message": {
                "content": [{
                    "type": "tool_use",
                    "name": "Edit",
                    "input": { "file_path": path }
                }]
            }
        })
    }

    fn codex_patch(ts: &str, path: &str) -> Value {
        let patch =
            format!("*** Begin Patch\n*** Update File: {path}\n@@\n-a\n+b\n*** End Patch\n");
        json!({
            "timestamp": ts,
            "payload": {
                "type": "function_call",
                "name": "apply_patch",
                "arguments": serde_json::to_string(&json!({ "input": patch })).unwrap()
            }
        })
    }

    fn feed_session(det: &mut Contested, agent: Agent, records: &[(Value, bool)]) {
        let s = Session {
            agent,
            subagent: false,
        };
        det.begin(&s);
        for (v, in_window) in records {
            det.record(
                &s,
                &Record {
                    value: v,
                    in_window: *in_window,
                },
            );
        }
        det.end(&s);
    }

    fn opts() -> Opts {
        Opts {
            limit: 20,
            ..Opts::default()
        }
    }

    #[test]
    fn flags_interleaved_overlapping_writes_across_sessions_with_exact_overlap_secs() {
        let mut det = Contested::default();
        let a = [
            (
                claude_edit("2026-11-08T10:00:00Z", "/proj/src/lib.rs"),
                true,
            ),
            (
                claude_edit("2026-11-08T10:05:00Z", "/proj/src/lib.rs"),
                true,
            ),
        ];
        let b = [
            (
                claude_edit("2026-11-08T10:02:00Z", "/proj/src/lib.rs"),
                true,
            ),
            (
                claude_edit("2026-11-08T10:07:00Z", "/proj/src/lib.rs"),
                true,
            ),
        ];
        feed_session(&mut det, Agent::Claude, &a);
        feed_session(&mut det, Agent::Claude, &b);
        let sec = det.section(&opts());
        assert_eq!(det.gate_findings(), Some(1));
        assert_eq!(sec.summary[0], ("contested_files".to_owned(), json!(1)));
        assert_eq!(sec.summary[1], ("contested_writes".to_owned(), json!(4)));
        assert_eq!(sec.tables.len(), 1);
        assert_eq!(
            sec.tables[0].rows[0],
            vec![json!("claude"), json!(1), json!(4), json!(180)]
        );
        assert_eq!(sec.notes.len(), 2);

        let mut with_paths = opts();
        with_paths.paths = true;
        let psec = det.section(&with_paths);
        assert_eq!(psec.tables.len(), 2);
        assert_eq!(
            psec.tables[1].rows[0],
            vec![
                json!("/proj/src/lib.rs"),
                json!(2),
                json!(4),
                json!(180),
                json!("claude"),
            ]
        );
        assert_eq!(psec.notes.len(), 1);
    }

    #[test]
    fn sequential_non_overlapping_and_single_session_edits_are_not_flagged() {
        let mut det = Contested::default();
        feed_session(
            &mut det,
            Agent::Claude,
            &[
                (claude_edit("2026-11-08T10:00:00Z", "/proj/a.rs"), true),
                (claude_edit("2026-11-08T10:05:00Z", "/proj/a.rs"), true),
            ],
        );
        feed_session(
            &mut det,
            Agent::Claude,
            &[(claude_edit("2026-11-08T10:05:01Z", "/proj/a.rs"), true)],
        );
        feed_session(
            &mut det,
            Agent::Claude,
            &[
                (
                    claude_edit("2026-11-08T11:00:00Z", "/proj/only_one.rs"),
                    true,
                ),
                (
                    claude_edit("2026-11-08T11:01:00Z", "/proj/only_one.rs"),
                    true,
                ),
            ],
        );
        let sec = det.section(&opts());
        assert_eq!(sec.summary[0], ("contested_files".to_owned(), json!(0)));
        assert!(sec.tables[0].rows.is_empty());
        assert!(sec.notes.is_empty());
    }

    #[test]
    fn canonicalises_path_aliases_and_detects_cross_agent_simultaneous_writes() {
        assert_eq!(
            canonical_path("/proj//src/sub/../lib.rs"),
            "/proj/src/lib.rs"
        );
        assert_eq!(canonical_path("./src/lib.rs"), "src/lib.rs");
        assert_eq!(canonical_path("../src/lib.rs"), "../src/lib.rs");
        assert_eq!(canonical_path("/"), "");
        let mut det = Contested::default();
        feed_session(
            &mut det,
            Agent::Claude,
            &[(
                claude_edit("2026-11-08T10:00:00Z", r"C:\proj\src\lib.rs"),
                true,
            )],
        );
        feed_session(
            &mut det,
            Agent::Codex,
            &[(
                codex_patch("2026-11-08T10:00:00Z", "c:/proj/src/sub/.././lib.rs"),
                true,
            )],
        );
        let mut with_paths = opts();
        with_paths.paths = true;
        let sec = det.section(&with_paths);
        assert_eq!(sec.summary[0], ("contested_files".to_owned(), json!(1)));
        assert_eq!(
            sec.tables[0].rows[0],
            vec![json!("claude, codex"), json!(1), json!(2), json!(0)]
        );
        assert_eq!(sec.tables[1].rows[0][1], json!(2));
        assert_eq!(sec.tables[1].rows[0][2], json!(2));
        assert_eq!(sec.tables[1].rows[0][3], json!(0));
        assert_eq!(sec.tables[1].rows[0][4], json!("claude, codex"));
    }

    #[test]
    fn merges_multiple_overlapping_intervals_and_ignores_invalid_or_out_of_window_records() {
        let mut det = Contested::default();
        // Out-of-order timestamps inside one session plus out-of-window / missing timestamp / empty path.
        feed_session(
            &mut det,
            Agent::Claude,
            &[
                (claude_edit("2026-11-08T10:04:00Z", "/proj/f.rs"), true),
                (claude_edit("2026-11-08T10:00:00Z", "/proj/f.rs"), true),
                (claude_edit("2026-11-08T10:00:00Z", ""), true),
                (claude_edit("2026-11-08T10:00:00Z", "/proj/out.rs"), false),
                (
                    json!({"type": "assistant", "message": {"content": []}}),
                    true,
                ),
            ],
        );
        feed_session(
            &mut det,
            Agent::Claude,
            &[
                (claude_edit("2026-11-08T10:01:00Z", "/proj/f.rs"), true),
                (claude_edit("2026-11-08T10:03:00Z", "/proj/f.rs"), true),
            ],
        );
        feed_session(
            &mut det,
            Agent::Claude,
            &[
                (claude_edit("2026-11-08T10:02:00Z", "/proj/f.rs"), true),
                (claude_edit("2026-11-08T10:05:00Z", "/proj/f.rs"), true),
            ],
        );
        // A 4th non-overlapping session on the same file does not inflate participants.
        feed_session(
            &mut det,
            Agent::Claude,
            &[(claude_edit("2026-11-08T12:00:00Z", "/proj/f.rs"), true)],
        );
        let mut with_paths = opts();
        with_paths.paths = true;
        let sec = det.section(&with_paths);
        assert_eq!(sec.tables[1].rows.len(), 1);
        assert_eq!(sec.tables[1].rows[0][1], json!(3));
        assert_eq!(sec.tables[1].rows[0][2], json!(6));
        // Union of [10:01,10:03] and [10:02,10:04] = [10:01,10:04] = 180s.
        assert_eq!(sec.tables[1].rows[0][3], json!(180));
    }

    #[test]
    fn prefilter_hints_and_scan_bits_match_detector_needs() {
        let det = Contested::default();
        assert!(det.scans_whole_file());
        assert!(det.allows_claude_pruning());
        assert!(det.prefilter().is_some());
        assert!(det.claude_scan_bits().is_some());
        let claude = Session {
            agent: Agent::Claude,
            subagent: false,
        };
        let codex = Session {
            agent: Agent::Codex,
            subagent: false,
        };
        assert!(det.wants(&claude, r#"{"type":"tool_use"}"#));
        assert!(!det.wants(&claude, r#"{"type":"text"}"#));
        assert!(det.wants(&codex, r#"{"type":"function_call","name":"apply_patch"}"#));
        assert!(det.hints_skip_raw(&claude, LineHints::default()));
        assert!(!det.hints_skip_raw(&codex, LineHints::default()));
        assert_eq!(det.wants_hints(&claude, LineHints::default()), Some(false));
        assert_eq!(det.wants_hints(&codex, LineHints::default()), None);
        assert!(det.agents().contains(&Agent::Claude));
    }

    #[test]
    fn sums_disjoint_overlap_pairs_and_preserves_writes_across_branch() {
        let mut det = Contested::default();
        let pi = Session {
            agent: Agent::Pi,
            subagent: false,
        };
        det.begin(&pi);
        let r1 = claude_edit("2026-11-08T10:00:00Z", "/proj/d.rs");
        det.record(
            &pi,
            &Record {
                value: &r1,
                in_window: true,
            },
        );
        det.branch(&pi);
        let r2 = claude_edit("2026-11-08T10:02:00Z", "/proj/d.rs");
        det.record(
            &pi,
            &Record {
                value: &r2,
                in_window: true,
            },
        );
        det.end(&pi);
        for (a, b) in [
            ("2026-11-08T10:01:00Z", "2026-11-08T10:03:00Z"),
            ("2026-11-08T11:00:00Z", "2026-11-08T11:02:00Z"),
            ("2026-11-08T11:01:00Z", "2026-11-08T11:03:00Z"),
        ] {
            let recs = [
                (claude_edit(a, "/proj/d.rs"), true),
                (claude_edit(b, "/proj/d.rs"), true),
            ];
            feed_session(&mut det, Agent::Claude, &recs);
        }
        let mut with_paths = opts();
        with_paths.paths = true;
        let sec = det.section(&with_paths);
        assert_eq!(sec.tables[1].rows[0][1], json!(4));
        assert_eq!(sec.tables[1].rows[0][3], json!(120));
    }
}
