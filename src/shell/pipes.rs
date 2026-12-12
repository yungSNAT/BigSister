//! Test, build and lint runners piped into a filter, exit masks, and the markers of
//! their outcome.

use std::sync::LazyLock;

use regex::Regex;

use super::{Segment, command_words, is_assignment, program, split, ssh_remote};

/// A test, build or lint runner at the start of a command, optionally behind a package
/// runner.
static RUNNER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:npx|bunx|uv run|poetry run|python3? -m|py -m) )?(?:cargo (?:nextest run|test|build|check|clippy)|pytest|vitest|jest|node --test|npm (?:run )?test|go (?:test|vet)|dotnet test|tsc|make)\b",
    )
    .expect("valid regex")
});
// shortcut: failure and pass markers cover cargo, pytest, TAP and node output; other
// runners' wording shows as "no pass or fail line". Extend the patterns per runner.
static FAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)test result: FAILED|\bFAILED\b|^\s*(?:--- )?FAIL\b|\b[1-9]\d* failed|# fail [1-9]|\bnot ok \d|panicked at|error: test failed|error: could not compile",
    )
    .expect("valid regex")
});
/// An error line, such as `error[E0308]:`, `error TS2322` or `ERROR: relation`, on a
/// line not starting `#`, as a summary such as automake's `# ERROR: 0` does.
static ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^(?:[^#\n].*?)?\berror(?:\[\w+\])?[: ]").expect("valid regex")
});
/// A command that ends by discarding its exit status: `|| true`, `|| :`, `; true` or
/// `|| exit 0`.
static MASK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\|\||;)\s*(?:true|:|exit 0)\s*$").expect("valid regex"));
/// A `sleep` or `timeout` duration, not an option's value such as `--timeout 30`.
static WAIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[\s;&|(])(sleep|timeout)\s+\d+(?:\.\d+)?[smhd]?\b").expect("valid regex")
});
/// Programs whose failure is expected or reports a fact: clean-ups, which fail when
/// there is nothing to clean, and searches and comparisons, which exit 1 when nothing
/// matches or the inputs differ.
const EXPECTED_FAILURES: [&str; 12] = [
    "rm", "rmdir", "kill", "pkill", "killall", "taskkill", "mkdir", "grep", "rg", "diff", "cmp",
    "test",
];
/// Programs that filter what they read, as `tail` and `head` do, hiding the exit status
/// of the command piped into them.
const FILTERS: [&str; 10] = [
    "grep", "rg", "sed", "awk", "cut", "sort", "uniq", "tr", "tee", "wc",
];
static PASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)test result: ok|passed|# pass|\bok\b").expect("valid regex"));

/// How a command runs tests, if it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PipeCheck {
    /// Runs a known test, build or lint runner.
    pub runner: bool,
    /// Pipes the runner's output straight into `tail` or `head`.
    pub piped: bool,
    /// Pipes the runner's output straight into another filter in `FILTERS`.
    pub filtered: bool,
    /// The piped runner runs over `ssh`, where the remote shell's settings are unknown.
    pub remote: bool,
    /// Each runner piped into a filter runs with `pipefail` on, or the command right
    /// after its pipeline reads `PIPESTATUS` (zsh: `pipestatus`).
    pub guarded: bool,
}

/// Whether a simple command turns `pipefail` on (`Some(true)`) or off
/// (`Some(false)`): `set -o`/`+o pipefail` (or a flag cluster such as `-euo`),
/// `shopt -so`/`-uo pipefail`, or zsh's `setopt`/`unsetopt pipefail`, whose option
/// names ignore case and underscores and take a `no` prefix. A subshell or group,
/// as in `(set -o pipefail; …)`, sets it for the commands inside.
fn pipefail_setting(words: &[&str]) -> Option<bool> {
    let words: Vec<&str> = words
        .iter()
        .map(|w| w.trim_start_matches(['(', '{']))
        .filter(|w| !w.is_empty())
        .collect();
    let (first, rest) = words.split_first()?;
    match program(first).as_str() {
        "set" => rest.windows(2).rev().find_map(|p| {
            let flags = p[0].strip_suffix('o').filter(|_| p[1] == "pipefail")?;
            let on = flags.strip_prefix('-').map(|_| true);
            on.or_else(|| flags.strip_prefix('+').map(|_| false))
        }),
        "shopt" if rest.contains(&"pipefail") => {
            let flags: String = rest.iter().filter_map(|w| w.strip_prefix('-')).collect();
            match (
                flags.contains('o'),
                flags.contains('s'),
                flags.contains('u'),
            ) {
                (true, true, false) => Some(true),
                (true, false, true) => Some(false),
                _ => None,
            }
        }
        cmd @ ("setopt" | "unsetopt") => rest.iter().rev().find_map(|w| {
            let on = cmd == "setopt";
            match w.to_ascii_lowercase().replace('_', "").as_str() {
                "pipefail" => Some(on),
                "nopipefail" => Some(!on),
                _ => None,
            }
        }),
        _ => None,
    }
}

/// Whether the command right after the pipeline that segment `i` starts reads that
/// pipeline's exit statuses; any later command has replaced them with its own.
fn status_read_after(segs: &[Segment], i: usize) -> bool {
    (i..segs.len())
        .find(|&k| !segs[k].piped)
        .is_some_and(|end| {
            segs.get(end + 1).is_some_and(|next| {
                next.words
                    .iter()
                    .any(|w| w.contains("PIPESTATUS") || w.contains("pipestatus"))
            })
        })
}

/// Judges each segment of a command: a runner whose segment pipes into a filter, or an
/// `ssh` segment whose remote command does.
#[must_use]
pub fn pipe_check(cmd: &str) -> PipeCheck {
    let segs = split(cmd);
    let mut check = PipeCheck::default();
    let mut pipefail = false;
    let mut local_pipe = false;
    let mut all_guarded = true;
    for (i, seg) in segs.iter().enumerate() {
        let words = command_words(&seg.words);
        if let Some(on) = pipefail_setting(&words) {
            pipefail = on;
        }
        let (into_tail, into_filter) = piped_into(&segs, i);
        let remote = match words.first() {
            Some(w) if program(w) == "ssh" => ssh_remote(&words[1..]).map(|r| pipe_check(&r)),
            _ => None,
        };
        let runner = match remote {
            Some(inner) if inner.runner => {
                if !(into_tail || into_filter) && (inner.piped || inner.filtered) {
                    check.piped |= inner.piped;
                    check.filtered |= inner.filtered;
                    check.remote = true;
                }
                true
            }
            Some(_) => false,
            None => runs_tests(&words),
        };
        check.runner |= runner;
        if runner && (into_tail || into_filter) {
            check.piped |= into_tail;
            check.filtered |= into_filter;
            local_pipe = true;
            all_guarded &= pipefail || status_read_after(&segs, i);
        }
    }
    check.guarded = local_pipe && all_guarded;
    check
}

/// Whether segment `i` pipes into `tail` or `head`, and whether into another filter.
fn piped_into(segs: &[Segment], i: usize) -> (bool, bool) {
    let next = segs
        .get(i + 1)
        .filter(|_| segs[i].piped)
        .and_then(|next| command_words(&next.words).first().map(|w| program(w)));
    let next = next.as_deref();
    (
        next.is_some_and(|p| matches!(p, "tail" | "head")),
        next.is_some_and(|p| FILTERS.contains(&p)),
    )
}

/// Programs that run the command after them, as in `agent-heavy -- cargo test`.
const WRAPPERS: [&str; 9] = [
    "agent-heavy",
    "nice",
    "timeout",
    "env",
    "nohup",
    "time",
    "sudo",
    "do",
    "then",
];

/// Whether a simple command runs a test runner, directly or behind wrappers with
/// their options and numeric arguments, such as `timeout 600` or `rtk test`.
fn runs_tests(words: &[&str]) -> bool {
    let mut j = 0;
    while j < words.len() {
        if RUNNER.is_match(&command_line(&words[j..])) {
            return true;
        }
        let w = words[j];
        let p = program(w);
        if p == "rtk"
            && words
                .get(j + 1)
                .is_some_and(|n| matches!(*n, "test" | "err" | "bypass" | "proxy"))
        {
            j += 2;
        } else if WRAPPERS.contains(&p.as_str())
            || w.starts_with('-')
            || is_assignment(w)
            || is_duration(w)
        {
            j += 1;
        } else {
            return false;
        }
    }
    false
}

/// A number with an optional `s`, `m`, `h` or `d` suffix, such as `600` or `10m`.
fn is_duration(w: &str) -> bool {
    let digits = w.trim_end_matches(['s', 'm', 'h', 'd']);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Words joined by spaces, with the first as a bare program name.
fn command_line(words: &[&str]) -> String {
    let mut line = words.first().map(|w| program(w)).unwrap_or_default();
    for w in words.iter().skip(1) {
        line.push(' ');
        line.push_str(w);
    }
    line
}

/// Whether test output shows a failure.
#[must_use]
pub fn shows_failure(text: &str) -> bool {
    FAIL.is_match(text)
}

/// Whether test output shows a pass.
#[must_use]
pub fn shows_pass(text: &str) -> bool {
    PASS.is_match(text)
}

/// Whether command output shows a failure or an error line.
#[must_use]
pub fn shows_error(text: &str) -> bool {
    shows_failure(text) || ERROR.is_match(text)
}

/// Whether a command discards its exit status at its end, as `|| true` does, unless
/// what it masks is a failure `failure_expected` allows.
#[must_use]
pub fn masks_exit(cmd: &str) -> bool {
    MASK.is_match(cmd) && !failure_expected(cmd, 2)
}

/// Whether the simple command `from_end` places from the end of `cmd` (1 for the last)
/// is one whose failure is expected or reports a fact: a program in
/// `EXPECTED_FAILURES`, or `docker rm`, `rmi`, `stop` or `kill`.
#[must_use]
pub fn failure_expected(cmd: &str, from_end: usize) -> bool {
    let segs = split(cmd);
    let Some(seg) = segs.len().checked_sub(from_end).and_then(|i| segs.get(i)) else {
        return false;
    };
    let words = command_words(&seg.words);
    match words.first().map(|w| program(w)).as_deref() {
        Some("docker") => words
            .get(1)
            .is_some_and(|w| matches!(*w, "rm" | "rmi" | "stop" | "kill")),
        Some(p) => EXPECTED_FAILURES.contains(&p),
        None => false,
    }
}

/// A command with each `sleep` and `timeout` duration written as `N`, so the checks of a
/// polling loop whose waits grow compare equal.
#[must_use]
pub fn without_waits(cmd: &str) -> std::borrow::Cow<'_, str> {
    WAIT.replace_all(cmd, "${1}${2} N")
}
