//! Cline transcript parsing: rewrites SDK session files (`*.messages.json`) and legacy
//! task files (`api_conversation_history.json`) into the Claude Code JSONL shape the
//! detectors read.

use std::fmt::Write as _;
use std::io::{BufRead, Cursor, Read};

use jiff::Timestamp;
use serde_json::{Map, Value, json};

mod parse;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_JSON_NODES: usize = 512 * 1024;
const MAX_OUTPUT_BYTES: usize = MAX_BYTES;

/// Reads a Cline transcript file and returns a buffered reader over synthetic Claude-shaped
/// JSONL lines. Read failures propagate as errors; oversized or unparseable documents yield a
/// bad line so the scanner counts them under skipped lines without failing the run.
///
/// # Errors
/// Returns an error string when `reader` fails an underlying I/O read.
pub fn jsonl_reader(
    mut reader: Box<dyn BufRead>,
    mtime: Option<Timestamp>,
) -> Result<Box<dyn BufRead>, String> {
    let mut raw = Vec::new();
    (&mut *reader)
        .take((MAX_BYTES as u64) + 4)
        .read_to_end(&mut raw)
        .map_err(|e| crate::scan::read_error(&e))?;
    Ok(rewrite_bytes(&raw, mtime))
}

/// Rewrites an in-memory Cline transcript buffer into synthetic Claude-shaped JSONL lines.
pub(crate) fn memory_reader(raw: &[u8]) -> Box<dyn BufRead> {
    rewrite_bytes(raw, None)
}

fn rewrite_bytes(raw: &[u8], mtime: Option<Timestamp>) -> Box<dyn BufRead> {
    rewrite_bytes_with_limits(raw, mtime, MAX_BYTES, MAX_JSON_NODES, MAX_OUTPUT_BYTES)
}

fn rewrite_bytes_with_limits(
    raw: &[u8],
    mtime: Option<Timestamp>,
    max_bytes: usize,
    max_nodes: usize,
    max_out_bytes: usize,
) -> Box<dyn BufRead> {
    let slice = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
    if slice.len() > max_bytes {
        return bad_reader();
    }
    let text = String::from_utf8_lossy(slice);
    let Some(doc) = parse::parse_doc(&text, max_nodes, max_out_bytes) else {
        return bad_reader();
    };
    let inferred = doc
        .updated_at
        .map(|t| (t, "updated_at"))
        .or_else(|| mtime.map(|t| (t.to_string(), "mtime")));
    let mut header = header_line(
        doc.subagent,
        inferred.as_ref().map(|(t, s)| (t.as_str(), *s)),
    );
    header.push('\n');
    if header.len().saturating_add(doc.body.len()) > max_out_bytes {
        return bad_reader();
    }
    Box::new(Cursor::new(header.into_bytes()).chain(Cursor::new(doc.body.into_bytes())))
}

fn bad_reader() -> Box<dyn BufRead> {
    Box::new(Cursor::new(b"bad\n".to_vec()))
}

fn parse_ts_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => crate::time::parse_ts(s).map(|t| t.to_string()),
        Value::Number(n) => n
            .as_i64()
            .and_then(|ms| Timestamp::from_millisecond(ms).ok())
            .map(|t| t.to_string()),
        _ => None,
    }
}

fn rewrite_message(msg: &Value, idx: usize, last_ts: &mut Option<String>, out: &mut String) {
    let Some(obj) = msg.as_object() else {
        out.push_str("bad\n");
        return;
    };
    if is_display_only(obj) {
        return;
    }
    if let Some(ts) = obj.get("ts").and_then(parse_ts_value) {
        *last_ts = Some(ts);
    }
    let ts = last_ts.as_deref();
    match obj.get("role").and_then(Value::as_str) {
        Some("assistant") => push_assistant(obj, idx, ts, out),
        Some("user") => push_user(obj, ts, out),
        Some(_) => push_ts_marker(ts, out),
        None => out.push_str("bad\n"),
    }
}

fn header_line(subagent: bool, inferred_time: Option<(&str, &str)>) -> String {
    let mut map = Map::new();
    map.insert("type".to_owned(), json!("cline_session"));
    map.insert("subagent".to_owned(), json!(subagent));
    if let Some((t, source)) = inferred_time {
        map.insert("inferred_time".to_owned(), json!(t));
        map.insert("inferred_time_source".to_owned(), json!(source));
    }
    Value::Object(map).to_string()
}

fn is_display_only(obj: &Map<String, Value>) -> bool {
    obj.get("metadata")
        .and_then(|m| m.get("displayOnly"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn push_ts_marker(ts: Option<&str>, out: &mut String) {
    if let Some(t) = ts {
        let _ = writeln!(out, "{}", json!({"type": "cline", "timestamp": t}));
    }
}

fn push_assistant(obj: &Map<String, Value>, idx: usize, ts: Option<&str>, out: &mut String) {
    let tools = match obj.get("content") {
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(items)) => collect_tool_uses(items, out),
        _ => {
            out.push_str("bad\n");
            return;
        }
    };
    let model = extract_model(obj).unwrap_or("");
    let usage = extract_usage(obj).unwrap_or_else(|| json!({}));
    let ts_part = ts
        .map(|t| format!(",\"timestamp\":{}", Value::from(t)))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "{{\"type\":\"assistant\",\"uuid\":\"cline_u_{idx}\",\"message\":{{\"model\":{},\"role\":\"assistant\",\"content\":{},\"usage\":{usage}}}{ts_part}}}",
        Value::from(model),
        Value::Array(tools),
    );
}

fn collect_tool_uses(items: &[Value], out: &mut String) -> Vec<Value> {
    let mut tools = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let Some(id) = non_empty_str(item.get("id")) else {
            out.push_str("bad\n");
            continue;
        };
        let Some(raw_name) = non_empty_str(item.get("name")) else {
            out.push_str("bad\n");
            continue;
        };
        let (name, input) = normalise_tool(raw_name, item.get("input"));
        tools.push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
    }
    tools
}

fn push_user(obj: &Map<String, Value>, ts: Option<&str>, out: &mut String) {
    let results = match obj.get("content") {
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(items)) => collect_tool_results(items, out),
        _ => {
            out.push_str("bad\n");
            return;
        }
    };
    if results.is_empty() {
        push_ts_marker(ts, out);
        return;
    }
    let mut rec = json!({"type": "user", "message": {"role": "user", "content": results}});
    if let Some(t) = ts {
        rec["timestamp"] = Value::String(t.to_owned());
    }
    let _ = writeln!(out, "{rec}");
}

fn collect_tool_results(items: &[Value], out: &mut String) -> Vec<Value> {
    let mut results = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let Some(id) = non_empty_str(item.get("tool_use_id")) else {
            out.push_str("bad\n");
            continue;
        };
        let content = item
            .get("content")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        let is_error = item
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        results.push(json!({
            "type": "tool_result",
            "tool_use_id": id,
            "content": content,
            "is_error": is_error,
        }));
    }
    results
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn extract_model(obj: &Map<String, Value>) -> Option<&str> {
    let info = obj.get("modelInfo")?.as_object()?;
    non_empty_str(info.get("id")).or_else(|| non_empty_str(info.get("modelId")))
}

fn extract_usage(obj: &Map<String, Value>) -> Option<Value> {
    let metrics = obj.get("metrics")?.as_object()?;
    if let Some(tokens) = metrics.get("tokens").and_then(Value::as_object) {
        let prompt = tokens.get("prompt").and_then(Value::as_u64)?;
        let output = tokens.get("completion").and_then(Value::as_u64)?;
        let cached = tokens.get("cached").and_then(Value::as_u64).unwrap_or(0);
        let input = prompt.checked_sub(cached)?;
        return Some(json!({
            "input_tokens": input,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": cached,
            "output_tokens": output,
        }));
    }
    let input = metrics.get("inputTokens").and_then(Value::as_u64)?;
    let output = metrics.get("outputTokens").and_then(Value::as_u64)?;
    let read = metrics
        .get("cacheReadTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let write = metrics
        .get("cacheWriteTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(json!({
        "input_tokens": input,
        "cache_creation_input_tokens": write,
        "cache_read_input_tokens": read,
        "output_tokens": output,
    }))
}

fn normalise_tool<'a>(name: &'a str, input: Option<&Value>) -> (&'a str, Value) {
    match name {
        "execute_command" | "run_commands" => ("Bash", with_command(input)),
        "read_file" | "read_files" => ("Read", with_file_path(input, true)),
        "write_to_file" => ("Write", with_file_path(input, false)),
        "replace_in_file" | "apply_patch" => ("Edit", with_file_path(input, false)),
        "editor" => {
            let mapped = if input
                .and_then(|v| v.get("old_text"))
                .is_none_or(Value::is_null)
            {
                "Write"
            } else {
                "Edit"
            };
            (mapped, with_file_path(input, false))
        }
        _ => (name, input.cloned().unwrap_or_else(|| json!({}))),
    }
}

fn with_command(input: Option<&Value>) -> Value {
    let mut map = input
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    map.insert("command".to_owned(), Value::String(extract_command(input)));
    Value::Object(map)
}

fn extract_command(input: Option<&Value>) -> String {
    match input {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(obj)) => {
            if let Some(cmds) = obj.get("commands").and_then(Value::as_array) {
                return cmds
                    .iter()
                    .filter_map(format_command_item)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            non_empty_str(obj.get("command"))
                .or_else(|| non_empty_str(obj.get("cmd")))
                .unwrap_or_default()
                .to_owned()
        }
        _ => String::new(),
    }
}

fn format_command_item(item: &Value) -> Option<String> {
    match item {
        Value::String(s) => Some(s.clone()),
        Value::Object(obj) => {
            let cmd = obj.get("command").and_then(Value::as_str)?;
            let args = obj.get("args").and_then(Value::as_array);
            let Some(args) = args.filter(|a| !a.is_empty()) else {
                return Some(cmd.to_owned());
            };
            let mut parts = vec![shell_quote(cmd)];
            parts.extend(args.iter().filter_map(Value::as_str).map(shell_quote));
            Some(parts.join(" "))
        }
        _ => None,
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && !s.chars().any(|c| {
            c.is_whitespace() || matches!(c, '\'' | '"' | '|' | ';' | '&' | '<' | '>' | '#' | '@')
        })
    {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for (i, part) in s.split('\'').enumerate() {
        if i > 0 {
            out.push_str("'\"'\"'");
        }
        out.push_str(part);
    }
    out.push('\'');
    out
}

fn with_file_path(input: Option<&Value>, check_paths: bool) -> Value {
    let mut map = input
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !map.contains_key("file_path") {
        let found = map
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| check_paths.then(|| first_paths_entry(&map)).flatten())
            .map(str::to_owned);
        if let Some(p) = found {
            map.insert("file_path".to_owned(), Value::String(p));
        }
    }
    Value::Object(map)
}

fn first_paths_entry(map: &Map<String, Value>) -> Option<&str> {
    let first = map.get("paths").and_then(Value::as_array)?.first()?;
    first
        .as_str()
        .or_else(|| first.get("path").and_then(Value::as_str))
}

#[cfg(test)]
mod tests;
