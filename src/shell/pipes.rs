//! Test, build and lint runners piped into a filter, exit masks, and the markers of
//! their outcome.

use std::sync::LazyLock;

use regex::Regex;

use super::{Segment, command_words, is_assignment, program, split, ssh_remote};

#[path = "pipes_masks.rs"]
mod masks;
pub use masks::masks_exit;

/// A test, build or lint runner at the start of a command, optionally behind a package
/// runner.
static RUNNER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:npx|bunx|uv run|poetry run|python3? -m|py -m) )?(?:cargo (?:nextest run|test|build|check|clippy)|pytest|vitest|jest|node --test|npm (?:run (?:test|build)|test)|go (?:test|vet)|dotnet test|tsc|make|eslint|ruff|mypy|gradle)(?: |$)",
    )
    .expect("valid regex")
});
// shortcut: failure and pass markers cover cargo, pytest, TAP and node output; other
// runners' wording shows as "no pass or fail line". Extend the patterns per runner.
static FAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)test result: FAILED|\bFAILED\b|^\s*(?:--- )?FAIL\b|\b[1-9]\d* failed|# fail [1-9]|^# (?:FAIL|ERROR):[ \t]+[1-9][0-9]*[ \t]*\r?$|[ \t]\[FAIL\][ \t]*\r?$|\bnot ok \d|panicked at|error: test failed|error: could not compile",
    )
    .expect("valid regex")
});
/// An error line, such as `error[E0308]:`, `error TS2322`, `ERROR: relation`,
/// `ValueError:`, `Traceback (most recent call last):`, `fatal:`, `command not found`
/// or `npm ERR!`, on a line not starting `#`, as a summary such as automake's
/// `# ERROR: 0` does.
static ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^(?:[^#\n].*?)?(?:\berror(?:\[\w+\])?[: ]|\bfatal:|\bcommand not found\b|\bnpm err!|(?-i:\bTraceback \(most recent call last\):|\b[A-Z][A-Za-z0-9]*(?:Error|Exception):))",
    )
    .expect("valid regex")
});
/// A `sleep` or `timeout` duration, not an option's value such as `--timeout 30`.
static WAIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r##"(^|[\s;&|('"`])(sleep|timeout)\s+\d+(?:\.\d+)?[smhd]?\b"##).expect("valid regex")
});
/// Programs whose failure is expected or reports a fact: clean-ups, which fail when
/// there is nothing to clean, and searches and comparisons, which exit 1 when nothing
/// matches or the inputs differ.
const EXPECTED_FAILURES: [&str; 12] = [
    "rm", "rmdir", "kill", "pkill", "killall", "taskkill", "mkdir", "grep", "rg", "diff", "cmp",
    "test",
];
/// Searches and comparisons, which exit 1 when nothing matches or the inputs differ.
const SEARCHES: [&str; 5] = ["grep", "rg", "diff", "cmp", "test"];
/// Programs that filter what they read, as `tail` and `head` do, hiding the exit status
/// of the command piped into them.
const FILTERS: [&str; 14] = [
    "grep",
    "rg",
    "sed",
    "awk",
    "cut",
    "sort",
    "uniq",
    "tr",
    "tee",
    "wc",
    "select-string",
    "findstr",
    "less",
    "jq",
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
    /// Each runner piped into a filter keeps its failure in the command's exit status:
    /// `pipefail` is on together with `errexit` (`-e`), the pipeline's status is the
    /// command's exit, or the command right after the pipeline hands the runner's
    /// status on (see `status_read_after`).
    pub guarded: bool,
}

/// Shell options that govern whether a piped failure ends the command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ShellOpts {
    pipefail: bool,
    errexit: bool,
}

/// Option changes a single command makes, if any.
#[derive(Debug, Clone, Copy, Default)]
struct OptionChanges {
    pipefail: Option<bool>,
    errexit: Option<bool>,
}

/// Whether a simple command turns `pipefail` or `errexit` on (`Some(true)`) or off
/// (`Some(false)`): `set -o`/`+o` (including combined flag clusters such as `-euo`,
/// `-oe` or `-e`), `shopt -so`/`-uo`, or zsh's `setopt`/`unsetopt`. A subshell or
/// group, as in `(set -o pipefail; …)`, sets it for the commands inside, and a
/// leading keyword, as in `then set -o pipefail`, is passed over. `set` reads no
/// option after `--` or `-`.
fn option_changes(words: &[&str]) -> OptionChanges {
    let words: Vec<&str> = words
        .iter()
        .map(|w| w.trim_start_matches(['(', '{']).trim_end_matches(')'))
        .filter(|w| !w.is_empty())
        .skip_while(|w| LEADING_KEYWORDS.contains(w))
        .collect();
    let Some((first, rest)) = words.split_first() else {
        return OptionChanges::default();
    };
    match program(first).as_str() {
        "set" => parse_set_options(rest),
        "shopt" => parse_shopt_options(rest),
        cmd @ ("setopt" | "unsetopt") => parse_setopt_options(cmd == "setopt", rest),
        _ => OptionChanges::default(),
    }
}

/// Parses `set` option clusters such as `-euo pipefail`, `-oe pipefail` or `+e`.
fn parse_set_options(args: &[&str]) -> OptionChanges {
    let mut out = OptionChanges::default();
    let mut iter = args.iter().copied();
    while let Some(w) = iter.next() {
        if w == "--" || w == "-" {
            break;
        }
        let mut chars = w.chars();
        let on = match chars.next() {
            Some('-') => true,
            Some('+') => false,
            _ => continue,
        };
        let letters = chars.as_str();
        if !letters.chars().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        for c in letters.chars() {
            match c {
                'e' => out.errexit = Some(on),
                'o' => {
                    if let Some(opt) = iter.next() {
                        match opt {
                            "pipefail" => out.pipefail = Some(on),
                            "errexit" => out.errexit = Some(on),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Parses `shopt -so`/`-uo` option changes for `pipefail` and `errexit`.
fn parse_shopt_options(rest: &[&str]) -> OptionChanges {
    let mut flags = String::new();
    let mut names = Vec::new();
    for &w in rest {
        if let Some(f) = w.strip_prefix('-') {
            flags.push_str(f);
        } else {
            names.push(w);
        }
    }
    let on = match (
        flags.contains('o'),
        flags.contains('s'),
        flags.contains('u'),
    ) {
        (true, true, false) => true,
        (true, false, true) => false,
        _ => return OptionChanges::default(),
    };
    let mut out = OptionChanges::default();
    for name in names {
        match name {
            "pipefail" => out.pipefail = Some(on),
            "errexit" => out.errexit = Some(on),
            _ => {}
        }
    }
    out
}

/// Parses zsh `setopt`/`unsetopt` option names, ignoring case and underscores.
fn parse_setopt_options(set: bool, rest: &[&str]) -> OptionChanges {
    let mut out = OptionChanges::default();
    for &w in rest {
        match w.to_ascii_lowercase().replace('_', "").as_str() {
            "pipefail" => out.pipefail = Some(set),
            "nopipefail" => out.pipefail = Some(!set),
            "errexit" => out.errexit = Some(set),
            "noerrexit" => out.errexit = Some(!set),
            _ => {}
        }
    }
    out
}

/// Dollar-expanded (`$rc`, `${PIPESTATUS[0]`) and bare arithmetic (`rc`,
/// `PIPESTATUS[0]`) references that read a target exit status.
struct StatusNames {
    dollar: Vec<String>,
    bare: Vec<String>,
}

/// The references that read variable `name`: `$name`, `${name`, and bare `name`
/// inside arithmetic `(( ... ))`.
fn reads_of(name: &str) -> Vec<String> {
    vec![format!("${name}"), format!("${{{name}")]
}

/// The references that read the exit status of a pipeline's stage `stage`, counted
/// from 0: bash's `${PIPESTATUS[stage]}`, or for the first stage `$PIPESTATUS`, which
/// bash reads as `${PIPESTATUS[0]}`, and zsh's `$pipestatus[stage + 1]`. When
/// `pipefail` is on, `$?` also carries the runner's status. Every stage's status, as
/// `${PIPESTATUS[@]}` gives, does not count: bash's `exit` and `[` given it fail
/// whatever the stage did.
fn status_reads(stage: usize, include_last_status: bool) -> StatusNames {
    let mut dollar = vec![
        format!("${{PIPESTATUS[{stage}]"),
        format!("$pipestatus[{}]", stage + 1),
        format!("${{pipestatus[{}]", stage + 1),
    ];
    let mut bare = vec![
        format!("PIPESTATUS[{stage}]"),
        format!("pipestatus[{}]", stage + 1),
    ];
    if stage == 0 {
        dollar.extend(reads_of("PIPESTATUS"));
        bare.push("PIPESTATUS".to_owned());
    }
    if include_last_status {
        dollar.push("$?".to_owned());
        dollar.push("${?".to_owned());
    }
    StatusNames { dollar, bare }
}

#[cfg(test)]
thread_local! {
    /// The segments `status_read_after` has looked at, so tests can bound its work.
    pub(super) static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Builtins that may lead an assignment, as in `local rc=${PIPESTATUS[0]}`.
const DECLARERS: [&str; 6] = [
    "local", "declare", "typeset", "readonly", "export", "integer",
];

/// Keywords that may come before a command, as `then` or `else` does in `else exit 1`.
const LEADING_KEYWORDS: [&str; 6] = ["if", "elif", "then", "else", "do", "{"];

/// Keywords introducing a condition whose failure does not trigger `errexit`.
const CONDITION_KEYWORDS: [&str; 5] = ["if", "elif", "while", "until", "!"];

/// A word's text outside single quotes, with the quotes dropped and `_` for each
/// character a backslash escapes: what the shell expands, since `$` expands inside
/// double quotes but not inside single ones or after a backslash.
fn expanded(raw: &str) -> String {
    let (mut single, mut double) = (false, false);
    let mut text = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => single = !single,
            _ if single => {}
            '"' => double = !double,
            '\\' => text.extend(chars.next().map(|_| '_')),
            _ => text.push(c),
        }
    }
    text
}

/// A word as bytes, with each quote and each byte between quotes as `_`, so quoted
/// parentheses are not read as subshells.
pub(crate) fn unquoted(raw: &str) -> Vec<u8> {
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

/// Whether a word expands one of `reads` (see `reads_of` and `status_reads`) with
/// no more of a name or an index after it, as `$rc`, `${rc}`, `"${PIPESTATUS[0]}"`
/// or zsh's `$pipestatus[1]` do; single-quoted text, as in
/// `echo '${PIPESTATUS[0]}'`, and bare text such as `echo PIPESTATUS` do not.
fn expands(raw: &str, reads: &[String]) -> bool {
    let text = expanded(raw);
    reads.iter().any(|read| {
        text.match_indices(read.as_str()).any(|(at, _)| {
            !text[at + read.len()..]
                .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '[')
        })
    })
}

/// Whether an arithmetic word inside `(( ... ))` reads one of `names`, either with `$`
/// or bare as in `(( PIPESTATUS[0] == 0 ))` or `(( rc == 0 ))`.
fn expands_arith(raw: &str, names: &StatusNames) -> bool {
    if expands(raw, &names.dollar) {
        return true;
    }
    let text = expanded(raw);
    names.bare.iter().any(|name| {
        text.match_indices(name.as_str()).any(|(at, _)| {
            let before_ok = !text[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
            let after_ok = !text[at + name.len()..]
                .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '[');
            before_ok && after_ok
        })
    })
}

/// The subshells a segment enters and leaves: `lead` subshells opened by `(` at the
/// start of its first word, before its command runs, then in order the `$(`
/// substitutions and other word-initial `(` it opens (`true`) and the `)` that close
/// one (`false`). `((`, `$((` and their `))` are arithmetic, and `=(` opens an array,
/// not subshells; either can span segments, as `for ((i=0; i<3; i++))` does.
///
/// shortcut: a `case` pattern's `)` reads as closing a subshell, and a `(` inside
/// a word in arithmetic, as in `$((2*(3+4)))`, is not matched.
#[derive(Default)]
struct Scopes {
    lead: usize,
    events: Vec<bool>,
}

/// What a `(` still open opened.
enum Open {
    Subshell,
    Arithmetic,
    Array,
}

/// Index of the command word in `raw` after leading keywords and any function header,
/// where a leading `(` opens a subshell before the segment's command runs.
fn command_start(raw: &[String]) -> usize {
    let trimmed: Vec<&str> = raw.iter().map(String::as_str).collect();
    let i = trimmed
        .iter()
        .take_while(|w| LEADING_KEYWORDS.contains(w))
        .count();
    i + fn_header_len(&trimmed[i..]).unwrap_or(0)
}

/// A segment's `Scopes`, given what the segments before it left `open`.
fn scopes(raw: &[String], open: &mut Vec<Open>) -> Scopes {
    let mut scopes = Scopes::default();
    let lead_word = command_start(raw);
    for (n, word) in raw.iter().enumerate() {
        let raw_b = unquoted(word);
        let b = raw_b.strip_suffix(b"()").unwrap_or(&raw_b);
        let mut j = 0;
        if b.starts_with(b"((") {
            open.push(Open::Arithmetic);
            j = 2;
        } else if n == lead_word {
            while b.get(j) == Some(&b'(') {
                open.push(Open::Subshell);
                scopes.lead += 1;
                j += 1;
            }
        }
        while j < b.len() {
            let rest = &b[j..];
            let word_start = j == 0;
            j += 1;
            if rest.starts_with(b"$((") {
                open.push(Open::Arithmetic);
                j += 2;
            } else if rest.starts_with(b"=(") {
                open.push(Open::Array);
                j += 1;
            } else if rest.starts_with(b"$(") || (word_start && rest[0] == b'(') {
                open.push(Open::Subshell);
                scopes.events.push(true);
                j += usize::from(rest[0] == b'$');
            } else if rest[0] == b')' {
                match open.pop() {
                    Some(Open::Arithmetic) => j += usize::from(rest.starts_with(b"))")),
                    Some(Open::Array) => {}
                    _ => scopes.events.push(false),
                }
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

/// A segment's command: its name and the raw words after it, past keywords such as
/// `if` or `then`, and whether it runs in a subshell it opens, as `(exit 1)` and
/// `if (exit 1)` do.
type Command<'a> = (String, &'a [String], bool);

/// A segment's `Command`; none for a keyword alone, as `{` on its own line is.
fn command_of(seg: &Segment) -> Option<Command<'_>> {
    let at = seg
        .raw
        .iter()
        .position(|w| !LEADING_KEYWORDS.contains(&w.as_str()))?;
    let first = &seg.raw[at];
    if first.starts_with("((") {
        return Some(("((".to_owned(), &seg.raw[at..], false));
    }
    let name = program(seg.words[at].trim_matches(['(', ')']));
    Some((name, &seg.raw[at + 1..], first.starts_with('(')))
}

/// Whether a segment fails the shell: `exit` with no status or one other than `0`,
/// or, if it is the `last` command, `return` so or `false`. Elsewhere `false` only
/// sets the status, and `return` outside a function fails and the shell carries on.
fn fails(seg: &Segment, last: bool) -> bool {
    match command_of(seg) {
        Some((cmd, args, false)) if cmd == "exit" || (last && cmd == "return") => args
            .first()
            .is_none_or(|a| expanded(a).trim_end_matches(')') != "0"),
        Some((cmd, _, false)) => last && cmd == "false",
        _ => false,
    }
}

/// Whether a segment opens a nested `if`, either directly or right after `then`/`else`.
fn opens_nested_if(seg: &Segment) -> bool {
    let first = seg.raw.first().map(|s| s.trim_start_matches('('));
    first == Some("if")
        || (matches!(first, Some("then" | "else"))
            && seg
                .raw
                .get(1)
                .is_some_and(|s| s.trim_start_matches('(') == "if"))
}

/// Whether nothing runs after `segs[start..]` except closing `fi`/`}` delimiters
/// (and sibling `elif`/`else` branches of an enclosing `if`). `done` is not allowed
/// because a later loop iteration can overwrite a failing exit status.
fn only_after_if_or_group(segs: &[Segment], start: usize) -> bool {
    let mut iter = segs[start..].iter();
    while let Some(seg) = iter.next() {
        let first = seg.raw.first().map(|w| w.trim_start_matches('('));
        if matches!(first, Some("elif" | "else")) {
            let mut nested = usize::from(opens_nested_if(seg));
            let mut closed = false;
            for inner in iter.by_ref() {
                if opens_nested_if(inner) {
                    nested += 1;
                } else if inner.raw.first().map(|s| s.trim_start_matches('(')) == Some("fi") {
                    if nested == 0 {
                        closed = true;
                        break;
                    }
                    nested -= 1;
                }
            }
            if !closed {
                return false;
            }
        } else if !(seg.raw.len() == 1 && matches!(seg.raw[0].trim_end_matches(')'), "fi" | "}")) {
            return false;
        }
    }
    true
}

/// Whether nothing after segment `n` runs outside the shell `n` runs in.
fn ends_shell(depth: &[(usize, usize)], n: usize) -> bool {
    depth[n..].iter().all(|d| d.0 >= depth[n].0)
}

/// Whether an unconditional command inside `segs[start..end]` fails the shell.
fn branch_slice_fails(
    segs: &[Segment],
    depth: &[(usize, usize)],
    start: usize,
    end: usize,
    at_end: bool,
) -> bool {
    let last_exec = (start..end).rev().find(|&m| command_of(&segs[m]).is_some());
    let mut prev_cond = false;
    for (m, seg) in segs.iter().enumerate().take(end).skip(start) {
        if !prev_cond && fails(seg, at_end && Some(m) == last_exec) && ends_shell(depth, m) {
            return true;
        }
        prev_cond = seg.and || seg.or;
    }
    false
}

/// Whether the handler starting at `start` (a single command or `{ ... }` group)
/// fails the shell.
fn fails_branch(segs: &[Segment], depth: &[(usize, usize)], start: usize) -> bool {
    let Some(first_seg) = segs.get(start) else {
        return false;
    };
    if first_seg.raw.first().is_some_and(|w| w == "{") {
        let mut nested = 0usize;
        for (idx, seg) in segs.iter().enumerate().skip(start) {
            nested += seg.raw.iter().take_while(|w| *w == "{").count();
            let closes = seg
                .raw
                .iter()
                .filter(|w| w.trim_end_matches(')') == "}")
                .count();
            nested = nested.saturating_sub(closes);
            if nested == 0 {
                let at_end = only_after_if_or_group(segs, idx);
                return branch_slice_fails(segs, depth, start, idx, at_end);
            }
        }
        return false;
    }
    fails(first_seg, only_after_if_or_group(segs, start + 1)) && ends_shell(depth, start)
}

/// Whether any `then`/`else` branch of the `if`/`elif` block starting at `cond_idx`
/// fails the shell.
fn if_branches_fail(segs: &[Segment], depth: &[(usize, usize)], cond_idx: usize) -> bool {
    let (mut nested, mut fi_at, mut branch_start, mut branches) = (0usize, None, None, Vec::new());
    for (idx, seg) in segs.iter().enumerate().skip(cond_idx + 1) {
        let first = seg.raw.first().map(|w| w.trim_start_matches('('));
        if nested > 0 || first == Some("if") {
            if opens_nested_if(seg) {
                nested += 1;
            } else if first == Some("fi") {
                nested -= 1;
            }
            continue;
        }
        match first {
            Some("then") => {
                branch_start = Some(idx);
                nested = usize::from(opens_nested_if(seg));
            }
            Some("elif" | "else" | "fi") => {
                if let Some(start) = branch_start.take() {
                    branches.push((start, idx));
                }
                if first == Some("else") {
                    branch_start = Some(idx);
                    nested = usize::from(opens_nested_if(seg));
                } else if first == Some("fi") {
                    fi_at = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let at_end = only_after_if_or_group(segs, fi_at.unwrap_or(segs.len()));
    branches
        .into_iter()
        .any(|(s, e)| branch_slice_fails(segs, depth, s, e, at_end))
}

/// Whether a non-zero exit status from segment `k` reaches the shell's exit via
/// `|| exit 1`, `&& ... || exit 1`, `&& ...` at the end, or being the last command.
fn chain_or_exit_guards(segs: &[Segment], depth: &[(usize, usize)], k: usize) -> bool {
    if segs[k].or {
        return fails_branch(segs, depth, k + 1);
    }
    if segs[k].and {
        let Some(c) = (k..segs.len()).find(|&m| !(segs[m].and || segs[m].piped)) else {
            return false;
        };
        return if segs[c].or {
            fails_branch(segs, depth, c + 1)
        } else {
            only_after_if_or_group(segs, c + 1)
        };
    }
    only_after_if_or_group(segs, k + 1)
}

/// Whether segment `k` starts with `if` or `elif`.
fn starts_if(seg: &Segment) -> bool {
    seg.raw
        .first()
        .is_some_and(|w| matches!(w.trim_start_matches('('), "if" | "elif"))
}

/// Whether segment `k` hands on a status `names` read: `exit` with it, or a test of
/// it (`[`, `[[`, `test`, or arithmetic `(( ... ))`) whose failure ends the shell
/// via `|| exit 1`, `&& echo ok || exit 1`, `then`/`else exit 1`, or as the last
/// command. An `exit` inside a subshell hands it on only if nothing runs after that
/// subshell.
///
/// shortcut: a test's direction is not read, so `[ "$rc" -eq 0 ] && exit 1`
/// counts as well.
fn carries_status(
    segs: &[Segment],
    depth: &[(usize, usize)],
    k: usize,
    (cmd, args, _): Command<'_>,
    names: &StatusNames,
) -> bool {
    let last = k + 1 == segs.len();
    match cmd.as_str() {
        "exit" => args.iter().any(|a| expands(a, &names.dollar)) && ends_shell(depth, k),
        "return" => args.iter().any(|a| expands(a, &names.dollar)) && last,
        "[" | "[[" | "test" | "((" => {
            let reads = if cmd == "((" {
                args.iter().any(|a| expands_arith(a, names))
            } else {
                args.iter().any(|a| expands(a, &names.dollar))
            };
            if !reads {
                return false;
            }
            if starts_if(&segs[k]) {
                return if_branches_fail(segs, depth, k);
            }
            (segs[k].and && fails_branch(segs, depth, k + 1))
                || chain_or_exit_guards(segs, depth, k)
        }
        _ => false,
    }
}

/// The variables a segment made only of assignments, as `rc=${PIPESTATUS[0]}` or
/// `local rc=$status` is, sets, each with whether its value reads one of `names`. An
/// assignment before a command, as in `rc=$status make`, sets it for that command
/// only.
fn assignments(seg: &Segment, names: &[String]) -> Vec<(String, bool)> {
    let mut words = seg.words.iter().zip(&seg.raw).peekable();
    words.next_if(|(w, _)| DECLARERS.contains(&w.as_str()));
    let mut set = Vec::new();
    for (w, raw) in words {
        if w.starts_with('-') {
            continue;
        }
        let Some(eq) = w.find('=').filter(|_| is_assignment(w)) else {
            return Vec::new();
        };
        set.push((w[..eq].to_owned(), expands(raw, names)));
    }
    set
}

/// The segments after a pipeline that `status_read_after` looks at for a command
/// handing its status on. A check comes within a few commands of the pipeline or the
/// save; the bound keeps the search linear in the command's length when runners save
/// their statuses in distinct variables that are never replaced, which would
/// otherwise search on to the end after every runner. A check further on is missed,
/// so the run counts as unguarded.
pub(super) const STATUS_SEARCH_LIMIT: usize = 64;

/// Whether the exit status of segment `i`, a stage of a pipeline, is handed on: the
/// command right after the pipeline exits with it or tests it before exiting (see
/// `carries_status`), or saves it in a variable that a later command hands on so.
/// Another stage's status hands nothing on. Printing the status, as
/// `echo ${PIPESTATUS[0]}` does, or saving it without checking it hands nothing on,
/// any other command replaces the statuses with its own, and a later assignment, as
/// `rc=0` is, replaces a saved one, which ends the search. A pipeline whose subshell closes
/// before the read, as in `(cargo test | tail); exit ${PIPESTATUS[0]}`, leaves only
/// the subshell's status to read; one sent to the background with `&`, or followed
/// by `||`, hands nothing on to the command after it.
fn status_read_after(
    segs: &[Segment],
    depth: &[(usize, usize)],
    i: usize,
    include_last_status: bool,
) -> bool {
    let Some(end) = (i..segs.len()).find(|&k| !segs[k].piped) else {
        return false;
    };
    if depth[end].1 < depth[i].0 || segs[end].background || segs[end].or {
        return false;
    }
    let stage = segs[..i].iter().rev().take_while(|s| s.piped).count();
    let arrays = status_reads(stage, include_last_status);
    let mut saved = StatusNames {
        dollar: Vec::new(),
        bare: Vec::new(),
    };
    let mut first = true;
    for k in end + 1..segs.len().min(end + 1 + STATUS_SEARCH_LIMIT) {
        #[cfg(test)]
        SCANNED.with(|n| n.set(n.get() + 1));
        let Some(command) = command_of(&segs[k]) else {
            continue;
        };
        let names = if first { &arrays } else { &saved };
        if carries_status(segs, depth, k, command, names) {
            return true;
        }
        let set = assignments(&segs[k], &names.dollar);
        if first && !set.iter().any(|s| s.1) {
            return false;
        }
        first = false;
        saved
            .dollar
            .retain(|read| set.iter().all(|s| !reads_of(&s.0).contains(read)));
        saved.bare.retain(|bare| set.iter().all(|s| s.0 != *bare));
        for (var, reads) in set {
            if reads {
                saved.dollar.extend(reads_of(&var));
                saved.bare.push(var);
            }
        }
        if saved.dollar.is_empty() {
            return false;
        }
    }
    false
}

/// Number of words in a shell function header (`f()`, `f ()`, `function f`,
/// `function f()`, `function f ()`), if `words` starts with one.
fn fn_header_len(words: &[&str]) -> Option<usize> {
    let first = *words.first()?;
    if first == "function" && words.len() >= 2 {
        return Some(if words.get(2) == Some(&"()") { 3 } else { 2 });
    }
    if first.ends_with("()") {
        return Some(1);
    }
    if words.get(1) == Some(&"()") {
        return Some(2);
    }
    None
}

/// Enters any function body or `{` brace group at the start of `raw`, returning how
/// many leading header/brace tokens to skip before reading the segment's command.
fn enter_braces(
    raw: &[String],
    braces: &mut Vec<Option<ShellOpts>>,
    pending_fn: &mut bool,
    opts: ShellOpts,
) -> usize {
    let trimmed: Vec<&str> = raw
        .iter()
        .enumerate()
        .map(|(idx, w)| {
            if idx == 0 {
                w.trim_start_matches('(')
            } else {
                w.as_str()
            }
        })
        .collect();
    let mut skip = trimmed
        .iter()
        .take_while(|w| {
            matches!(
                **w,
                "if" | "elif" | "then" | "else" | "do" | "while" | "until" | "!"
            )
        })
        .count();
    if let Some(len) = fn_header_len(&trimmed[skip..]) {
        skip += len;
        *pending_fn = true;
    }
    let open_braces = trimmed[skip..].iter().take_while(|w| **w == "{").count();
    for _ in 0..open_braces {
        let saved = std::mem::take(pending_fn).then_some(opts);
        braces.push(saved);
    }
    skip += open_braces;
    if skip < trimmed.len() {
        *pending_fn = false;
    }
    skip
}

/// Closes any `}` brace groups in `raw`, restoring outer shell options when leaving a
/// function body.
fn exit_braces(
    raw: &[String],
    braces: &mut Vec<Option<ShellOpts>>,
    opts: &mut ShellOpts,
    chain: &mut ShellOpts,
) {
    for w in raw {
        if w.trim_end_matches(')') == "}"
            && let Some(Some(saved)) = braces.pop()
        {
            *opts = saved;
            *chain = ShellOpts::default();
        }
    }
}

/// Applies `changes` to `opts` (unconditional) or `chain` (after `&&` only). Turning
/// an option off always applies conservatively so conditional disables are not missed.
fn apply_options(
    opts: &mut ShellOpts,
    chain: &mut ShellOpts,
    changes: OptionChanges,
    prev_and: bool,
    prev_or: bool,
) {
    let apply = |opt: &mut bool, ch: &mut bool, val: Option<bool>| match val {
        Some(false) => {
            *opt = false;
            *ch = false;
        }
        Some(true) if !prev_and && !prev_or => *opt = true,
        Some(true) if !prev_or => *ch = true,
        _ => {}
    };
    apply(&mut opts.pipefail, &mut chain.pipefail, changes.pipefail);
    apply(&mut opts.errexit, &mut chain.errexit, changes.errexit);
}

/// Whether `errexit` at pipeline `end` propagates out of any enclosing subshells.
fn errexit_reaches_exit(
    segs: &[Segment],
    depth: &[(usize, usize)],
    outer: &[ShellOpts],
    end: usize,
) -> bool {
    if ends_shell(depth, end) {
        return true;
    }
    (end..segs.len())
        .find(|&k| depth[k].1 < depth[end].0)
        .is_none_or(|close| {
            let parent_e = outer.get(depth[close].1).is_some_and(|o| o.errexit);
            (parent_e && !segs[close].and && !segs[close].or)
                || chain_or_exit_guards(segs, depth, close)
        })
}

/// Whether active `pipefail` keeps pipeline `i..=end`'s failure in the command's exit.
fn pipefail_guards(
    segs: &[Segment],
    depth: &[(usize, usize)],
    outer: &[ShellOpts],
    effective: ShellOpts,
    i: usize,
    end: usize,
) -> bool {
    if segs[end].background {
        return false;
    }
    if starts_if(&segs[i]) {
        return if_branches_fail(segs, depth, end);
    }
    let first_kw = segs[i].raw.first().map(|w| w.trim_start_matches('('));
    if first_kw.is_some_and(|w| CONDITION_KEYWORDS.contains(&w)) {
        return false;
    }
    if effective.errexit
        && !segs[end].and
        && !segs[end].or
        && errexit_reaches_exit(segs, depth, outer, end)
    {
        return true;
    }
    chain_or_exit_guards(segs, depth, end)
}

/// Bound nested command parsing to two launches, such as ssh followed by bash -lc.
const SHELL_DEPTH: u8 = 2;

/// A shell's -c operand and its own options. Arguments after the operand are data.
fn inline_script<'a>(words: &[&'a str]) -> Option<(&'a str, ShellOpts)> {
    let (exe, args) = words.split_first()?;
    if !matches!(
        program(exe).as_str(),
        "sh" | "bash" | "dash" | "zsh" | "ksh"
    ) {
        return None;
    }
    let mut flags = args.iter().copied();
    let mut command = false;
    let mut noexec = false;
    let mut opts = ShellOpts::default();
    let body = loop {
        match flags.next()? {
            "--rcfile" | "--init-file" => {
                flags.next()?;
            }
            "--" | "-" => break flags.next()?,
            "--help" | "--version" => return None,
            a if a.starts_with("--") => continue,
            a if a.starts_with(['-', '+']) => {
                let on = a.starts_with('-');
                command |= on && a.contains('c');
                let value = if a.contains(['o', 'O']) {
                    flags.next()?
                } else {
                    ""
                };
                if a.contains('n') || (a.contains('o') && value == "noexec") {
                    noexec = on;
                }
                let change = parse_set_options(&[a, value]);
                opts.pipefail = change.pipefail.unwrap_or(opts.pipefail);
                opts.errexit = change.errexit.unwrap_or(opts.errexit);
            }
            body => break body,
        }
    };
    (command && !noexec).then_some((body, opts))
}

/// The script a quoted operand hands to the shell it starts. This shell has already
/// replaced each `$` value outside single quotes, so `_` stands for it here.
fn handed_down(raw: &str) -> String {
    let (mut single, mut double) = (false, false);
    let mut text = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\'', _) if !double => single = !single,
            ('"', _) if !single => double = !double,
            ('\\', Some('$' | '\\')) if !single => text.extend(chars.next()),
            ('$', Some('{')) if !single => {
                text.push('_');
                chars.by_ref().find(|c| *c == '}');
            }
            ('$', Some('?' | 'A'..='Z' | 'a'..='z' | '_')) if !single => {
                text.push('_');
                chars.next();
                while chars
                    .next_if(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .is_some()
                {}
            }
            _ => text.push(c),
        }
    }
    text
}

fn nested_runner(words: &[&str], seg: &Segment, remaining: u8) -> Option<PipeCheck> {
    let left = remaining.checked_sub(1)?;
    if let Some((body, opts)) = inline_script(words) {
        let at = seg.words.iter().position(|w| w == body)?;
        return Some(check_pipes(&handed_down(&seg.raw[at]), opts, left));
    }
    let (exe, args) = words.split_first()?;
    if program(exe) != "ssh" {
        return None;
    }
    let mut inner = check_pipes(&ssh_remote(args)?, ShellOpts::default(), left);
    inner.remote = inner.piped || inner.filtered;
    Some(inner)
}

fn classify_runner(words: &[&str], seg: &Segment, local_filter: bool, remaining: u8) -> PipeCheck {
    let words = runner_words(words);
    let runner = if let Some(inner) = nested_runner(words, seg, remaining) {
        // A filter outside ssh belongs to the caller, even through a shell -c.
        if !local_filter || !inner.remote {
            return inner;
        }
        inner.runner
    } else {
        RUNNER.is_match(&command_line(words))
    };
    PipeCheck {
        runner,
        ..PipeCheck::default()
    }
}

/// Judges each segment of a command: a runner whose segment pipes into a filter, or an
/// `ssh` segment whose remote command does.
///
/// `pipefail` and `errexit` are followed per shell: a subshell, `(…)` or `$(…)`, or a
/// function body `{ … }` starts with the setting of the shell around it and loses its
/// own changes when it closes; a command in a pipeline or sent to the background with
/// `&` runs in a subshell, and an enable after `&&` lasts only through that `&&` chain.
#[must_use]
pub fn pipe_check(cmd: &str) -> PipeCheck {
    check_pipes(cmd, ShellOpts::default(), SHELL_DEPTH)
}

fn check_pipes(cmd: &str, mut opts: ShellOpts, remaining: u8) -> PipeCheck {
    let segs = split(cmd);
    let mut open = Vec::new();
    let all: Vec<Scopes> = segs.iter().map(|s| scopes(&s.raw, &mut open)).collect();
    let depth = depths(&all);
    let mut check = PipeCheck::default();
    let mut chain = ShellOpts::default();
    let (mut outer, mut braces) = (Vec::new(), Vec::new());
    let (mut pending_fn, mut local_pipe, mut all_guarded) = (false, false, true);
    for (i, seg) in segs.iter().enumerate() {
        outer.extend(std::iter::repeat_n(opts, all[i].lead));
        let (and, or) = i
            .checked_sub(1)
            .map_or((false, false), |p| (segs[p].and, segs[p].or));
        if !and {
            chain = ShellOpts::default();
        }
        let skip = enter_braces(&seg.raw, &mut braces, &mut pending_fn, opts);
        let words = command_words(&seg.words[skip..]);
        let in_pipeline = seg.piped || i.checked_sub(1).is_some_and(|p| segs[p].piped);
        if !(in_pipeline || seg.background) {
            apply_options(&mut opts, &mut chain, option_changes(&words), and, or);
        }
        let effective = ShellOpts {
            pipefail: opts.pipefail || chain.pipefail,
            errexit: opts.errexit || chain.errexit,
        };
        let (into_tail, into_filter) = piped_into(&segs, i);
        let filter = into_tail || into_filter;
        let inner = classify_runner(&words, seg, filter, remaining);
        check.runner |= inner.runner;
        check.piped |= inner.piped || (inner.runner && into_tail);
        check.filtered |= inner.filtered || (inner.runner && into_filter);
        check.remote |= inner.remote;
        let nested = inner.piped || inner.filtered;
        if !inner.remote && (nested || (inner.runner && filter)) {
            local_pipe = true;
            // Both shells must pass the failure on. An unpiped invocation already
            // exposes the child's exit status to its caller.
            let status = !seg.piped || effective.pipefail;
            let end = (i..segs.len()).find(|&k| !segs[k].piped);
            all_guarded &= (!nested || inner.guarded)
                && ((status
                    && end
                        .is_some_and(|e| pipefail_guards(&segs, &depth, &outer, effective, i, e)))
                    || status_read_after(&segs, &depth, i, status));
        }
        exit_braces(&seg.raw, &mut braces, &mut opts, &mut chain);
        opts = after_scopes(&mut outer, opts, &all[i].events);
    }
    // An unknown remote status cannot hide an unguarded local pipeline. If all
    // local pipelines are guarded, the remote status is still unknown.
    check.remote &= all_guarded;
    check.guarded = local_pipe && all_guarded && !check.remote;
    check
}

/// The shell options after a segment's subshells open and close: each one opened
/// saves the setting in `outer`, and each one closed restores it.
fn after_scopes(outer: &mut Vec<ShellOpts>, mut opts: ShellOpts, events: &[bool]) -> ShellOpts {
    for &open in events {
        if open {
            outer.push(opts);
        } else if let Some(was) = outer.pop() {
            opts = was;
        }
    }
    opts
}

/// Whether segment `i` pipes into `tail` or `head`, and whether into another filter.
fn piped_into(segs: &[Segment], i: usize) -> (bool, bool) {
    let next = segs.get(i + 1).filter(|_| segs[i].piped).and_then(|next| {
        let words = command_words(&next.words);
        // `tail)` ends a subshell, as in `(set -o pipefail; cargo test | tail)`.
        words.first().map(|w| program(w.trim_end_matches(')')))
    });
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
    RUNNER.is_match(&command_line(runner_words(words)))
}

/// Strip wrappers once before matching the runner or looking for a shell script.
fn runner_words<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    let mut j = 0;
    while j < words.len() {
        let w = words[j];
        let p = program(w.trim_start_matches('('));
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
            break;
        }
    }
    &words[j..]
}

/// A number with an optional `s`, `m`, `h` or `d` suffix, such as `600` or `10m`.
fn is_duration(w: &str) -> bool {
    let digits = w.trim_end_matches(['s', 'm', 'h', 'd']);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Words joined by spaces, with the first as a bare program name.
fn command_line(words: &[&str]) -> String {
    let mut line = words
        .first()
        .map(|w| program(w.trim_start_matches('(')))
        .unwrap_or_default();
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

/// Whether `cmd` is one simple command running a search or comparison in `SEARCHES`,
/// whose exit 1 reports a fact, not a failure.
#[must_use]
pub fn reports_a_fact(cmd: &str) -> bool {
    let segs = split(cmd);
    let [seg] = segs.as_slice() else {
        return false;
    };
    command_words(&seg.words)
        .first()
        .is_some_and(|w| SEARCHES.contains(&program(w).as_str()))
}

/// Whether the simple command `from_end` places from the end of `cmd` (1 for the last)
/// is one whose failure is expected or reports a fact, such as a search,
/// deleting a Git branch or removing a Docker container.
#[must_use]
pub fn failure_expected(cmd: &str, from_end: usize) -> bool {
    let segs = split(cmd);
    let Some(seg) = segs.len().checked_sub(from_end).and_then(|i| segs.get(i)) else {
        return false;
    };
    expected(seg)
}

fn expected(seg: &Segment) -> bool {
    let words = command_words(&seg.words);
    match words.first().map(|w| program(w)).as_deref() {
        Some("git") => words[1..]
            .strip_prefix(&["branch"])
            .is_some_and(deletes_branch),
        Some("docker") => words
            .get(1)
            .is_some_and(|w| matches!(*w, "rm" | "rmi" | "stop" | "kill")),
        Some(p) => EXPECTED_FAILURES.contains(&p),
        None => false,
    }
}

fn deletes_branch(args: &[&str]) -> bool {
    let mut delete = false;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--" => return delete && args.next().is_some_and(|name| !name.is_empty()),
            "--delete" => delete = true,
            "--quiet" | "--force" | "--remotes" | "--verbose" => {}
            a if a.starts_with('-') && a[1..].chars().all(|c| "dDqfrv".contains(c)) => {
                delete |= a.contains(['d', 'D']);
            }
            name => return delete && !name.starts_with('-') && !name.is_empty(),
        }
    }
    false
}

/// A command with each `sleep` and `timeout` duration written as `N`, so the checks of a
/// polling loop whose waits grow compare equal.
#[must_use]
pub fn without_waits(cmd: &str) -> std::borrow::Cow<'_, str> {
    WAIT.replace_all(cmd, "${1}${2} N")
}
