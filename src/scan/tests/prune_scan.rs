use std::rc::Rc;

use super::parallel::test_dir;
use super::*;
use crate::cli::Command;
use crate::detectors;
use crate::programs::Programs;
use crate::scan::json_scan::{scan_first_timestamp, scan_slim_assistant, scan_slim_user};
use crate::scan::prep::{
    MAX_PREP_EVENTS, MAX_PREP_RAW_BYTES, ParsedRecord, PrepBuffers, PrepareOpts, PreparedEvent,
    PreparedFile, prepare_file_with_bufs,
};
use crate::scan::prune::{
    ClaudeLineScan, CompactId, OptLabel, OptU64, SlimCacheCreation, SlimParse,
};

fn expect_asst(line: &str) -> SlimAssistant {
    match scan_slim_assistant(line) {
        SlimParse::Parsed(a) => a,
        SlimParse::Fallback | SlimParse::Invalid => panic!("expected parsed assistant: {line}"),
    }
}

#[test]
fn json_scan_matches_serde_json_on_strings_escapes_and_surrogates() {
    let valid = [
        r#"{"a":"plain long string over sixteen bytes","b":"\"\\\/\b\f\n\r\t"}"#,
        r#"{"k\u0041":"\u0041\u006a\u006F\uD83D\uDE00","u":"ok"}"#,
        r#"{"uuid":"u\u002d1","timestamp":"2026-11-10T00:00:00Z"}"#,
    ];
    for s in valid {
        assert!(serde_json::from_str::<Value>(s).is_ok(), "serde valid: {s}");
        assert!(scan_slim_user(s).is_some(), "user valid: {s}");
        assert!(
            matches!(scan_slim_assistant(s), SlimParse::Parsed(_)),
            "asst valid: {s}"
        );
    }
    let invalid = [
        "{\"a\":\"unterminated",
        "{\"a\":\"raw\x01ctrl\"}",
        "{\"a\":\"\\x\"}",
        "{\"a\":\"\\u12\"}",
        "{\"a\":\"\\u123g\"}",
        "{\"a\":\"\\uD83D\"}",
        "{\"a\":\"\\uD83D\\u0041\"}",
        "{\"a\":\"\\uDE00\"}",
        "{\"k",
    ];
    for s in invalid {
        assert!(serde_json::from_str::<Value>(s).is_err(), "serde err: {s}");
        assert!(scan_slim_user(s).is_none(), "user err: {s}");
        assert!(
            matches!(scan_slim_assistant(s), SlimParse::Invalid),
            "asst err: {s}"
        );
    }
}

#[test]
fn json_scan_matches_serde_json_on_numbers_arrays_depth_and_trailing() {
    let valid = [
        r#"{"n":[0,-0,-1,18446744073709551615,18446744073709551616,-9223372036854775808,-9223372036854775809,1.25,1e5,1E+5,1e-5],"f":false,"t":true,"z":null,"e":[],"o":{}}"#,
        "[]",
        "42",
        "\"str\"",
        &format!("{}{}", "[".repeat(127), "]".repeat(127)),
    ];
    for s in valid {
        assert!(serde_json::from_str::<Value>(s).is_ok(), "serde valid: {s}");
        assert!(scan_slim_user(s).is_some(), "user valid: {s}");
        assert!(
            matches!(scan_slim_assistant(s), SlimParse::Parsed(_)),
            "asst valid: {s}"
        );
    }
    let invalid = [
        r#"{"n":01}"#,
        r#"{"n":-}"#,
        r#"{"n":1.}"#,
        r#"{"n":1e}"#,
        r#"{"n":1e+}"#,
        r#"{"n":1e999}"#,
        r#"{"n":-1e999}"#,
        r#"{"n":1.7976931348623158e308}"#,
        r#"{"a":1 "b":2}"#,
        r#"[1 2]"#,
        r#"{} trailing"#,
        r#"{1:2}"#,
        &format!("{}{}", "[".repeat(128), "]".repeat(128)),
    ];
    for s in invalid {
        assert!(serde_json::from_str::<Value>(s).is_err(), "serde err: {s}");
        assert!(scan_slim_user(s).is_none(), "user err: {s}");
        assert!(
            matches!(scan_slim_assistant(s), SlimParse::Invalid),
            "asst err: {s}"
        );
    }
}

#[test]
fn json_scan_handles_non_string_and_non_object_fields() {
    let line = concat!(
        r#" { "type" : 9 , "uuid" : 1 , "timestamp" : 2 , "#,
        r#""effort" : 3 , "attributionAgent" : true , "message" : 4 } "#
    );
    let a = expect_asst(line);
    assert!(!a.is_assistant && !a.message_is_object);
    assert!(matches!(a.effort, OptLabel::Invalid));
    assert!(matches!(a.attribution_agent, OptLabel::Invalid));
    let u = scan_slim_user(line).expect("valid json");
    assert!(u.uuid.is_none() && u.timestamp.is_none());

    let a2 = expect_asst(r#"{"type":"assistant","message":{"id":"m1","usage":7}}"#);
    assert!(a2.message_is_object && a2.usage.is_none());

    let bad_cc = concat!(
        r#"{"type":"assistant","message":{"id":"m2","usage":"#,
        r#"{"input_tokens":null,"output_tokens":-1,"cache_read_input_tokens":"x","#,
        r#""cache_creation_input_tokens":18446744073709551616,"cache_creation":99,"extra":1}}}"#
    );
    let usage = expect_asst(bad_cc).usage.expect("usage");
    assert_eq!(usage.input.as_nullable_u64(), Some(0));
    assert_eq!(usage.output.as_nullable_u64(), None);
    assert_eq!(usage.cache_read.as_nullable_u64(), None);
    assert_eq!(usage.cache_write.as_nullable_u64(), None);
    assert!(matches!(usage.cache_creation, SlimCacheCreation::Invalid));

    let good_cc = concat!(
        r#"{"type":"assistant","message":{"id":"m3","usage":{"cache_creation":"#,
        r#"{"ephemeral_5m_input_tokens":5,"ephemeral_1h_input_tokens":6,"other":7}}}}"#
    );
    assert!(matches!(
        expect_asst(good_cc).usage.expect("usage").cache_creation,
        SlimCacheCreation::Present {
            five: OptU64::Num(5),
            hour: OptU64::Num(6)
        }
    ));
    assert!(scan_first_timestamp(r#"{"timestamp":"2026-11-10T00:00:00Z"}"#).is_some());
    let raw_key =
        r#"{"$serde_json::private::RawValue":"{\"timestamp\":\"2026-11-10T00:00:00Z\"}"}"#;
    let expected_ts = serde_json::from_str::<Value>(raw_key).ok().and_then(|v| {
        v.get("timestamp")
            .and_then(Value::as_str)
            .and_then(crate::time::parse_ts)
    });
    assert_eq!(scan_first_timestamp(raw_key), expected_ts);
    assert!(matches!(scan_slim_assistant(raw_key), SlimParse::Fallback));
}

#[test]
fn compact_id_and_line_hints_edge_cases() {
    let empty = CompactId::from_str("");
    assert!(empty.is_empty());
    let inline = CompactId::from_str("u-000-000-0000-0000-000000000000");
    let long = CompactId::from_str(&"x".repeat(48));
    assert!(!inline.is_empty() && !long.is_empty());
    assert_ne!(CompactId::from_str("Aa"), CompactId::from_str("aa"));
    assert!(CompactId::from_str("a") < CompactId::from_str("b"));

    let line = r#"{"role":"assistant"}"#;
    let h1 = LineHints::compute(line);
    let h2 = ClaudeLineScan::scan(line).hints();
    assert!(h1.has(LineHints::ASSISTANT) && h2.has(LineHints::ASSISTANT));
}

struct NoopPrunable;

impl Detector for NoopPrunable {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Claude]
    }
    fn wants(&self, _s: &Session, line: &str) -> bool {
        line.contains("\"type\":\"assistant\"")
    }
    fn prefilter(&self) -> Option<Prefilter> {
        Some(Prefilter::Exact(|_, line| {
            line.contains("\"type\":\"assistant\"")
        }))
    }
    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        Some((crate::scan::claude_bits::TYPE_ASSISTANT, 0))
    }
    fn allows_claude_pruning(&self) -> bool {
        true
    }
    fn record(&mut self, _s: &Session, _r: &Record<'_>) {}
    fn section(&self, _opts: &Opts) -> Section {
        Section::default()
    }
}

fn write_pruned_edge_fixtures(dir: &Path, ts: &str) {
    let u = r#""usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}"#;
    let lines = [
        format!(
            r#"{{"type":"user","x":{{"type":"assistant"}},"entrypoint":"cli","timestamp":"{ts}","uuid":"u0"}}"#
        ),
        format!(r#"{{"type":"user","timestamp":"{ts}","uuid":"u1"}}"#),
        format!(r#"{{"type":"user","timestamp":"{ts}","uuid":"u1"}}"#),
        r#"{"type":"user", bad}"#.to_owned(),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a1","message":{{"id":"m1","model":"claude-sonnet-4-6",{u}}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a1","message":{{"id":"m1","model":"claude-sonnet-4-6"}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a1b","message":{{"id":"m1","model":"claude-sonnet-4-6"}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a2","message":7}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a3","effort":7,"message":{{"id":"m3","model":"claude-sonnet-4-6",{u}}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a4","attributionAgent":7,"message":{{"id":"m4","model":"claude-sonnet-4-6",{u}}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a5","message":{{"id":"m5","model":"claude-sonnet-4-6","usage":{{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"cache_creation":7}}}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","message":{{"model":"gpt-6.2-astra", bad}}"#
        ),
        format!("{CLAUDE_BLOB_PREFIX}not-closing-brace"),
    ];
    fs::write(dir.join("session.jsonl"), lines.join("\n") + "\n").expect("write");
    fs::write(
        dir.join("synth.jsonl"),
        format!(
            r#"{{"type":"assistant","sessionId":"s2","timestamp":"{ts}","uuid":"sy1","message":{{"id":"ms1","model":"<synthetic>"}}}}"#
        ) + "\n",
    )
    .expect("write synth");
    fs::write(dir.join("bad_utf8.jsonl"), b"\xff\xfe\n").expect("write bad utf8");
    fs::write(
        dir.join("empty.jsonl.zst"),
        [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00],
    )
    .expect("write empty zst");
}

#[test]
fn pruned_claude_paths_handle_malformed_duplicates_and_bad_shapes() {
    let dir = test_dir("prune-edges");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    write_pruned_edge_fixtures(&dir, "2026-11-10T00:00:00Z");

    let prices = Rc::new(Prices::bundled());
    let programs = Rc::new(Programs::from_env());
    let mut dets = detectors::build(Command::All, &programs, &prices);
    dets.push(Box::new(NoopPrunable));
    let stats = scan(
        &[(Agent::Claude, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut dets,
    );
    assert_eq!(stats[0].files, 4);
    assert!(stats[0].bad_lines >= 3);
    assert_eq!(stats[0].unreadable, 0);
    fs::remove_dir_all(&dir).expect("clean up");
}

fn write_pruned_contested_fixtures(dir: &Path, ts: &str) {
    let edit = format!(
        r#"{{"type":"assistant","timestamp":"{ts}","uuid":"e","message":{{"content":[{{"type":"tool_use","name":"Edit","input":{{"file_path":"src/lib.rs"}}}}]}}}}"#
    );
    let write = |name: &str, lines: &[String]| {
        fs::write(dir.join(name), lines.join("\n") + "\n").expect("write");
    };
    write(
        "s1.jsonl",
        &[
            format!(r#"{{"type":"user","cwd":"/repo","timestamp":"{ts}","uuid":"u1"}}"#),
            format!(
                r#"{{"type":"assistant","cwd":null,"timestamp":"{ts}","uuid":"a1","message":{{"id":"m1","model":"claude-sonnet-4-6","content":[{{"type":"text","text":"ok"}}]}}}}"#
            ),
            edit.replace(r#""e""#, r#""e1""#),
        ],
    );
    write(
        "s2.jsonl",
        &[
            format!(r#"{{"type":"user","cwd":"/repo","timestamp":"{ts}","uuid":"u2"}}"#),
            format!(
                r#"{{"type":"assistant","timestamp":"{ts}","uuid":"a2","message":{{"id":"m2","model":"claude-sonnet-4-6","content":[{{"type":"text","text":"cwd"}}]}}}}"#
            ),
            edit.replace(r#""e""#, r#""e2""#),
        ],
    );
    write(
        "s3.jsonl",
        &[
            format!(r#"{{"type":"user","cwd":"/repo","timestamp":"{ts}","uuid":"u3"}}"#),
            format!(r#"{{"type":"user","cwd":123,"timestamp":"{ts}","uuid":"u4"}}"#),
            edit.replace(r#""e""#, r#""e3""#),
        ],
    );
    write(
        "s4.jsonl",
        &[
            format!(
                r#"{{"type":"user","cwd":"/a","cwd":"\u002frepo","timestamp":"{ts}","uuid":"u5"}}"#
            ),
            edit.replace(r#""e""#, r#""e4""#),
        ],
    );
}

struct ForceUnpruned;

impl Detector for ForceUnpruned {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Claude]
    }
    fn wants(&self, _s: &Session, _line: &str) -> bool {
        false
    }
    fn record(&mut self, _s: &Session, _r: &Record<'_>) {}
    fn section(&self, _opts: &Opts) -> Section {
        Section::default()
    }
}

#[test]
fn slim_cwd_duplicate_and_escape_shapes() {
    assert!(matches!(
        scan_slim_assistant(r#"{"cwd":nope}"#),
        SlimParse::Invalid
    ));
    assert!(matches!(
        expect_asst(r#"{"cwd":"/a","cwd":null}"#).cwd,
        OptLabel::Missing
    ));
    assert!(matches!(
        expect_asst(r#"{"cwd":"/a","cwd":123}"#).cwd,
        OptLabel::Invalid
    ));
    assert!(matches!(
        &expect_asst(r#"{"cwd":"/a","cwd":"/b"}"#).cwd,
        OptLabel::Str(id) if id.as_str() == "/b"
    ));
    assert!(!ClaudeLineScan::scan(r#"{"cwd":"\u002frepo"}"#).can_prune());
}

#[test]
fn pruned_claude_cwd_tracks_str_null_and_invalid_for_contested() {
    let dir = test_dir("prune-contested-cwd");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    write_pruned_contested_fixtures(&dir, "2026-11-10T10:00:00Z");
    let (prices, programs) = (Rc::new(Prices::bundled()), Rc::new(Programs::from_env()));
    let mut pruned = detectors::build(Command::All, &programs, &prices);
    let _ = scan(
        &[(Agent::Claude, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut pruned,
    );
    let mut unpruned = detectors::build(Command::All, &programs, &prices);
    unpruned.push(Box::new(ForceUnpruned));
    let _ = scan(
        &[(Agent::Claude, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut unpruned,
    );
    let opts = Opts {
        paths: true,
        limit: 20,
        ..Opts::default()
    };
    for (p, u) in pruned.iter().zip(unpruned.iter().take(pruned.len())) {
        let (ps, us) = (p.section(&opts), u.section(&opts));
        assert_eq!(
            (ps.name, ps.summary, ps.notes),
            (us.name, us.summary, us.notes)
        );
        assert_eq!(ps.tables.len(), us.tables.len());
        for (pt, ut) in ps.tables.iter().zip(&us.tables) {
            assert_eq!(
                (&pt.title, &pt.columns, &pt.rows, pt.omitted),
                (&ut.title, &ut.columns, &ut.rows, ut.omitted)
            );
        }
    }
    let contested = pruned
        .iter()
        .find_map(|d| Some(d.section(&opts)).filter(|s| s.name == "contested"))
        .expect("contested section");
    assert_eq!(
        contested.tables[1].rows[0][0],
        serde_json::json!("/repo/src/lib.rs")
    );
    assert_eq!(contested.tables[1].rows[0][1], serde_json::json!(3));
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn bench_shaped_claude_lines_with_cwd_allocate_zero_json_values() {
    let dir = test_dir("prune-bench-cwd");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let file = dir.join("bench.jsonl");
    let ts = "2026-12-02T00:00:00.000Z";
    let body = format!(
        concat!(
            r#"{{"cwd":"/home/bench/proj0","type":"user","uuid":"u1","timestamp":"{ts}","message":{{"role":"user","content":"hi"}}}}"#,
            "\n",
            r#"{{"cwd":"/home/bench/proj0","type":"assistant","uuid":"a1","timestamp":"{ts}","message":{{"id":"m1","model":"claude-sonnet-4-5-20250929","content":[{{"type":"text","text":"ok"}}],"usage":{{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#,
            "\n",
        ),
        ts = ts
    );
    fs::write(&file, body).expect("write bench");
    let (prices, programs) = (Rc::new(Prices::bundled()), Rc::new(Programs::from_env()));
    let dets = detectors::build(Command::All, &programs, &prices);
    let active: Vec<_> = dets
        .iter()
        .filter(|d| d.agents().contains(&Agent::Claude))
        .collect();
    assert!(active.iter().all(|d| d.allows_claude_pruning()));
    let prefilters: Vec<_> = active.iter().map(|d| d.prefilter().expect("pre")).collect();
    let claude_bits: Vec<_> = active
        .iter()
        .map(|d| d.claude_scan_bits().expect("bits"))
        .collect();
    let opts = PrepareOpts {
        agent: Agent::Claude,
        root: &dir,
        prefilters: Some(&prefilters),
        claude_bits: Some(&claude_bits),
        hints_skip_raw_mask: 0,
        api_request_mask: 0,
        allow_claude_pruning: true,
        prices: &prices,
        max_events: MAX_PREP_EVENTS,
        max_raw_bytes: MAX_PREP_RAW_BYTES,
        antigravity_hierarchy: None,
    };
    let PreparedFile::Ready(ready) = prepare_file_with_bufs(&file, &opts, PrepBuffers::default())
    else {
        panic!("expected ready file");
    };
    assert_eq!(ready.slim.len(), 2);
    assert!(ready.events.iter().all(|e| !matches!(
        e,
        PreparedEvent::Candidate(c) if matches!(c.parsed, Some(ParsedRecord::Value(_)))
    )));
    fs::remove_dir_all(&dir).expect("clean up");
}
