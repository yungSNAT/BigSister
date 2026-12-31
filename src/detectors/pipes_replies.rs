//! Link failure reports to pending commands without retaining the reply or the output.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::Pipes;
use crate::shell::{Segment, pipe_check, program, split};

static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:fail(?:s|ed|ing|ures?)?|errors?|could ?n[o']t|cannot|can't|",
        r"unable|denied|broke|blocked|timed out)\b",
    ))
    .expect("valid regex")
});
static NOT_A_REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:(?:no|zero|0|without) (?:errors?|failures?)|error[- ]handling|",
        r"error[- ]free|handl(?:es?|ing) (?:\w+ )?errors?)\b",
    ))
    .expect("valid regex")
});
static NEGATED_FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:not|didn't|wasn't|isn't|never) (?:fail(?:ed|ing|s|ures?)?|denied|blocked|",
        r"timed? out|an error)\b",
    ))
    .expect("valid regex")
});
static SUCCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:success|(?:the |our )?(?:(?:api |http )?(?:request|response|call|",
        r"upload|download|deployment|deploy|operation|update|curl|it|deployed) )?",
        r"(?:was |is |has )?(?:a success|successful(?:ly)?|succeeded))(?:$| with(?: |$))"
    ))
    .expect("valid regex")
});
static CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\.(?:\s|$)|[;,!\n]|\s+(?:and|but|yet|whereas|whilst|while|however)\s+")
        .expect("valid regex")
});
// Keep "E0308 and TS2322" in the same clause when matching diagnostics.
static CODE_LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:,\s*(?:and\s+)?|\band\s+)([a-z]+\d+)\b").expect("valid regex")
});
static DIAGNOSTIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\berror[ \[]([A-Z]+\d+)\b").expect("valid regex"));

/// These wrappers quote the rejected input, which can itself contain error lines.
pub(super) fn refused(text: &str) -> bool {
    [
        "PreToolUse:",
        "<tool_use_error>",
        "[Request interrupted by user",
        "The user rejected this tool use",
    ]
    .iter()
    .any(|prefix| text.trim_start().starts_with(prefix))
}

/// Ignore a trailing Cargo verbosity flag, never an argument to the test binary.
pub(super) fn rerun_key(cmd: &str) -> Cow<'_, str> {
    let cargo = cmd.split_once(" -- ").map_or_else(
        || cmd.strip_suffix(" --").unwrap_or(cmd),
        |(cargo, _)| cargo,
    );
    if cmd.starts_with("cargo ")
        && !cmd.contains(['"', '\'', '\\', '\x60'])
        && split(cmd).len() == 1
        && let Some((prefix, "-q" | "--quiet" | "-v" | "-vv" | "--verbose")) =
            cargo.rsplit_once(' ')
    {
        return Cow::Owned(format!("{prefix}{}", &cmd[cargo.len()..]));
    }
    Cow::Borrowed(cmd)
}

/// Only a direct curl invocation and a complete JSON object qualify. A filter,
/// multiple responses or an arbitrary diagnostic mentioning "error" do not.
pub(super) fn curl_error(cmd: &str, text: &str) -> bool {
    if !cmd.starts_with("curl ") || !text.trim_start().starts_with('{') {
        return false;
    }
    let segments = split(cmd);
    let [only] = segments.as_slice() else {
        return false;
    };
    let mut args = only.words.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--" => break,
            "--fail" | "--fail-with-body" => return false,
            "--user-agent" | "--header" | "--data" | "--output" | "--request" => {
                args.next();
            }
            _ => {
                let Some(flags) = arg.strip_prefix('-') else {
                    continue;
                };
                let rest =
                    flags.trim_start_matches(['4', '6', 's', 'S', 'L', 'i', 'k', 'v', 'I', 'O']);
                if rest.starts_with('f') {
                    return false;
                }
                if matches!(rest, "A" | "d" | "H" | "o" | "X" | "u") {
                    args.next();
                }
            }
        }
    }
    serde_json::from_str::<Value>(text).is_ok_and(|body| body["status"] == "error")
}

fn is_shell_option(seg: &Segment) -> bool {
    !seg.piped
        && !seg.or
        && !seg.background
        && seg
            .words
            .first()
            .is_some_and(|w| matches!(program(w).as_str(), "set" | "shopt" | "setopt"))
}

fn is_cargo_test_words(words: &[String]) -> bool {
    let mut words = words
        .iter()
        .map(String::as_str)
        .skip_while(|w| w.contains('='));
    words.next().is_some_and(|exe| program(exe) == "cargo")
        && match words.next() {
            Some("test") => true,
            Some("nextest") => words.next() == Some("run"),
            _ => false,
        }
}

fn is_cargo_test(cmd: &str, parts: &[Segment]) -> bool {
    let start = parts.iter().take_while(|seg| is_shell_option(seg)).count();
    let rest = &parts[start..];
    if let [run] = rest {
        return is_cargo_test_words(&run.words);
    }
    if !pipe_check(cmd).guarded {
        return false;
    }
    let rest = match rest.split_last() {
        Some((last, head)) if last.words.first().is_some_and(|w| program(w) == "exit") => head,
        _ => rest,
    };
    matches!(
        rest,
        [run, filter]
            if run.piped
                && !filter.piped
                && is_cargo_test_words(&run.words)
                && !pipe_check(&filter.raw.join(" ")).runner
    )
}

fn names_target(cmd: &str, subject: &str) -> bool {
    let last = cmd.split_whitespace().rev().find(|w| !w.starts_with('-'));
    if last.is_some_and(|w| w.eq_ignore_ascii_case(subject)) {
        return true;
    }
    if !matches!(subject, "test" | "tests") {
        return false;
    }
    let parts = split(cmd);
    is_cargo_test(cmd, &parts)
        || (parts.len() == 1
            && last.is_some_and(|w| w.eq_ignore_ascii_case("test"))
            && pipe_check(cmd).runner)
}

fn unique<'a>(mut commands: impl Iterator<Item = &'a String>) -> Option<&'a String> {
    commands.next().filter(|_| commands.next().is_none())
}

pub(super) fn diagnostics(text: &str) -> HashSet<String> {
    DIAGNOSTIC
        .captures_iter(text)
        .map(|code| code[1].to_ascii_lowercase())
        .collect()
}

impl Pipes {
    pub(super) fn awaiting_reply(&self) -> bool {
        !self.failed.is_empty() || self.curl_error.is_some()
    }

    pub(super) fn reply(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let lower = text.to_ascii_lowercase();
        let report = NOT_A_REPORT.replace_all(&lower, "");
        let outcomes = CODE_LIST.replace_all(&report, |c: &regex::Captures<'_>| {
            // Keep a numbered target with its own predicate separate. Unknown
            // diagnostics within a list must not split the known codes apart.
            let start = c.get(0).expect("whole match").end();
            let rest = CLAUSE.split(&report[start..]).next().unwrap_or_default();
            if FAILURE.is_match(rest) {
                c[0].to_owned()
            } else {
                format!(" {}", &c[1])
            }
        });
        // Resolve every reference against the same snapshot, even in repeated sentences.
        let mut mentioned = HashSet::new();
        let mut success = false;
        for clause in outcomes
            .split_inclusive('?')
            .flat_map(|s| CLAUSE.split(s))
            .map(str::trim)
        {
            if clause.contains('?') || NEGATED_FAILURE.is_match(clause) {
                continue;
            }
            if let Some(m) = FAILURE.find(clause) {
                let before = clause[..m.start()].trim();
                let after = clause[m.end()..].trim();
                if let Some(cmd) = self.acknowledged(before, after, clause) {
                    mentioned.insert(cmd.clone());
                }
            } else if SUCCESS.is_match(clause) {
                success = true;
            }
        }
        for cmd in mentioned {
            self.failed.remove(&cmd);
        }
        if let Some(cmd) = self.curl_error.take()
            && success
        {
            self.history.insert(cmd.clone(), HashSet::new());
            self.failed.insert(cmd, false);
        }
    }

    /// A command or unique target takes precedence over a diagnostic.
    fn acknowledged(&self, before: &str, after: &str, clause: &str) -> Option<&String> {
        if after.is_empty() && matches!(before, "" | "it" | "this" | "i" | "i was" | "the command")
        {
            return self
                .curl_error
                .is_none()
                .then(|| unique(self.failed.keys()))
                .flatten();
        }
        let subject = before.strip_prefix("the ").unwrap_or(before);
        let subject = [" was", " were", " is", " are", " has", " have", " still"]
            .iter()
            .find_map(|ending| subject.strip_suffix(ending))
            .unwrap_or(subject)
            .trim_matches('\x60');
        let key = rerun_key(subject);
        let commands = self
            .history
            .keys()
            .filter(|cmd| cmd.eq_ignore_ascii_case(&key));
        // A complete command names its own run even if that run was already
        // acknowledged. Never reassign it to another command sharing its code.
        if subject.contains(char::is_whitespace) {
            return unique(commands);
        }
        let targets = self.history.keys().filter(|cmd| names_target(cmd, subject));
        if let Some(cmd) = unique(commands).or_else(|| unique(targets.clone())) {
            return Some(cmd);
        }
        let restrict = targets.count() != 0;
        let codes = self.history.iter().filter_map(|(cmd, codes)| {
            if restrict && !names_target(cmd, subject) {
                return None;
            }
            clause
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| codes.contains(word))
                .then_some(cmd)
        });
        unique(codes)
    }
}
