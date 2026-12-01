use super::*;
use serde::de::Visitor;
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

    let mut b = parse::Budget { nodes_left: 4 };
    assert!(
        parse::BoundedValue(&mut b)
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
