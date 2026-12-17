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
    /// Each runner piped into a filter runs with `pipefail` on in its shell, or the
    /// command right after its pipeline hands its `PIPESTATUS` (zsh: `pipestatus`)
    /// on, as `exit "${PIPESTATUS[0]}"` does (see `status_read_after`).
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

/// The arrays holding a pipeline's exit statuses: bash's `PIPESTATUS` and zsh's
/// `pipestatus`.
const STATUS_ARRAYS: [&str; 2] = ["PIPESTATUS", "pipestatus"];

/// Builtins that may lead an assignment, as in `local rc=${PIPESTATUS[0]}`.
const DECLARERS: [&str; 6] = [
    "local", "declare", "typeset", "readonly", "export", "integer",
];

/// Keywords that may come before a command, as `then` does in `then exit 1`.
const LEADING_KEYWORDS: [&str; 5] = ["if", "elif", "then", "do", "{"];

/// A word's text outside single quotes, with the quotes dropped: what the shell
/// expands, since `$` expands inside double quotes but not inside single ones.
fn expanded(raw: &str) -> String {
    let (mut single, mut double) = (false, false);
    let mut text = String::new();
    for c in raw.chars() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ if !single => text.push(c),
            _ => {}
        }
    }
    text
}

/// A word as bytes, with each quote and each byte between quotes as `_`, so quoted
/// parentheses are not read as subshells.
fn unquoted(raw: &str) -> Vec<u8> {
    let mut quote = None;
    raw.bytes()
        .map(|b| match (quote, b) {
            (Some(q), _) if b == q => {
                quote = None;
                b'_'
            }
            (Some(_), _) => b'_',
            (None, b'\'' | b'"') => {
                quote = Some(b);
                b'_'
            }
            (None, _) => b,
        })
        .collect()
}

/// Whether a word expands one of the variables `names`, as `$rc`, `${rc}`,
/// `"${PIPESTATUS[0]}"` or zsh's `$pipestatus[1]` do; single-quoted text, as in
/// `echo '${PIPESTATUS[0]}'`, and bare text such as `echo PIPESTATUS` do not.
fn expands(raw: &str, names: &[String]) -> bool {
    let text = expanded(raw);
    names.iter().any(|name| {
        ["$", "${"].iter().any(|sigil| {
            let pattern = format!("{sigil}{name}");
            text.match_indices(&pattern).any(|(at, _)| {
                !text[at + pattern.len()..]
                    .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        })
    })
}

/// The subshells a segment enters and leaves: `lead` subshells opened by `(` at the
/// start of its first word, before its command runs, then in order the `$(`
/// substitutions and other word-initial `(` it opens (`true`) and the `)` that close
/// one (`false`). `((`, `$((` and their `))` are arithmetic, not subshells.
///
/// shortcut: a `case` pattern's `)` reads as closing a subshell.
#[derive(Default)]
struct Scopes {
    lead: usize,
    events: Vec<bool>,
}

fn scopes(raw: &[String]) -> Scopes {
    let mut scopes = Scopes::default();
    let mut arithmetic = 0usize;
    for (n, word) in raw.iter().enumerate() {
        let b = unquoted(word);
        let mut j = 0;
        if b.starts_with(b"((") {
            arithmetic += 1;
            j = 2;
        } else if n == 0 {
            while b.get(j) == Some(&b'(') {
                scopes.lead += 1;
                j += 1;
            }
        }
        while j < b.len() {
            let rest = &b[j..];
            if rest.starts_with(b"$((") {
                arithmetic += 1;
                j += 3;
            } else if rest.starts_with(b"$(") || (j == 0 && rest[0] == b'(') {
                scopes.events.push(true);
                j += if rest[0] == b'$' { 2 } else { 1 };
            } else if arithmetic > 0 && rest.starts_with(b"))") {
                arithmetic -= 1;
                j += 2;
            } else if rest[0] == b')' {
                scopes.events.push(false);
                j += 1;
            } else {
                j += 1;
            }
        }
    }
    scopes
}

/// The subshell depth at which each segment's command runs, and the depth after it.
fn depths(all: &[Scopes]) -> Vec<(usize, usize)> {
    let mut depth = 0usize;
    all.iter()
        .map(|s| {
            depth += s.lead;
            let inside = depth;
            for &open in &s.events {
                depth = if open {
                    depth + 1
                } else {
                    depth.saturating_sub(1)
                };
            }
            (inside, depth)
        })
        .collect()
}

/// A segment's command name and the raw words after it, past keywords such as `if`
/// or `then`, and whether it runs in a subshell it opens, as `(exit 1)` does.
fn command_of<'a>(seg: &'a Segment, scopes: &Scopes) -> Option<(String, &'a [String], bool)> {
    let at = seg
        .raw
        .iter()
        .position(|w| !LEADING_KEYWORDS.contains(&w.as_str()))?;
    let name = program(seg.words[at].trim_start_matches('('));
    Some((name, &seg.raw[at + 1..], scopes.lead > 0))
}

/// Whether a segment fails the shell or function: `exit` or `return` with no status
/// or one other than `0`, or `false`.
fn fails(seg: &Segment, scopes: &Scopes) -> bool {
    match command_of(seg, scopes) {
        Some((cmd, args, false)) if cmd == "exit" || cmd == "return" => {
            args.first().is_none_or(|a| expanded(a) != "0")
        }
        Some((cmd, _, false)) => cmd == "false",
        _ => false,
    }
}

/// Whether segment `k` hands on a status held in `names`: `exit` or `return` with
/// it, or a test of it, such as `[ "$rc" -eq 0 ]`, followed by a command that fails
/// the shell, as `|| exit 1` or `then exit 1` is. As the last command, a test of it
/// or a subshell's `(exit "$rc")` hands it on too, as the command's own status. An
/// `exit` inside a subshell, as in `(…; exit "$rc"); echo done`, hands it on only if
/// nothing runs after that subshell.
///
/// shortcut: a test's direction is not read, so `[ "$rc" -eq 0 ] && exit 1`
/// counts as well.
fn carries_status(
    segs: &[Segment],
    all: &[Scopes],
    depth: &[(usize, usize)],
    k: usize,
    names: &[String],
) -> bool {
    let Some((cmd, args, subshell)) = command_of(&segs[k], &all[k]) else {
        return false;
    };
    let last = k + 1 == segs.len();
    let reads = args.iter().any(|a| expands(a, names));
    match cmd.as_str() {
        "exit" | "return" if subshell => reads && last,
        "exit" | "return" => reads && depth[k + 1..].iter().all(|d| d.0 >= depth[k].0),
        "[" | "[[" | "test" => {
            reads && (last || segs.get(k + 1).is_some_and(|n| fails(n, &all[k + 1])))
        }
        _ => false,
    }
}

/// The variables a segment made only of assignments, as `rc=${PIPESTATUS[0]}` or
/// `local rc=$status` is, sets from one of `names`. An assignment before a command,
/// as in `rc=$status make`, sets it for that command only.
fn captured(seg: &Segment, names: &[String]) -> Vec<String> {
    let mut words = seg.words.iter().zip(&seg.raw).peekable();
    words.next_if(|(w, _)| DECLARERS.contains(&w.as_str()));
    let mut found = Vec::new();
    for (w, raw) in words {
        if w.starts_with('-') {
            continue;
        }
        let Some(eq) = w.find('=').filter(|_| is_assignment(w)) else {
            return Vec::new();
        };
        if expands(raw, names) {
            found.push(w[..eq].to_owned());
        }
    }
    found
}

/// Whether the exit statuses of the pipeline that segment `i` starts are handed on:
/// the command right after it exits or returns with one or tests one before
/// exiting, or saves one in a variable that a later command hands on so. Printing a
/// status, as `echo ${PIPESTATUS[0]}` does, or saving it without checking it hands
/// nothing on, and any other command replaces the statuses with its own. A pipeline
/// whose subshell closes before the read, as in `(cargo test | tail); exit
/// ${PIPESTATUS[0]}`, leaves only the subshell's status to read.
fn status_read_after(segs: &[Segment], all: &[Scopes], depth: &[(usize, usize)], i: usize) -> bool {
    let Some(end) = (i..segs.len()).find(|&k| !segs[k].piped) else {
        return false;
    };
    if depth[end].1 < depth[i].0 {
        return false;
    }
    let arrays: Vec<String> = STATUS_ARRAYS.map(str::to_owned).to_vec();
    let mut saved: Vec<String> = Vec::new();
    for k in end + 1..segs.len() {
        let names = if k == end + 1 { &arrays } else { &saved };
        if carries_status(segs, all, depth, k, names) {
            return true;
        }
        let more = captured(&segs[k], names);
        if k == end + 1 && more.is_empty() {
            return false;
        }
        saved.extend(more);
    }
    false
}

/// Judges each segment of a command: a runner whose segment pipes into a filter, or an
/// `ssh` segment whose remote command does.
///
/// `pipefail` is followed per shell: a subshell, `(…)` or `$(…)`, starts with the
/// setting of the shell around it and loses its own changes when it closes, and a
/// command in a pipeline or sent to the background with `&` runs in a subshell, so
/// its `set -o pipefail` changes nothing after it.
#[must_use]
pub fn pipe_check(cmd: &str) -> PipeCheck {
    let segs = split(cmd);
    let all: Vec<Scopes> = segs.iter().map(|s| scopes(&s.raw)).collect();
    let depth = depths(&all);
    let mut check = PipeCheck::default();
    let mut pipefail = false;
    let mut outer: Vec<bool> = Vec::new();
    let mut local_pipe = false;
    let mut all_guarded = true;
    for (i, seg) in segs.iter().enumerate() {
        outer.extend(std::iter::repeat_n(pipefail, all[i].lead));
        let words = command_words(&seg.words);
        let in_pipeline = seg.piped || i.checked_sub(1).is_some_and(|p| segs[p].piped);
        if !(in_pipeline || seg.background)
            && let Some(on) = pipefail_setting(&words)
        {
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
            all_guarded &= pipefail || status_read_after(&segs, &all, &depth, i);
        }
        pipefail = after_scopes(&mut outer, pipefail, &all[i].events);
    }
    check.guarded = local_pipe && all_guarded;
    check
}

/// The `pipefail` setting after a segment's subshells open and close: each one
/// opened saves the setting in `outer`, and each one closed restores it.
fn after_scopes(outer: &mut Vec<bool>, mut pipefail: bool, events: &[bool]) -> bool {
    for &open in events {
        if open {
            outer.push(pipefail);
        } else if let Some(was) = outer.pop() {
            pipefail = was;
        }
    }
    pipefail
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
