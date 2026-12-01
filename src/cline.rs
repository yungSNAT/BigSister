//! Cline transcript parsing: rewrites SDK session files (`*.messages.json`) and legacy
//! task files (`api_conversation_history.json`) into the Claude Code JSONL shape the
//! detectors read.

use std::fmt::Write as _;
use std::io::{BufRead, Cursor, Read};

use jiff::Timestamp;
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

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
    let mut budget = Budget {
        nodes_left: max_nodes,
    };
    let mut de = serde_json::Deserializer::from_str(&text);
    let seed = DocSeed {
        budget: &mut budget,
        max_out_bytes,
    };
    let Ok(doc) = seed.deserialize(&mut de) else {
        return bad_reader();
    };
    if !doc.saw_messages || de.end().is_err() {
        return bad_reader();
    }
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

struct Budget {
    nodes_left: usize,
}

impl Budget {
    fn take<E: de::Error>(&mut self) -> Result<(), E> {
        self.nodes_left = self
            .nodes_left
            .checked_sub(1)
            .ok_or_else(|| E::custom("JSON element limit exceeded"))?;
        Ok(())
    }
}

struct BoundedValue<'a>(&'a mut Budget);

impl<'de> DeserializeSeed<'de> for BoundedValue<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for BoundedValue<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Bool(v))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::from(v))
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::from(v))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        self.0.take()?;
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::String(v.to_owned()))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        self.0.take()?;
        let mut out = Vec::new();
        while let Some(el) = seq.next_element_seed(BoundedValue(self.0))? {
            out.push(el);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        self.0.take()?;
        let mut out = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            let v = map.next_value_seed(BoundedValue(self.0))?;
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }
}

struct DocOutput {
    subagent: bool,
    updated_at: Option<String>,
    body: String,
    saw_messages: bool,
}

struct DocSeed<'a> {
    budget: &'a mut Budget,
    max_out_bytes: usize,
}

impl<'de> DeserializeSeed<'de> for DocSeed<'_> {
    type Value = DocOutput;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<DocOutput, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for DocSeed<'_> {
    type Value = DocOutput;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Cline message list or session object")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<DocOutput, A::Error> {
        let mut body = String::new();
        stream_messages(seq, self.budget, self.max_out_bytes, &mut body)?;
        Ok(DocOutput {
            subagent: false,
            updated_at: None,
            body,
            saw_messages: true,
        })
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DocOutput, A::Error> {
        self.budget.take()?;
        let mut out = DocOutput {
            subagent: false,
            updated_at: None,
            body: String::new(),
            saw_messages: false,
        };
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "agent" => {
                    let v = map.next_value_seed(BoundedValue(self.budget))?;
                    out.subagent = matches!(v.as_str(), Some("subagent" | "teammate"));
                }
                "updated_at" => {
                    let v = map.next_value_seed(BoundedValue(self.budget))?;
                    out.updated_at = parse_ts_value(&v);
                }
                "messages" => {
                    out.body.clear();
                    out.saw_messages = true;
                    map.next_value_seed(MessagesSeed {
                        budget: self.budget,
                        max_out_bytes: self.max_out_bytes,
                        body: &mut out.body,
                    })?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(out)
    }
}

struct MessagesSeed<'a> {
    budget: &'a mut Budget,
    max_out_bytes: usize,
    body: &'a mut String,
}

impl<'de> DeserializeSeed<'de> for MessagesSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for MessagesSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a messages array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        stream_messages(seq, self.budget, self.max_out_bytes, self.body)
    }
}

fn stream_messages<'de, A: SeqAccess<'de>>(
    mut seq: A,
    budget: &mut Budget,
    max_out_bytes: usize,
    out: &mut String,
) -> Result<(), A::Error> {
    budget.take()?;
    let mut last_ts = None;
    let mut idx = 0usize;
    while let Some(msg) = seq.next_element_seed(BoundedValue(budget))? {
        rewrite_message(&msg, idx, &mut last_ts, out);
        idx += 1;
        if out.len() > max_out_bytes {
            return Err(de::Error::custom("output limit exceeded"));
        }
    }
    Ok(())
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
        assert_eq!(read_lines(b"[] trailing"), vec!["bad"]);
        assert_eq!(read_lines(br#"{"messages":123}"#), vec!["bad"]);
        assert_eq!(read_lines(br#"{"messages":[oops]}"#), vec!["bad"]);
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
    fn undated_messages_never_inherit_lookahead_updated_at_or_mtime() {
        let raw = br#"{
            "updated_at": "2026-11-09T06:00:00Z",
            "extra_ignored": {"nested": [1, true]},
            "messages": [
                {"role": "assistant", "content": [{"type": "tool_use", "id": "u0", "name": "execute_command", "input": {"command": "echo before"}}]},
                {"role": "assistant", "ts": 1794204005000, "content": [{"type": "tool_use", "id": "u1", "name": "execute_command", "input": {"command": "echo dated"}}]},
                {"role": "user", "content": "after"}
            ]
        }"#;
        let mtime = Some(Timestamp::from_millisecond(1_794_204_009_000).expect("ts"));
        let mut out = String::new();
        jsonl_reader(Box::new(BufReader::new(Cursor::new(raw.as_slice()))), mtime)
            .expect("reader")
            .read_to_string(&mut out)
            .expect("read");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(
            lines[0].contains("\"inferred_time\":\"2026-11-09T06:00:00Z\""),
            "{lines:?}"
        );
        assert!(
            lines[0].contains("\"inferred_time_source\":\"updated_at\""),
            "{lines:?}"
        );
        assert!(!lines[0].contains("\"timestamp\""), "{lines:?}");
        assert!(!lines[1].contains("\"timestamp\""), "{lines:?}");
        assert!(
            lines[2].contains("\"timestamp\":\"2026-11-09T06:00:05Z\""),
            "{lines:?}"
        );
        assert!(
            lines[3].contains("\"timestamp\":\"2026-11-09T06:00:05Z\""),
            "{lines:?}"
        );
    }

    #[test]
    fn streaming_caps_reject_amplification_and_output_bloat() {
        let rich = br#"[{"role":"user","content":"ok","meta":{"b":true,"n":-5,"u":12,"f":1.5,"s":"x","z":null,"arr":[1]}}]"#;
        let mut out = String::new();
        rewrite_bytes_with_limits(rich, None, 4096, 64, 4096)
            .read_to_string(&mut out)
            .expect("read rich");
        assert!(out.starts_with("{\"subagent\":false"), "{out}");

        // Small node cap rejects element-heavy payloads without allocating an unbounded DOM.
        let mut small_nodes = String::new();
        rewrite_bytes_with_limits(b"[0,0,0,0,0,0,0,0]", None, 4096, 4, 4096)
            .read_to_string(&mut small_nodes)
            .expect("read");
        assert_eq!(small_nodes, "bad\n");

        // Output byte cap triggers both during streaming messages and after header assembly.
        let mut header_capped = String::new();
        rewrite_bytes_with_limits(b"[]", None, 4096, 100, 20)
            .read_to_string(&mut header_capped)
            .expect("read header cap");
        assert_eq!(header_capped, "bad\n");

        let mut msg_capped = String::new();
        rewrite_bytes_with_limits(
            br#"[{"role":"assistant","content":"a"},{"role":"assistant","content":"b"}]"#,
            None,
            4096,
            100,
            80,
        )
        .read_to_string(&mut msg_capped)
        .expect("read msg cap");
        assert_eq!(msg_capped, "bad\n");

        let mut b = Budget { nodes_left: 4 };
        assert!(
            BoundedValue(&mut b)
                .visit_bytes::<serde_json::Error>(b"")
                .is_err()
        );

        // Production MAX_JSON_NODES cap rejects a ~1 MiB array of 524,289 integers well under MAX_BYTES.
        let mut bomb = Vec::with_capacity(2 * (MAX_JSON_NODES + 2));
        bomb.push(b'[');
        for i in 0..=MAX_JSON_NODES {
            if i > 0 {
                bomb.push(b',');
            }
            bomb.push(b'0');
        }
        bomb.push(b']');
        assert!(bomb.len() < MAX_BYTES);
        assert_eq!(read_lines(&bomb), vec!["bad"]);
    }

    #[test]
    fn structured_commands_preserve_boundaries_and_batches() {
        let single_args = json!([
            {"role": "assistant", "ts": 1_794_204_001_000i64, "content": [
                {"type": "tool_use", "id": "a1", "name": "run_commands", "input": {"commands": [{"command": "echo", "args": ["a b", "c"]}]}},
                {"type": "tool_use", "id": "a2", "name": "run_commands", "input": {"commands": [{"command": "echo", "args": ["a", "b c"]}]}},
                {"type": "tool_use", "id": "a3", "name": "run_commands", "input": {"commands": [{"command": "pwd", "args": []}]}},
                {"type": "tool_use", "id": "a4", "name": "run_commands", "input": {"commands": [{"command": "printf", "args": ["it's", "x|tail", ""]}, "echo ok"]}}
            ]}
        ]);
        let lines = read_lines(single_args.to_string().as_bytes());
        let assistant: Value = serde_json::from_str(&lines[1]).expect("assistant JSON");
        let cmds: Vec<&str> = assistant["message"]["content"]
            .as_array()
            .expect("content")
            .iter()
            .map(|b| b["input"]["command"].as_str().expect("command"))
            .collect();
        assert_ne!(cmds[0], cmds[1]);
        assert_eq!(cmds[0], "echo 'a b' c");
        assert_eq!(cmds[1], "echo a 'b c'");
        assert_eq!(cmds[2], "pwd");
        assert_eq!(cmds[3], "printf 'it'\"'\"'s' 'x|tail' ''\necho ok");
    }

    #[test]
    fn inconsistent_cached_exceeding_prompt_omits_usage() {
        let doc = json!([{
            "role": "assistant",
            "ts": 1_794_204_001_000i64,
            "modelInfo": {"id": "gpt-5.3-codex"},
            "metrics": {"tokens": {"prompt": 10, "completion": 5, "cached": 12}},
            "content": "hi"
        }]);
        let joined = read_lines(doc.to_string().as_bytes()).join("\n");
        assert!(joined.contains("\"usage\":{}"), "{joined}");
        assert!(!joined.contains("\"input_tokens\""), "{joined}");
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
    fn non_utf8_bytes_are_lossy_not_fatal_and_mtime_inferred_without_message_timestamp() {
        let mut raw = br#"[{"role":"user","content":"bad "#.to_vec();
        raw.push(0xFF);
        raw.extend_from_slice(br#" text"}]"#);
        let mtime = Some(Timestamp::from_millisecond(1_794_204_000_000).expect("ts"));
        let mut out = String::new();
        jsonl_reader(Box::new(BufReader::new(Cursor::new(raw))), mtime)
            .expect("read bytes")
            .read_to_string(&mut out)
            .expect("read");
        assert!(
            out.contains("\"inferred_time\":\"2026-11-09T06:00:00Z\""),
            "{out}"
        );
        assert!(out.contains("\"inferred_time_source\":\"mtime\""), "{out}");
        assert!(!out.contains("\"timestamp\""), "{out}");
    }
}
