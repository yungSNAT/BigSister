//! Cline transcript parsing: rewrites SDK session files (`*.messages.json`) and legacy
//! task files (`api_conversation_history.json`) into the Claude Code JSONL shape the
//! detectors read.

use std::io::{BufRead, Cursor, Read};
use std::path::Path;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Reads a Cline transcript file and returns a buffered reader over synthetic Claude-shaped
/// JSONL lines. Read failures propagate as errors; oversized or unparseable documents yield a
/// bad line so the scanner counts them under skipped lines without failing the run.
///
/// # Errors
/// Returns an error string when `reader` fails an underlying I/O read.
pub fn jsonl_reader(
    mut reader: Box<dyn BufRead>,
    path: Option<&Path>,
) -> Result<Box<dyn BufRead>, String> {
    let mut raw = Vec::new();
    (&mut *reader)
        .take((MAX_BYTES as u64) + 4)
        .read_to_end(&mut raw)
        .map_err(|e| crate::scan::read_error(&e))?;
    Ok(rewrite_bytes(&raw, path))
}

/// Rewrites an in-memory Cline transcript buffer into synthetic Claude-shaped JSONL lines.
pub(crate) fn memory_reader(raw: &[u8]) -> Box<dyn BufRead> {
    rewrite_bytes(raw, None)
}

fn rewrite_bytes(raw: &[u8], path: Option<&Path>) -> Box<dyn BufRead> {
    let slice = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
    if slice.len() > MAX_BYTES {
        return bad_reader();
    }
    let text = String::from_utf8_lossy(slice);
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return bad_reader();
    };
    let lines = rewrite(&doc, path.and_then(mtime_ts));
    let mut joined = lines.join("\n");
    joined.push('\n');
    Box::new(Cursor::new(joined.into_bytes()))
}

fn bad_reader() -> Box<dyn BufRead> {
    Box::new(Cursor::new(b"bad\n".to_vec()))
}

fn mtime_ts(path: &Path) -> Option<String> {
    let mtime = std::fs::metadata(path).ok()?.modified().ok()?;
    Timestamp::try_from(mtime).ok().map(|t| t.to_string())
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

fn rewrite(doc: &Value, fallback_mtime: Option<String>) -> Vec<String> {
    match doc {
        Value::Array(msgs) => rewrite_messages(msgs, false, fallback_mtime),
        Value::Object(obj) => {
            let Some(msgs) = obj.get("messages").and_then(Value::as_array) else {
                return vec!["bad".to_owned()];
            };
            let subagent = matches!(
                obj.get("agent").and_then(Value::as_str),
                Some("subagent" | "teammate")
            );
            let updated = obj
                .get("updated_at")
                .and_then(parse_ts_value)
                .or(fallback_mtime);
            rewrite_messages(msgs, subagent, updated)
        }
        _ => vec!["bad".to_owned()],
    }
}

fn rewrite_messages(msgs: &[Value], subagent: bool, fallback_ts: Option<String>) -> Vec<String> {
    let first_ts = msgs
        .iter()
        .filter_map(Value::as_object)
        .filter(|o| !is_display_only(o))
        .find_map(|o| o.get("ts").and_then(parse_ts_value));
    let mut out = vec![header_line(subagent)];
    let mut last_ts = first_ts.or(fallback_ts);
    for (idx, msg) in msgs.iter().enumerate() {
        let Some(obj) = msg.as_object() else {
            out.push("bad".to_owned());
            continue;
        };
        if is_display_only(obj) {
            continue;
        }
        if let Some(ts) = obj.get("ts").and_then(parse_ts_value) {
            last_ts = Some(ts);
        }
        let ts = last_ts.as_deref();
        match obj.get("role").and_then(Value::as_str) {
            Some("assistant") => push_assistant(obj, idx, ts, &mut out),
            Some("user") => push_user(obj, ts, &mut out),
            Some(_) => push_ts_marker(ts, &mut out),
            None => out.push("bad".to_owned()),
        }
    }
    out
}

fn header_line(subagent: bool) -> String {
    json!({"type": "cline_session", "subagent": subagent}).to_string()
}

fn is_display_only(obj: &Map<String, Value>) -> bool {
    obj.get("metadata")
        .and_then(|m| m.get("displayOnly"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn push_ts_marker(ts: Option<&str>, out: &mut Vec<String>) {
    if let Some(t) = ts {
        out.push(json!({"type": "cline", "timestamp": t}).to_string());
    }
}

fn push_assistant(obj: &Map<String, Value>, idx: usize, ts: Option<&str>, out: &mut Vec<String>) {
    let tools = match obj.get("content") {
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(items)) => collect_tool_uses(items, out),
        _ => {
            out.push("bad".to_owned());
            return;
        }
    };
    let model = extract_model(obj).unwrap_or("");
    let usage = extract_usage(obj).unwrap_or_else(|| json!({}));
    let ts_part = ts
        .map(|t| format!(",\"timestamp\":{}", Value::from(t)))
        .unwrap_or_default();
    out.push(format!(
        "{{\"type\":\"assistant\",\"uuid\":\"cline_u_{idx}\",\"message\":{{\"model\":{},\"role\":\"assistant\",\"content\":{},\"usage\":{usage}}}{ts_part}}}",
        Value::from(model),
        Value::Array(tools),
    ));
}

fn collect_tool_uses(items: &[Value], out: &mut Vec<String>) -> Vec<Value> {
    let mut tools = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let Some(id) = non_empty_str(item.get("id")) else {
            out.push("bad".to_owned());
            continue;
        };
        let Some(raw_name) = non_empty_str(item.get("name")) else {
            out.push("bad".to_owned());
            continue;
        };
        let (name, input) = normalise_tool(raw_name, item.get("input"));
        tools.push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
    }
    tools
}

fn push_user(obj: &Map<String, Value>, ts: Option<&str>, out: &mut Vec<String>) {
    let results = match obj.get("content") {
        Some(Value::String(_)) => Vec::new(),
        Some(Value::Array(items)) => collect_tool_results(items, out),
        _ => {
            out.push("bad".to_owned());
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
    out.push(rec.to_string());
}

fn collect_tool_results(items: &[Value], out: &mut Vec<String>) -> Vec<Value> {
    let mut results = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let Some(id) = non_empty_str(item.get("tool_use_id")) else {
            out.push("bad".to_owned());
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
        return Some(json!({
            "input_tokens": prompt.saturating_sub(cached),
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
                    .join(" && ");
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
            let mut parts = vec![cmd.to_owned()];
            if let Some(args) = obj.get("args").and_then(Value::as_array) {
                parts.extend(args.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            Some(parts.join(" "))
        }
        _ => None,
    }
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
mod tests {
    use super::*;
    use std::io::{self, BufReader};

    struct FailReader;
    impl Read for FailReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(5))
        }
    }

    fn read_lines(bytes: &[u8]) -> Vec<String> {
        let mut out = String::new();
        memory_reader(bytes).read_to_string(&mut out).expect("read");
        out.lines().map(str::to_owned).collect()
    }

    #[test]
    fn error_oversized_and_malformed_inputs_handle_bom_and_io_errors() {
        let err = jsonl_reader(Box::new(BufReader::new(FailReader)), None)
            .err()
            .expect("read error");
        assert!(err.starts_with("a file cannot be read:"), "{err}");

        let body = br#"[{"role":"user","ts":1794204001000,"content":"ok"}]"#;
        let mut exact_bom = b"\xEF\xBB\xBF".to_vec();
        exact_bom.resize(exact_bom.len() + MAX_BYTES - body.len(), b' ');
        exact_bom.extend_from_slice(body);
        let mut ok_out = String::new();
        jsonl_reader(Box::new(BufReader::new(Cursor::new(exact_bom))), None)
            .expect("exact MAX_BYTES + BOM fits")
            .read_to_string(&mut ok_out)
            .expect("read");
        assert!(ok_out.contains("\"type\":\"cline\""), "{ok_out}");

        let mut over_bom = b"\xEF\xBB\xBF".to_vec();
        over_bom.resize(over_bom.len() + MAX_BYTES + 1, b' ');
        let mut bad_out = String::new();
        jsonl_reader(Box::new(BufReader::new(Cursor::new(over_bom))), None)
            .expect("oversized returns bad marker")
            .read_to_string(&mut bad_out)
            .expect("read");
        assert_eq!(bad_out, "bad\n");
        assert_eq!(read_lines(&vec![b' '; MAX_BYTES + 1]), vec!["bad"]);
        assert_eq!(read_lines(b"not-json"), vec!["bad"]);
        assert_eq!(read_lines(b"42"), vec!["bad"]);
        assert_eq!(read_lines(b"{}"), vec!["bad"]);
    }

    #[test]
    fn empty_and_display_only_docs_emit_no_header_timestamp() {
        for raw in [
            b"[]".as_slice(),
            br#"{"messages":[]}"#,
            br#"{"updated_at":"2026-11-09T06:00:00Z","messages":[{"role":"user","ts":1794204001000,"metadata":{"displayOnly":true},"content":"hidden"}]}"#,
        ] {
            let lines = read_lines(raw);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(!lines[0].contains("\"timestamp\""), "{lines:?}");
        }
    }

    #[test]
    fn sdk_shapes_cover_bom_display_only_usage_and_tools() {
        let mut bom_doc = b"\xEF\xBB\xBF".to_vec();
        let sdk = json!({
            "version": 1, "agent": "subagent",
            "messages": [
                "not-an-obj",
                {"role": "user", "ts": 1_794_204_001_000i64, "metadata": {"displayOnly": true}, "content": "hidden"},
                {"role": "assistant", "content": 123}, {"role": "user", "content": 123},
                {"role": "system", "ts": false, "content": "sys"},
                {"ts": 1_794_204_005_000i64, "content": "no-role"},
                {
                    "role": "assistant", "modelInfo": {"id": "claude-sonnet-5-5"},
                    "metrics": {"inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 2, "cacheWriteTokens": 1},
                    "content": [
                        {"type": "thinking", "thinking": "t"},
                        {"type": "tool_use", "name": "run_commands"},
                        {"type": "tool_use", "id": "bad_name", "name": ""},
                        {"type": "tool_use", "id": "c1", "name": "run_commands", "input": {"cwd": "/w", "commands": [{"command": "git", "args": ["status"]}, 99]}},
                        {"type": "tool_use", "id": "c2", "name": "read_files", "input": {"paths": ["a.rs"]}},
                        {"type": "tool_use", "id": "c3", "name": "editor", "input": {"path": "b.rs", "new_text": "x"}},
                        {"type": "tool_use", "id": "c4", "name": "editor", "input": {"path": "b.rs", "old_text": "x", "new_text": "y"}},
                        {"type": "tool_use", "id": "c5", "name": "search_files", "input": {"path": "."}}
                    ]
                },
                {"role": "user", "content": [
                    {"type": "text", "text": "note"}, {"type": "tool_result"},
                    {"type": "tool_result", "tool_use_id": "c1", "content": "ok", "is_error": false}
                ]}
            ]
        });
        bom_doc.extend_from_slice(sdk.to_string().as_bytes());
        let joined = read_lines(&bom_doc).join("\n");
        assert!(!joined.contains("hidden"), "{joined}");
        assert!(!joined.contains("06:00:01"), "{joined}");
        for needle in [
            "\"subagent\":true",
            "\"model\":\"claude-sonnet-5-5\"",
            "\"input_tokens\":10",
            "\"command\":\"git status\"",
            "\"cwd\":\"/w\"",
            "\"name\":\"Write\"",
            "\"name\":\"Edit\"",
            "\"name\":\"Read\"",
            "\"name\":\"search_files\"",
        ] {
            assert!(joined.contains(needle), "missing {needle}: {joined}");
        }
    }

    #[test]
    fn legacy_shapes_cover_fallbacks_empty_model_and_tools() {
        let legacy = json!([
            {"role": "assistant", "content": "hi", "modelInfo": {"id": null, "modelId": "gpt-5.3-codex"}, "metrics": {"tokens": {"prompt": 100, "completion": 20, "cached": 30}}},
            {"role": "assistant", "content": "plain", "modelInfo": {"id": "", "modelId": ""}},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "l1", "name": "execute_command", "input": "echo hi"},
                {"type": "tool_use", "id": "l2", "name": "execute_command", "input": {"command": null, "cmd": "pwd", "cwd": "/w"}},
                {"type": "tool_use", "id": "l3", "name": "execute_command", "input": {"command": "", "cmd": "ls"}},
                {"type": "tool_use", "id": "l4", "name": "execute_command", "input": 5},
                {"type": "tool_use", "id": "l5", "name": "write_to_file", "input": {"path": "f.txt"}},
                {"type": "tool_use", "id": "l6", "name": "replace_in_file", "input": {"path": "f.txt"}},
                {"type": "tool_use", "id": "l7", "name": "read_file", "input": {"file_path": "already.rs"}},
                {"type": "tool_use", "id": "l8", "name": "read_file", "input": {}}
            ]},
            {"role": "user", "content": "plain reply"}
        ]);
        let joined = read_lines(legacy.to_string().as_bytes()).join("\n");
        for needle in [
            "\"subagent\":false",
            "\"model\":\"gpt-5.3-codex\"",
            "\"input_tokens\":70",
            "\"model\":\"\",\"role\":\"assistant\",\"content\":[],\"usage\":{}",
            "\"command\":\"echo hi\"",
            "\"command\":\"pwd\"",
            "\"command\":\"ls\"",
            "\"cwd\":\"/w\"",
        ] {
            assert!(joined.contains(needle), "missing {needle}: {joined}");
        }
    }

    #[test]
    fn non_utf8_bytes_are_lossy_not_fatal_and_mtime_fallback_applies() {
        let dir = std::env::temp_dir().join(format!("bigsister-cline-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("api_conversation_history.json");
        let mut raw = br#"[{"role":"user","content":"bad "#.to_vec();
        raw.push(0xFF);
        raw.extend_from_slice(br#" text"}]"#);
        std::fs::write(&file, &raw).expect("write");
        let f = std::fs::File::open(&file).expect("open");
        let mut out = String::new();
        jsonl_reader(Box::new(BufReader::new(f)), Some(&file))
            .expect("open file")
            .read_to_string(&mut out)
            .expect("read");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.contains("\"timestamp\":\"20"), "{out}");
    }
}
