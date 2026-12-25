//! Identical shell commands re-run within 1-2 turns of a truncated or stashed tool output.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::est_tokens;
use crate::prices::Priced;
use crate::report::{Opts, Table};
use crate::scan::{Agent, Record};

/// Maximum turn gap after a truncated/stashed output for an identical repeat to count.
const MAX_TURN_GAP: u64 = 2;

/// Bytes scanned at the start and end of a tool result for truncation or stash markers.
const SCAN_WINDOW: usize = 4096;

// Puritanical keeps 8,000 UTF-16 units by default. Its middle notice can be
// over 12 KiB from either end of the UTF-8 result.
const NOTICE_WINDOW: usize = 16 * 1024;

static NOTICE_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[puritanical: | hidden: rtk recall |(?i-u:truncated)").expect("valid regex")
});

static CUT_NOTICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:\.\.\. \[puritanical: (?:elided [1-9][0-9,]* ",
        r"(?:chars from the middle|array items|lines, kept first [0-9]+, last [0-9]+(?:, and .+)?)",
        r"|rebound compressed output to [1-9][0-9,]* chars)\.",
        r"(?: Full output: .+ \(grep it, do not re-run\))?\] \.\.\.",
        r"|\.\.\. \[[1-9][0-9]* characters truncated\] \.\.\.",
        r"|[ \t]*(?:\+[1-9][0-9]* more (?:files|in .+) )?",
        r"\[\+[1-9][0-9]* hidden: rtk recall [0-9a-f]{16}\]",
        r"|(?i:[ \t]*(?:warning: |\.\.\. )?output (?:was )?truncated",
        r"(?:(?:: | (?:after|at|to|from|by) )[0-9][0-9,]*",
        r"(?: (?:chars?|characters?|lines?|tokens?|bytes?))?)?(?:[.!…]+| \.\.\.)?[ \t]*)",
        r"|(?i:[ \t]*\(output (?:was )?truncated[^()]{0,80}\)[ \t]*))$",
    ))
    .expect("valid regex")
});

const MARKERS: [&str; 15] = [
    "<persisted-output>",
    "output too long",
    "[truncated",
    "[output truncated",
    "lines truncated",
    "characters truncated",
    "chars truncated",
    "bytes truncated",
    "lines omitted",
    "characters omitted",
    "chars omitted",
    "bytes omitted",
    "output saved to",
    "full output saved to",
    "full output stashed",
];

#[derive(Default)]
struct VerbRow {
    truncated_outputs: u64,
    reruns: u64,
    rerun_chars: u64,
    rerun_priced: Priced,
}

/// Tracks truncated/stashed command outputs and identical repeats within 1-2 turns.
#[derive(Default)]
pub(super) struct Tracker {
    turn: u64,
    last_msg_id: Option<String>,
    codex_turns: super::CodexTurns,
    stashed: HashMap<String, u64>,
    unread: Vec<(Agent, String, u64)>,
    by_verb: BTreeMap<(Agent, String), VerbRow>,
}

impl Tracker {
    pub(super) fn begin(&mut self) {
        self.turn = 0;
        self.last_msg_id = None;
        self.codex_turns.reset();
        self.stashed.clear();
        self.unread.clear();
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.stashed.is_empty()
    }

    pub(super) fn note_claude_turn(&mut self, r: &Record<'_>) {
        if r.kind() != "assistant"
            || r.value.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
        {
            return;
        }
        let msg_id = r.value.pointer("/message/id").and_then(Value::as_str);
        if msg_id.is_none() || self.last_msg_id.as_deref() != msg_id {
            self.last_msg_id = msg_id.map(str::to_owned);
            self.turn += 1;
        }
    }

    pub(super) fn note_codex_turn(&mut self, r: &Record<'_>) {
        if self.codex_turns.note(r) {
            self.turn += 1;
        }
    }

    /// Checks whether `cmd` repeats a command whose output was truncated within 1-2 turns.
    pub(super) fn observe_command(&mut self, agent: Agent, cmd: &str, class: Option<&str>) -> bool {
        let Some(&prev_turn) = self.stashed.get(cmd) else {
            return false;
        };
        self.stashed.remove(cmd);
        if self.turn.saturating_sub(prev_turn) > MAX_TURN_GAP {
            return false;
        }
        if let Some(verb) = class {
            self.by_verb
                .entry((agent, verb.to_owned()))
                .or_default()
                .reruns += 1;
        }
        true
    }

    /// Records the result of an awaited command for truncation and re-run sizing.
    pub(super) fn observe_result(
        &mut self,
        agent: Agent,
        cmd: &str,
        class: Option<&str>,
        rerun: bool,
        truncated: bool,
        size: u64,
    ) {
        if truncated {
            self.stashed.insert(cmd.to_owned(), self.turn);
            if let Some(verb) = class {
                self.by_verb
                    .entry((agent, verb.to_owned()))
                    .or_default()
                    .truncated_outputs += 1;
            }
        }
        if rerun && let Some(verb) = class {
            self.by_verb
                .entry((agent, verb.to_owned()))
                .or_default()
                .rerun_chars += size;
            self.unread.push((agent, verb.to_owned(), size));
        }
    }

    pub(super) fn read_by(&mut self, usd_per_mtok: Option<f64>) {
        for (agent, verb, size) in self.unread.drain(..) {
            self.by_verb
                .entry((agent, verb))
                .or_default()
                .rerun_priced
                .add(size, usd_per_mtok);
        }
    }

    pub(super) fn summary(&self) -> Vec<(String, Value)> {
        let truncated: u64 = self.by_verb.values().map(|r| r.truncated_outputs).sum();
        let reruns: u64 = self.by_verb.values().map(|r| r.reruns).sum();
        vec![
            ("truncated_outputs".to_owned(), json!(truncated)),
            ("truncation_reruns".to_owned(), json!(reruns)),
        ]
    }

    pub(super) fn table(&self, opts: &Opts) -> Table {
        let mut rows: Vec<(u64, u64, Vec<Value>)> = self
            .by_verb
            .iter()
            .map(|((agent, verb), r)| {
                let row = vec![
                    json!(agent.name()),
                    json!(verb),
                    json!(r.truncated_outputs),
                    json!(r.reruns),
                    json!(r.rerun_chars),
                    json!(est_tokens(r.rerun_chars)),
                    json!(r.rerun_priced.usd()),
                    json!(r.rerun_priced.unpriced_tokens(r.rerun_chars)),
                ];
                (r.reruns, r.truncated_outputs, row)
            })
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut table = Table::new(
            "Truncation-triggered command re-runs",
            vec![
                "agent",
                "verb",
                "truncated_outputs",
                "truncation_reruns",
                "rerun_chars",
                "rerun_tokens_est",
                "rerun_usd_est",
                "unpriced_tokens_est",
            ],
        );
        table.rows = rows.into_iter().map(|(_, _, r)| r).collect();
        table.truncate(opts.limit);
        table
    }
}

/// Whether a Claude-shaped `tool_result` block holds a truncated or stashed output.
pub(super) fn is_claude_truncated(block: &Value) -> bool {
    if block.get("truncated").and_then(Value::as_bool) == Some(true)
        || block.get("stashed").and_then(Value::as_bool) == Some(true)
        || block
            .get("persistedOutputPath")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    match block.get("content") {
        Some(Value::String(s)) => text_looks_truncated(s),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .any(text_looks_truncated),
        _ => false,
    }
}

/// Whether plain command output text carries a truncation or stash marker.
pub(super) fn text_looks_truncated(text: &str) -> bool {
    if text.len() <= SCAN_WINDOW * 2 {
        return has_marker(text) || has_cut_notice(text);
    }
    let head = &text[..text.floor_char_boundary(SCAN_WINDOW)];
    let tail = &text[text.ceil_char_boundary(text.len() - SCAN_WINDOW)..];
    has_marker(head) || has_marker(tail) || has_cut_notice(text)
}

/// Whether a whole line near either end is a cut notice rather than a fenced example.
///
/// Fences are followed from the start, as one can open or close between the windows. A
/// fence still open at the end may have lost its close to the cut, so it hides nothing.
fn has_cut_notice(text: &str) -> bool {
    let head = text.floor_char_boundary(NOTICE_WINDOW);
    let tail = text.ceil_char_boundary(text.len().saturating_sub(NOTICE_WINDOW));
    if !NOTICE_HINT.is_match(&text[..head]) && !NOTICE_HINT.is_match(&text[tail..]) {
        return false;
    }
    let mut fence = None;
    let mut fenced_notice = false;
    let mut end = 0;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(whole) = lines.next() {
        let start = end;
        end += whole.len();
        let line = without_newline(whole);
        let trimmed = line.trim_start();
        let notice = (start < head || end > tail)
            && (CUT_NOTICE.is_match(line)
                || codex_header(line, lines.peek().map(|s| without_newline(s))));
        if let Some((marker, width)) = fence {
            let close = trimmed.trim_end();
            if close.len() >= width && close.trim_start_matches(marker).is_empty() {
                fence = None;
                fenced_notice = false;
            }
            fenced_notice |= notice;
        } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = char::from(trimmed.as_bytes()[0]);
            let info = trimmed.trim_start_matches(marker);
            if marker == '~' || !info.contains('`') {
                fence = Some((marker, trimmed.len() - info.len()));
            }
        } else if notice {
            return true;
        }
    }
    fenced_notice
}

fn without_newline(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Codex reports the original token and line counts on consecutive lines.
fn codex_header(line: &str, next: Option<&str>) -> bool {
    let count =
        |s: &str| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit());
    line.strip_prefix("Warning: truncated output (original token count: ")
        .and_then(|n| n.strip_suffix(')'))
        .is_some_and(count)
        && next
            .and_then(|s| s.strip_prefix("Total output lines: "))
            .is_some_and(count)
}

fn has_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    // An RTK example and a separate "Full output" label can occur together in docs.
    lower
        .match_indices("recall ")
        .any(|(i, _)| !lower[..i].ends_with(" hidden: rtk "))
        && (lower.contains("omitted")
            || lower.contains("truncated")
            || lower.contains("stashed")
            || lower.contains("full output"))
}

/// Note explaining truncation-triggered command re-runs.
pub(super) const TRUNCATION_NOTE: &str = "Truncation-triggered command re-runs count identical shell commands executed again within 2 turns of a truncated or stashed tool output (structured truncated/stashed/persistedOutputPath fields or bounded output markers such as persisted-output, output too long, omitted/truncated counts, saved/stashed notices or recall hints).";

#[cfg(test)]
mod tests {
    use super::{NOTICE_WINDOW, SCAN_WINDOW, text_looks_truncated};

    #[test]
    fn generic_markers_keep_their_original_scan_window() {
        let edge = "x".repeat(SCAN_WINDOW);
        let crossing = format!("{}output too long{}", &edge[7..], &edge[8..]);
        assert!(text_looks_truncated(&crossing));
        assert!(!text_looks_truncated(&format!(
            "{edge}output too long{edge}"
        )));
    }

    #[test]
    fn a_codex_warning_needs_both_complete_counts() {
        let head = "Warning: truncated output (original token count: 5332)";
        let body = "Total output lines: 178";
        for end in ["\n", "\r\n"] {
            let warning = format!("{head}{end}{body}{end}");
            assert!(text_looks_truncated(&format!("Output:{end}{warning}tail")));
            assert!(!text_looks_truncated(&format!("~~~{end}{warning}~~~")));
        }
        for n in ["", "0", "-1", "1x", "12 lines"] {
            assert!(!text_looks_truncated(&format!(
                "{head}\nTotal output lines: {n}"
            )));
            let invalid = head.replace("5332", n);
            assert!(!text_looks_truncated(&format!("{invalid}\n{body}")));
        }
        assert!(!text_looks_truncated(head));
        assert!(!text_looks_truncated(&format!("{head}\n\n{body}")));
        assert!(!text_looks_truncated(&format!("Example: {head}\n{body}")));
    }

    #[test]
    fn compressor_notices_require_the_whole_line() {
        for notice in [
            "OUTPUT WAS TRUNCATED.",
            "Output truncated",
            "Warning: output truncated after 1500 characters",
            "output truncated: 40 lines",
            "... [puritanical: elided 500 lines, kept first 60, last 40.] ...",
            "... [puritanical: elided 320 array items. Full output: saved.log (grep it, do not re-run)] ...",
            "... [puritanical: rebound compressed output to 8,000 chars.] ...",
            "[+43 hidden: rtk recall 7df323578bded395]",
            "+26 more files [+3796 hidden: rtk recall c322d5fadd1f5392]",
        ] {
            assert!(text_looks_truncated(notice));
            assert!(!text_looks_truncated(&format!("Example: {notice}")));
            assert!(!text_looks_truncated(&format!("{notice} in the manual")));
            assert!(!text_looks_truncated(&format!("~~~\n{notice}\n~~~")));
            assert!(text_looks_truncated(&format!("~~~\n~~~\n{notice}")));
        }
        assert!(!text_looks_truncated("[+43 hidden: rtk recall unknown]"));
        assert!(!text_looks_truncated(
            "... [puritanical: line repeated 4×] ..."
        ));
        assert!(text_looks_truncated("run recall 42 for full output"));
    }

    /// Claude Code keeps about 5,000 characters on each side of the notice in the
    /// result of a failed command, past the generic markers' window.
    #[test]
    fn claude_code_s_middle_notice_counts_only_as_a_whole_line() {
        let half = "a line of output\n".repeat(300);
        let notice = "... [23457 characters truncated] ...";
        let result = |line: &str| text_looks_truncated(&format!("{half}{line}\n{half}"));
        assert!(half.len() > SCAN_WINDOW && result(notice));
        for line in [
            format!("Example: {notice}"),
            format!("{notice} in the manual"),
            format!("~~~\n{notice}\n~~~"),
            "... [0 characters truncated] ...".to_owned(),
        ] {
            assert!(!result(&line), "{line}");
        }
    }

    #[test]
    fn only_matching_fences_end_examples() {
        for example in [
            "````md\n```\nOutput truncated\n```\n````",
            "~~~md\n```\nOutput truncated\n```\n~~~",
            "```md\n```text\nOutput truncated\n```",
            "~~~md ```\nOutput truncated\n~~~",
            "~~~~\n~~~\nOutput truncated\n~~~~",
        ] {
            assert!(!text_looks_truncated(example), "{example}");
            assert!(text_looks_truncated(&format!(
                "{example}\nOutput truncated"
            )));
        }
        for prefix in [
            "```use this```",
            "~~~\n~~~~  ",
            "  ```md\n```text\n  ```",
            "````\n```\n`````",
        ] {
            assert!(text_looks_truncated(&format!("{prefix}\nOutput truncated")));
        }
    }

    #[test]
    fn a_fence_counts_wherever_it_opened() {
        let log = "a line of output\n".repeat(3000);
        assert!(log.len() > NOTICE_WINDOW * 2);
        for (text, cut) in [
            (format!("~~~\n{log}Output truncated\n~~~\n"), false),
            (format!("```\n{log}```\nOutput truncated\n"), true),
            (format!("```\nOutput truncated\n{log}```\n"), false),
            (format!("{log}Output truncated\n{log}"), false),
        ] {
            assert_eq!(text_looks_truncated(&text), cut, "{}", &text[..24]);
        }
    }

    #[test]
    fn a_notice_counts_only_when_it_reaches_into_an_edge() {
        let output = |bytes: usize| format!("truncated example{}\n", "x".repeat(bytes - 18));
        let far = output(NOTICE_WINDOW * 2);
        for (edge, cut) in [(NOTICE_WINDOW, false), (NOTICE_WINDOW - 1, true)] {
            let near = output(edge);
            for text in [
                format!("{near}Output truncated\n{far}"),
                format!("{far}Output truncated\n{near}"),
            ] {
                assert_eq!(text_looks_truncated(&text), cut, "{edge}");
            }
        }
    }

    #[test]
    fn a_fence_the_cut_left_open_does_not_hide_the_notice() {
        assert!(text_looks_truncated(
            "```bash\ncargo build\nOutput truncated"
        ));
        assert!(!text_looks_truncated(
            "```\nOutput truncated\n```\n```bash\ncargo build"
        ));
    }

    #[test]
    fn a_notice_may_give_its_reason_in_brackets() {
        let notice = "(Output was truncated due to length limit)";
        assert!(text_looks_truncated(&format!("log\n\n{notice}\n")));
        assert!(!text_looks_truncated(&format!("It prints {notice}.")));
        assert!(!text_looks_truncated("(Output truncated (see below)) here"));
    }

    #[test]
    fn compressor_checks_are_bounded_on_both_ends() {
        let padding = "あ".repeat(NOTICE_WINDOW);
        let notice = "[+43 hidden: rtk recall 7df323578bded395]";
        assert!(text_looks_truncated(&format!("{padding}\n{notice}")));
        assert!(text_looks_truncated(&format!("{notice}\n{padding}")));
        assert!(!text_looks_truncated(&format!(
            "{padding}\n{notice}\n{padding}"
        )));
        let edge = "x".repeat(NOTICE_WINDOW - notice.len() - 1);
        let full = format!("{edge}\n{notice}\n{}", "x".repeat(NOTICE_WINDOW - 1));
        assert!(text_looks_truncated(&full));
        assert!(!text_looks_truncated(&format!(
            "{edge}\n{notice} example{padding}"
        )));
        assert!(!text_looks_truncated(&format!(
            "{padding}example {notice}\n{edge}"
        )));
    }
}
