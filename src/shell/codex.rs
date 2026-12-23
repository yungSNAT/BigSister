//! Codex `exec` cells: the commands, reads and edits their JavaScript runs.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::is_literal_path;

// shortcut: Codex cells are read with regexes, not a JavaScript parser. A `cmd:` key
// whose value is one string literal counts as a command (`whole_literal`); a `cmd`
// built from variables or other values is missed, and calls inside strings and
// comments count. Strings must count: Codex passes code that runs to REPL tools as a
// string. Patch bodies are skipped (`PATCH_BODY`).
static CMD_LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)\bcmd["']?\s*:\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`(?:[^`\\]|\\.)*`)"#)
        .expect("valid regex")
});
static READ_CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)\breadFile(?:Sync)?\(\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`(?:[^`\\]|\\.)*`)"#,
    )
    .expect("valid regex")
});
/// The text an `apply_patch` call writes, from the string literal that opens it. A
/// `readFile(` line it adds is not a read.
static PATCH_BODY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)(["'`])\*\*\* Begin Patch.*?\*\*\* End Patch"#).expect("valid regex")
});

/// One step of a Codex tool call, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Command(String),
    Edit,
}

const EDIT_CALLS: [&str; 5] = [
    "apply_patch(",
    "writeFile(",
    "writeFileSync(",
    "appendFile(",
    "appendFileSync(",
];

/// `input` with each patch body after its opening quote blanked to spaces of the
/// same length, so offsets still give source order. A quote after `//` on its line
/// is in a comment and opens no body.
///
/// shortcut: a `//` straight after `:` is taken for a URL, and `/* */` comments are
/// not recognised; a JavaScript lexer would settle both.
fn without_patch_bodies(input: &str) -> Cow<'_, str> {
    PATCH_BODY.replace_all(input, |c: &regex::Captures<'_>| {
        let whole = c.get(0).expect("the whole match");
        let line_start = input[..whole.start()].rfind('\n').map_or(0, |i| i + 1);
        let line = &input[line_start..whole.start()];
        if line
            .match_indices("//")
            .any(|(i, _)| !line[..i].ends_with(':'))
        {
            whole.as_str().to_owned()
        } else {
            format!("{}{}", &c[1], " ".repeat(whole.len() - c[1].len()))
        }
    })
}

/// The shell commands (each `cmd` string literal, unescaped) and file edits of a
/// Codex `exec` cell, in source order.
#[must_use]
pub fn codex_steps(input: &str) -> Vec<Step> {
    let input = without_patch_bodies(input);
    let input = input.as_ref();
    let mut steps: Vec<_> = js_call_literals(input, &CMD_LITERAL)
        .map(|(pos, cmd)| (pos, Step::Command(cmd)))
        .collect();
    for call in EDIT_CALLS {
        steps.extend(input.match_indices(call).map(|(i, _)| (i, Step::Edit)));
    }
    steps.sort_by_key(|(i, _)| *i);
    steps.into_iter().map(|(_, s)| s).collect()
}

fn js_call_literals<'a>(
    input: &'a str,
    re: &'a Regex,
) -> impl Iterator<Item = (usize, String)> + 'a {
    re.captures_iter(input)
        .filter_map(|c| c.get(1))
        .filter(|m| whole_literal(input, m))
        .map(|m| (m.start(), js_unescape(m.as_str())))
}

fn read_paths(input: &str) -> impl Iterator<Item = (usize, String)> {
    js_call_literals(input, &READ_CALL).filter(|(_, p)| is_literal_path(p))
}

/// Paths a Codex `exec` cell reads with `readFile` or `readFileSync`.
#[must_use]
pub fn codex_read_calls(input: &str) -> Vec<String> {
    read_paths(&without_patch_bodies(input))
        .map(|(_, p)| p)
        .collect()
}

pub(crate) enum FileAccess {
    Command(String),
    Read(String),
    Write(String),
}

/// Merge shell commands and direct reads with the edits found in executable JS.
/// Masking patch bodies preserves byte offsets, including after non-ASCII text.
pub(crate) fn file_accesses(
    input: &str,
    writes: Vec<(usize, String)>,
) -> impl Iterator<Item = FileAccess> {
    let input = without_patch_bodies(input);
    let mut actions: Vec<_> = writes
        .into_iter()
        .map(|(at, path)| (at, FileAccess::Write(path)))
        .collect();
    actions.extend(
        js_call_literals(&input, &CMD_LITERAL).map(|(at, cmd)| (at, FileAccess::Command(cmd))),
    );
    actions.extend(read_paths(&input).map(|(at, path)| (at, FileAccess::Read(path))));
    actions.sort_unstable_by_key(|(at, _)| *at);
    actions.into_iter().map(|(_, action)| action)
}

/// Returns the index straight after the closing quote of a JS string literal starting at
/// `start`, or `None` when the literal runs to the end of `bytes` without closing.
fn scan_js_string(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Scans template-literal text from `start` (after `` ` `` or a closing `}` of `${...}`),
/// stopping after an unescaped `${` (pushing brace depth `0`), after the closing `` ` ``,
/// or at end of input.
fn advance_template(bytes: &[u8], mut i: usize, template_braces: &mut Vec<usize>) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'`' {
            return i + 1;
        }
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            template_braces.push(0);
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

/// If a call's first argument is a JS string literal,
/// returns `(next_cursor, Some(unescaped))` when the literal is a whole value, or
/// `(next_cursor, None)` when it is composite or unterminated (returning `None` for
/// interpolated template literals so the outer scanner still visits `${...}`).
fn call_first_string_arg(input: &str, args: &str) -> Option<(usize, Option<String>)> {
    let bytes = input.as_bytes();
    let k = input.len() - js_rest(args).len();
    if !matches!(bytes.get(k), Some(b'"' | b'\'' | b'`')) {
        return None;
    }
    let end = scan_js_string(bytes, k);
    if bytes[k] == b'`' && substitutes(&input[k..end.unwrap_or(bytes.len())]) {
        return None;
    }
    let Some(end) = end else {
        return Some((bytes.len(), None));
    };
    let val = is_whole_lit(input, k, end).then(|| js_unescape(&input[k..end]));
    Some((end, val))
}

#[derive(Default)]
pub(crate) struct CellEdits {
    pub patches: Vec<(usize, String)>,
    pub writes: Vec<(usize, String)>,
    pub uncertain: bool,
}

/// Skip trivia between a direct tool name, its selector and the call.
fn js_rest(mut text: &str) -> &str {
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if let Some(comment) = text.strip_prefix("/*") {
            text = comment.split_once("*/").map_or("", |(_, tail)| tail);
        } else if let Some(comment) = text.strip_prefix("//") {
            text = comment
                .split_once(['\r', '\n', '\u{2028}', '\u{2029}'])
                .map_or("", |(_, tail)| tail);
        } else {
            return text;
        }
    }
}

// Consume the whole name so a prefix, including a Unicode combining mark,
// cannot expose a false tool call. JavaScript also permits $ and both joiners.
static JS_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[$\p{ID_Continue}\u{200C}\u{200D}]+").expect("valid regex"));

fn tool_use(rest: &str) -> Option<&str> {
    let optional = rest.strip_prefix("?.");
    let rest = js_rest(optional.unwrap_or(rest));
    // A computed selector can also hand the tool off for a later call.
    if rest.starts_with('[') {
        return Some("");
    }
    let key = if optional.is_some() {
        rest
    } else {
        js_rest(rest.strip_prefix('.')?)
    };
    let (name, tail) = key.split_at(JS_NAME.find(key)?.end());
    // A direct reference to a known writer can escape to another cell or
    // be invoked via an alias. Only direct calls have inspectable arguments.
    if call_args(tail).is_some() {
        Some(name)
    } else {
        (name == "exec_command" || is_writer(name)).then_some("")
    }
}

fn call_args(rest: &str) -> Option<&str> {
    let rest = js_rest(rest);
    js_rest(rest.strip_prefix("?.").unwrap_or(rest)).strip_prefix('(')
}

fn option_key(field: &str) -> Option<(&str, &str)> {
    let (key, rest) = if field.starts_with(['"', '\'']) {
        let end = scan_js_string(field.as_bytes(), 0)?;
        let key = &field[1..end - 1];
        // Decoding an escaped key could turn it into another cmd.
        if key.contains('\\') {
            return None;
        }
        (key, &field[end..])
    } else {
        field.split_at(JS_NAME.find(field)?.end())
    };
    // CMD_LITERAL only recognises whitespace between cmd and its colon.
    let tail = if key == "cmd" {
        rest.trim_start()
    } else {
        js_rest(rest)
    };
    Some((key, tail))
}

/// Skip a flat value or a shorthand property. CMD_LITERAL only recognises
/// whitespace before a command string, so a comment there makes it opaque.
fn after_option(rest: &str, cmd: bool) -> Option<&str> {
    let Some(value) = rest.strip_prefix(':') else {
        return (!cmd).then_some(rest);
    };
    if cmd {
        let value = value.trim_start();
        if !value.starts_with(['"', '\'', '`']) {
            return None;
        }
        let end = scan_js_string(value.as_bytes(), 0)?;
        return is_whole_lit(value, 0, end).then(|| js_rest(&value[end..]));
    }
    let mut tail = js_rest(value);
    if tail.starts_with([',', '}']) {
        return None;
    }
    // Skip quoted operands, grouped expressions and comments. A comma only
    // separates options outside parentheses and brackets. Objects stay opaque.
    let mut depth = 0_usize;
    loop {
        let at = tail.find([',', '}', '/', '{', '[', ']', '(', ')', '"', '\'', '`'])?;
        let rest = &tail[at..];
        tail = match rest.as_bytes()[0] {
            b',' | b'}' if depth == 0 => return Some(rest),
            b'(' | b'[' => {
                depth += 1;
                &rest[1..]
            }
            b')' | b']' => {
                depth = depth.checked_sub(1)?;
                &rest[1..]
            }
            b'"' | b'\'' | b'`' => &rest[scan_js_string(rest.as_bytes(), 0)?..],
            b'/' if matches!(rest.as_bytes().get(1), Some(b'/' | b'*')) => js_rest(rest),
            b'/' | b',' => &rest[1..],
            _ => return None,
        };
        debug_assert!(
            tail.len() < rest.len(),
            "a scalar token must advance the scanner"
        );
    }
}

/// Accept a single literal cmd in a flat options object. A spread, computed
/// key or compound expression could replace it with another command.
fn literal_command(args: &str) -> bool {
    let Some(mut fields) = js_rest(args).strip_prefix('{') else {
        return false;
    };
    let mut found = false;
    while !js_rest(fields).starts_with('}') {
        let Some((key, rest)) = option_key(js_rest(fields)) else {
            return false;
        };
        let cmd = key == "cmd";
        if cmd && found {
            return false;
        }
        let Some(tail) = after_option(rest, cmd) else {
            return false;
        };
        found |= cmd;
        fields = tail;
        let Some(rest) = fields.strip_prefix(',') else {
            break;
        };
        fields = rest;
    }
    found
        && js_rest(fields)
            .strip_prefix('}')
            .is_some_and(|tail| js_rest(tail).starts_with([',', ')']))
}

fn is_writer(name: &str) -> bool {
    matches!(
        name,
        "apply_patch" | "writeFile" | "writeFileSync" | "appendFile" | "appendFileSync"
    )
}

fn scan_edit_ident(
    input: &str,
    start: usize,
    edits: &mut CellEdits,
    calls: &mut Vec<Option<usize>>,
    reads: &[&str],
) -> usize {
    let text = &input[start..];
    let Some(token) = JS_NAME.find(text) else {
        return start + text.chars().next().expect("inside the cell").len_utf8();
    };
    let name = token.as_str();
    let i = start + token.end();
    let rest = js_rest(&input[i..]);
    if name == "tools"
        && let Some(tool) = tool_use(rest)
        && tool != "exec_command"
        && !is_writer(tool)
    {
        edits.uncertain |= !reads.iter().any(|t| t.eq_ignore_ascii_case(tool));
    }
    let Some(args) = call_args(rest) else {
        return i;
    };
    if name == "exec_command" {
        edits.uncertain = edits.uncertain || !literal_command(args);
    } else if is_writer(name) {
        let Some((next, val)) = call_first_string_arg(input, args) else {
            edits.uncertain = true;
            return i;
        };
        let mut write = None;
        match val {
            Some(patch) if name == "apply_patch" => edits.patches.push((start, patch)),
            Some(path) if is_literal_path(&path) => {
                write = Some(edits.writes.len());
                edits.writes.push((start, path));
            }
            _ => edits.uncertain = true,
        }
        calls.push(write);
        return next;
    }
    i
}

/// A property called tools is not the execution namespace. After a spread
/// the next name still starts an expression.
fn after_dot(text: &str) -> &str {
    if let Some(spread) = text.strip_prefix("..") {
        return spread;
    }
    let member = js_rest(text);
    match JS_NAME.find(member) {
        Some(key) if key.as_str() == "tools" => &member[key.end()..],
        _ => member,
    }
}

/// Patch texts from `apply_patch(...)` and literal write and append targets in a
/// Codex `exec` cell, skipping JS comments and non-interpolated
/// string/template text whilst scanning executable `${...}` template expressions.
///
/// shortcut: JavaScript regex literals (such as `/}/` inside `${...}`) are not lexed,
/// matching the rest of this non-AST Codex cell scanner.
#[must_use]
pub fn codex_edit_targets(input: &str) -> (Vec<String>, Vec<String>) {
    let edits = codex_cell_edits(input, &[]);
    (
        edits.patches.into_iter().map(|(_, patch)| patch).collect(),
        edits.writes.into_iter().map(|(_, path)| path).collect(),
    )
}

pub(crate) fn codex_cell_edits(input: &str, reads: &[&str]) -> CellEdits {
    let bytes = input.as_bytes();
    let mut edits = CellEdits::default();
    let mut template_braces = Vec::new();
    // Each open `(`, with the write whose arguments it holds. Those run before the
    // write does, so it takes the position of its closing bracket.
    let mut calls: Vec<Option<usize>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b'(' => {
                calls.push(None);
                i += 1;
            }
            b')' => {
                if let Some(Some(write)) = calls.pop() {
                    edits.writes[write].0 = i;
                }
                i += 1;
            }
            b'.' => i = bytes.len() - after_dot(&input[i + 1..]).len(),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => {
                i = bytes.len() - js_rest(&input[i..]).len();
            }
            b'"' | b'\'' => i = scan_js_string(bytes, i).unwrap_or(bytes.len()),
            b'`' => i = advance_template(bytes, i + 1, &mut template_braces),
            b'{' => {
                if let Some(depth) = template_braces.last_mut() {
                    *depth += 1;
                }
                i += 1;
            }
            b'}' => match template_braces.last_mut() {
                Some(depth) if *depth > 0 => {
                    *depth -= 1;
                    i += 1;
                }
                Some(_) => {
                    template_braces.pop();
                    i = advance_template(bytes, i + 1, &mut template_braces);
                }
                None => i += 1,
            },
            // Check possible names and advance whole non-ASCII characters.
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' | 0x80.. => {
                i = scan_edit_ident(input, i, &mut edits, &mut calls, reads);
            }
            _ => i += 1,
        }
        debug_assert!(i > start, "each token must advance the scanner");
    }
    edits
}

/// Whether the string literal `lit` in `input` is a whole value rather than part of
/// one built from other values: no `${}` substitution in a template literal, and
/// nothing after it but a comma, a closing bracket, a semicolon, a comment or the end.
/// A literal joined to a value with `+` or a method would otherwise stand for every
/// command built from it.
fn whole_literal(input: &str, lit: &regex::Match<'_>) -> bool {
    is_whole_lit(input, lit.start(), lit.end())
}

fn is_whole_lit(input: &str, start: usize, end: usize) -> bool {
    let text = &input[start..end];
    let rest = input[end..].trim_start();
    !(text.starts_with('`') && substitutes(text))
        && (rest.is_empty()
            || rest.starts_with([',', ')', ']', '}', ';'])
            || rest.starts_with("//")
            || rest.starts_with("/*"))
}

/// Whether template literal text holds a `${` that is not escaped.
fn substitutes(template: &str) -> bool {
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '$' if chars.as_str().starts_with('{') => return true,
            _ => {}
        }
    }
    false
}

/// The value of a JavaScript string literal, quotes included in `lit`.
#[must_use]
pub fn js_unescape(lit: &str) -> String {
    let inner = lit.get(1..lit.len().saturating_sub(1)).unwrap_or_default();
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('x') => out.extend(hex_char(&mut it, 2)),
            Some('u') if it.peek() == Some(&'{') => {
                it.next();
                let hex: String = it.by_ref().take_while(|c| *c != '}').collect();
                out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
            }
            Some('u') => out.extend(hex_char(&mut it, 4)),
            Some('\n') => {}
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn hex_char(it: &mut impl Iterator<Item = char>, n: usize) -> Option<char> {
    let hex: String = it.take(n).collect();
    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
}
