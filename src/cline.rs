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

const OUTPUT_LIMIT: &str = "output limit exceeded";

struct BoundedOut<'a> {
    buf: &'a mut String,
    max_bytes: usize,
}

impl std::fmt::Write for BoundedOut<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        push_capped(self.buf, s, self.max_bytes).map_err(|_| std::fmt::Error)
    }
}

fn push_capped(buf: &mut String, s: &str, max_bytes: usize) -> Result<(), &'static str> {
    if s.len() > max_bytes.saturating_sub(buf.len()) {
        return Err(OUTPUT_LIMIT);
    }
    buf.push_str(s);
    Ok(())
}

fn min_json_bytes(root: &Value) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        match v {
            Value::Null | Value::Bool(_) | Value::Number(_) => total = total.saturating_add(1),
            Value::String(s) => total = total.saturating_add(s.len().saturating_add(2)),
            Value::Array(arr) => {
                total = total.saturating_add(2);
                stack.extend(arr.iter());
            }
            Value::Object(map) => {
                total = total.saturating_add(2);
                for (k, val) in map {
                    total = total.saturating_add(k.len().saturating_add(4));
                    stack.push(val);
                }
            }
        }
    }
    total
}

fn copy_obj_excluding(
    obj: &Map<String, Value>,
    skip: &[&str],
    budget: &mut usize,
) -> Result<Map<String, Value>, &'static str> {
    let mut map = Map::new();
    for (k, v) in obj {
        if skip.contains(&k.as_str()) {
            continue;
        }
        let cost = k.len().saturating_add(4).saturating_add(min_json_bytes(v));
        *budget = budget.checked_sub(cost).ok_or(OUTPUT_LIMIT)?;
        map.insert(k.clone(), v.clone());
    }
    Ok(map)
}

fn bounded_clone(v: &Value, max_bytes: usize) -> Result<Value, &'static str> {
    if min_json_bytes(v) > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    Ok(v.clone())
}

fn rewrite_message(
    msg: &Value,
    idx: usize,
    last_ts: &mut Option<String>,
    out: &mut String,
    max_out_bytes: usize,
) -> Result<(), &'static str> {
    let Some(obj) = msg.as_object() else {
        return push_capped(out, "bad\n", max_out_bytes);
    };
    if is_display_only(obj) {
        return Ok(());
    }
    if let Some(ts) = obj.get("ts").and_then(parse_ts_value) {
        *last_ts = Some(ts);
    }
    let ts = last_ts.as_deref();
    match obj.get("role").and_then(Value::as_str) {
        Some("assistant") => push_assistant(obj, idx, ts, out, max_out_bytes),
        Some("user") => push_user(obj, ts, out, max_out_bytes),
        Some(_) => push_ts_marker(ts, out, max_out_bytes),
        None => push_capped(out, "bad\n", max_out_bytes),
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

fn push_ts_marker(
    ts: Option<&str>,
    out: &mut String,
    max_out_bytes: usize,
) -> Result<(), &'static str> {
    if let Some(t) = ts {
        let mut w = BoundedOut {
            buf: out,
            max_bytes: max_out_bytes,
        };
        writeln!(w, "{}", json!({"type": "cline", "timestamp": t})).map_err(|_| OUTPUT_LIMIT)?;
    }
    Ok(())
}

fn push_assistant(
    obj: &Map<String, Value>,
    idx: usize,
    ts: Option<&str>,
    out: &mut String,
    max_out_bytes: usize,
) -> Result<(), &'static str> {
    let tools = match obj.get("content") {
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(items)) => collect_tool_uses(items, out, max_out_bytes)?,
        _ => return push_capped(out, "bad\n", max_out_bytes),
    };
    let model = extract_model(obj).unwrap_or("");
    let usage = extract_usage(obj).unwrap_or_else(|| json!({}));
    let ts_part = ts
        .map(|t| format!(",\"timestamp\":{}", Value::from(t)))
        .unwrap_or_default();
    let mut w = BoundedOut {
        buf: out,
        max_bytes: max_out_bytes,
    };
    writeln!(
        w,
        "{{\"type\":\"assistant\",\"uuid\":\"cline_u_{idx}\",\"message\":{{\"model\":{},\"role\":\"assistant\",\"content\":{},\"usage\":{usage}}}{ts_part}}}",
        Value::from(model),
        Value::Array(tools),
    )
    .map_err(|_| OUTPUT_LIMIT)
}

fn collect_tool_uses(
    items: &[Value],
    out: &mut String,
    max_out_bytes: usize,
) -> Result<Vec<Value>, &'static str> {
    let mut tools = Vec::new();
    let mut budget = max_out_bytes.saturating_sub(out.len());
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let Some(id) = non_empty_str(item.get("id")) else {
            push_capped(out, "bad\n", max_out_bytes)?;
            budget = budget.saturating_sub(4);
            continue;
        };
        let Some(raw_name) = non_empty_str(item.get("name")) else {
            push_capped(out, "bad\n", max_out_bytes)?;
            budget = budget.saturating_sub(4);
            continue;
        };
        let (name, input) = normalise_tool(raw_name, item.get("input"), budget)?;
        let entry = json!({"type": "tool_use", "id": id, "name": name, "input": input});
        budget = budget
            .checked_sub(min_json_bytes(&entry))
            .ok_or(OUTPUT_LIMIT)?;
        tools.push(entry);
    }
    Ok(tools)
}

fn push_user(
    obj: &Map<String, Value>,
    ts: Option<&str>,
    out: &mut String,
    max_out_bytes: usize,
) -> Result<(), &'static str> {
    let results = match obj.get("content") {
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(items)) => collect_tool_results(items, out, max_out_bytes)?,
        _ => return push_capped(out, "bad\n", max_out_bytes),
    };
    if results.is_empty() {
        return push_ts_marker(ts, out, max_out_bytes);
    }
    let mut rec = json!({"type": "user", "message": {"role": "user", "content": results}});
    if let Some(t) = ts {
        rec["timestamp"] = Value::String(t.to_owned());
    }
    let mut w = BoundedOut {
        buf: out,
        max_bytes: max_out_bytes,
    };
    writeln!(w, "{rec}").map_err(|_| OUTPUT_LIMIT)
}

fn collect_tool_results(
    items: &[Value],
    out: &mut String,
    max_out_bytes: usize,
) -> Result<Vec<Value>, &'static str> {
    let mut results = Vec::new();
    let mut budget = max_out_bytes.saturating_sub(out.len());
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let Some(id) = non_empty_str(item.get("tool_use_id")) else {
            push_capped(out, "bad\n", max_out_bytes)?;
            budget = budget.saturating_sub(4);
            continue;
        };
        let content = match item.get("content") {
            Some(v) => bounded_clone(v, budget)?,
            None => Value::String(String::new()),
        };
        let is_error = item
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let entry = json!({
            "type": "tool_result",
            "tool_use_id": id,
            "content": content,
            "is_error": is_error,
        });
        budget = budget
            .checked_sub(min_json_bytes(&entry))
            .ok_or(OUTPUT_LIMIT)?;
        results.push(entry);
    }
    Ok(results)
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

fn normalise_tool<'a>(
    name: &'a str,
    input: Option<&Value>,
    max_bytes: usize,
) -> Result<(&'a str, Value), &'static str> {
    match name {
        "execute_command" | "run_commands" => Ok(("Bash", with_command(input, max_bytes)?)),
        "read_file" | "read_files" => Ok(("Read", with_file_path(input, true, max_bytes)?)),
        "write_to_file" => Ok(("Write", with_file_path(input, false, max_bytes)?)),
        "replace_in_file" | "apply_patch" => Ok(("Edit", with_file_path(input, false, max_bytes)?)),
        "editor" => {
            let mapped = if input
                .and_then(|v| v.get("old_text"))
                .is_none_or(Value::is_null)
            {
                "Write"
            } else {
                "Edit"
            };
            Ok((mapped, with_file_path(input, false, max_bytes)?))
        }
        _ => match input {
            Some(v) => Ok((name, bounded_clone(v, max_bytes)?)),
            None => Ok((name, json!({}))),
        },
    }
}

fn with_command(input: Option<&Value>, max_bytes: usize) -> Result<Value, &'static str> {
    let cmd = extract_command(input, max_bytes)?;
    let mut budget = max_bytes.saturating_sub(cmd.len().saturating_add(13));
    let mut map = match input.and_then(Value::as_object) {
        Some(obj) => copy_obj_excluding(obj, &["commands", "cmd", "command"], &mut budget)?,
        None => Map::new(),
    };
    map.insert("command".to_owned(), Value::String(cmd));
    Ok(Value::Object(map))
}

fn extract_command(input: Option<&Value>, max_bytes: usize) -> Result<String, &'static str> {
    let mut out = String::new();
    match input {
        Some(Value::String(s)) => push_capped(&mut out, s, max_bytes)?,
        Some(Value::Object(obj)) => {
            if let Some(cmds) = obj.get("commands").and_then(Value::as_array) {
                let mut wrote_any = false;
                for item in cmds {
                    wrote_any |= format_command_item(item, &mut out, max_bytes, wrote_any)?;
                }
            } else if let Some(s) =
                non_empty_str(obj.get("command")).or_else(|| non_empty_str(obj.get("cmd")))
            {
                push_capped(&mut out, s, max_bytes)?;
            }
        }
        _ => {}
    }
    Ok(out)
}

fn format_command_item(
    item: &Value,
    out: &mut String,
    max_bytes: usize,
    leading_nl: bool,
) -> Result<bool, &'static str> {
    match item {
        Value::String(s) if !s.is_empty() => {
            if leading_nl {
                push_capped(out, "\n", max_bytes)?;
            }
            push_capped(out, s, max_bytes)?;
            Ok(true)
        }
        Value::Object(obj) => {
            let Some(cmd) = obj.get("command").and_then(Value::as_str) else {
                return Ok(false);
            };
            let args = obj
                .get("args")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty());
            if args.is_none() && cmd.is_empty() {
                return Ok(false);
            }
            if leading_nl {
                push_capped(out, "\n", max_bytes)?;
            }
            let Some(args) = args else {
                push_capped(out, cmd, max_bytes)?;
                return Ok(true);
            };
            shell_quote_into(cmd, out, max_bytes)?;
            for arg in args.iter().filter_map(Value::as_str) {
                push_capped(out, " ", max_bytes)?;
                shell_quote_into(arg, out, max_bytes)?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn shell_quote_into(s: &str, out: &mut String, max_bytes: usize) -> Result<(), &'static str> {
    if !s.is_empty()
        && !s.chars().any(|c| {
            c.is_whitespace() || matches!(c, '\'' | '"' | '|' | ';' | '&' | '<' | '>' | '#' | '@')
        })
    {
        return push_capped(out, s, max_bytes);
    }
    push_capped(out, "'", max_bytes)?;
    for (i, part) in s.split('\'').enumerate() {
        if i > 0 {
            push_capped(out, "'\"'\"'", max_bytes)?;
        }
        push_capped(out, part, max_bytes)?;
    }
    push_capped(out, "'", max_bytes)
}

fn with_file_path(
    input: Option<&Value>,
    check_paths: bool,
    max_bytes: usize,
) -> Result<Value, &'static str> {
    let mut budget = max_bytes;
    let mut map = match input.and_then(Value::as_object) {
        Some(obj) => copy_obj_excluding(obj, &[], &mut budget)?,
        None => Map::new(),
    };
    if !map.contains_key("file_path") {
        let found = map
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| check_paths.then(|| first_paths_entry(&map)).flatten())
            .map(str::to_owned);
        if let Some(p) = found {
            if p.len().saturating_add(14) > budget {
                return Err(OUTPUT_LIMIT);
            }
            map.insert("file_path".to_owned(), Value::String(p));
        }
    }
    Ok(Value::Object(map))
}

fn first_paths_entry(map: &Map<String, Value>) -> Option<&str> {
    let first = map.get("paths").and_then(Value::as_array)?.first()?;
    first
        .as_str()
        .or_else(|| first.get("path").and_then(Value::as_str))
}

#[cfg(test)]
mod tests;
