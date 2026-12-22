//! Link failure reports to pending commands without retaining the reply or the output.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::Pipes;
use crate::shell::split;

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
        r"error[- ]free|(?:not|didn't|wasn't|isn't|never) (?:fail(?:ed)?|denied|blocked|",
        r"timed? out)|handl(?:es?|ing) (?:\w+ )?errors?)\b",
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
    Regex::new(r"[.;,!?\n]|\b(?:and|but|yet|whereas|whilst|while|however)\b").expect("valid regex")
});
// Keep "E0308 and TS2322" in the same clause when matching diagnostics.
static CODE_LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:,\s*(?:and\s+)?|\band\s+)([a-z]+\d+)\b").expect("valid regex")
});
static DIAGNOSTIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\berror[ \[]([A-Z]+\d+)\b").expect("valid regex"));

#[derive(Default)]
pub(super) struct Failure {
    pub(super) counted: bool,
    diagnostics: HashSet<String>,
}

impl Failure {
    pub(super) fn new(counted: bool, text: &str) -> Self {
        let diagnostics = DIAGNOSTIC
            .captures_iter(text)
            .map(|c| c[1].to_ascii_lowercase())
            .collect();
        Self {
            counted,
            diagnostics,
        }
    }
}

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
    let flags = only.words.iter().take_while(|w| *w != "--");
    for w in flags {
        if w.starts_with("--fail")
            || (w.starts_with('-') && !w.starts_with("--") && w.contains('f'))
        {
            return false;
        }
    }
    serde_json::from_str::<Value>(text).is_ok_and(|body| body["status"] == "error")
}

fn unique<'a>(mut commands: impl Iterator<Item = &'a String>) -> Option<&'a String> {
    commands.next().filter(|_| commands.next().is_none())
}

impl Pipes {
    pub(super) fn awaiting_reply(&self) -> bool {
        !self.failed.is_empty() || self.curl_error.is_some()
    }

    pub(super) fn reply(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let lower = text.trim().to_ascii_lowercase();
        let report = NOT_A_REPORT.replace_all(&lower, "");
        // Match against one snapshot, even if a reply repeats the same sentence.
        let mut mentioned = HashSet::new();
        let outcomes = CODE_LIST.replace_all(&report, " $1");
        for clause in CLAUSE.split(&outcomes) {
            let Some(m) = FAILURE.find(clause) else {
                continue;
            };
            let subject = clause[..m.start()].trim();
            if self.failed.len() == 1
                && clause[m.end()..].trim().is_empty()
                && matches!(subject, "" | "it" | "this" | "i" | "i was" | "the command")
            {
                self.failed.clear();
                break;
            }
            let words: HashSet<_> = clause
                .split(|c: char| !c.is_alphanumeric() && c != '-')
                .collect();
            let target = subject
                .strip_prefix("the ")
                .unwrap_or(subject)
                .split_whitespace()
                .next();
            if let Some(cmd) = self.acknowledged(&words, target) {
                mentioned.insert(cmd.clone());
            }
        }
        for cmd in mentioned {
            self.failed.remove(&cmd);
        }
        if let Some(cmd) = self.curl_error.take()
            && report
                .split(['.', '!', '\n'])
                .any(|s| SUCCESS.is_match(s.trim()) && !s.contains('?') && !FAILURE.is_match(s))
        {
            self.failed.insert(cmd, Failure::default());
        }
    }

    /// A specific command or diagnostic takes precedence over a shared target.
    fn acknowledged(&self, words: &HashSet<&str>, target: Option<&str>) -> Option<&String> {
        let present = |w: &str| words.contains(w.to_ascii_lowercase().as_str());
        let commands = self
            .failed
            .keys()
            .filter(|cmd| cmd.split_whitespace().all(present));
        let longest = commands
            .clone()
            .map(|cmd| cmd.split_whitespace().count())
            .max();
        let commands = commands.filter(|cmd| Some(cmd.split_whitespace().count()) == longest);
        let codes = self.failed.iter().filter_map(|(cmd, f)| {
            f.diagnostics
                .iter()
                .any(|code| words.contains(code.as_str()))
                .then_some(cmd)
        });
        let targets = self.failed.keys().filter(|cmd| {
            cmd.split_whitespace()
                .rev()
                .find(|w| !w.starts_with('-'))
                .is_some_and(|w| Some(w.to_ascii_lowercase().as_str()) == target)
        });
        unique(commands)
            .or_else(|| unique(codes))
            .or_else(|| unique(targets))
    }
}
