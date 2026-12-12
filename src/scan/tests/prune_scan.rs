use std::rc::Rc;

use super::parallel::test_dir;
use super::*;
use crate::cli::Command;
use crate::detectors;
use crate::programs::Programs;
use crate::scan::json_scan::{scan_first_timestamp, scan_slim_assistant, scan_slim_user};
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
    assert!(h1.has(LineHints::ASSISTANT) && !h1.has(LineHints::TYPE_ASSISTANT));
    assert!(h2.has(LineHints::ASSISTANT) && !h2.has(LineHints::TYPE_ASSISTANT));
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

#[test]
fn late_api_request_in_slim_user_slim_assistant_and_zst_triggers_reread() {
    let dir = test_dir("late-api-req");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let ts = "2026-11-10T00:00:00Z";
    fs::write(
        dir.join("a_user_api.jsonl"),
        format!(
            "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"uuid\":\"u1\"}}\n\
             {{\"type\":\"api-request\",\"x\":{{\"type\":\"user\"}},\"timestamp\":\"{ts}\",\"uuid\":\"u2\"}}\n"
        ),
    )
    .expect("write f1");
    fs::write(
        dir.join("b_asst_api.jsonl"),
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"uuid\":\"a1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-sonnet-4-6\"}}}}\n\
             {{\"type\":\"api-request\",\"x\":{{\"type\":\"assistant\"}},\"timestamp\":\"{ts}\",\"uuid\":\"a2\"}}\n"
        ),
    )
    .expect("write f2");
    let plain = format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"uuid\":\"z1\"}}\n\
         {{\"type\":\"api-request\",\"timestamp\":\"{ts}\",\"uuid\":\"z2\",\"payload\":1}}\n"
    );
    let len8 = u8::try_from(plain.len()).expect("short");
    let len32 = u32::try_from(plain.len()).expect("short");
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, len8];
    let header = (len32 << 3) | 1;
    frame.extend_from_slice(&header.to_le_bytes()[..3]);
    frame.extend_from_slice(plain.as_bytes());
    fs::write(dir.join("c_zst_api.jsonl.zst"), frame).expect("write zst");

    let prices = Rc::new(Prices::bundled());
    let programs = Rc::new(Programs::from_env());
    let mut dets = detectors::build(Command::All, &programs, &prices);
    let stats = scan(
        &[(Agent::Claude, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut dets,
    );
    assert_eq!(stats[0].files, 3);
    assert_eq!(stats[0].unreadable, 0);
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn pipeline_runs_sequentially_inside_single_thread_rayon_pool() {
    let dir = test_dir("single-thread-pool");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let ts = "2026-11-10T00:00:00Z";
    for i in 0..3 {
        fs::write(
            dir.join(format!("s{i}.jsonl")),
            format!(r#"{{"type":"user","timestamp":"{ts}","uuid":"u{i}"}}"#) + "\n",
        )
        .expect("write");
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .expect("pool");
    let stats = pool.install(|| {
        let prices = Rc::new(Prices::bundled());
        let programs = Rc::new(Programs::from_env());
        let mut dets = detectors::build(Command::Models, &programs, &prices);
        scan(
            &[(Agent::Claude, dir.clone())],
            Some(Timestamp::MIN),
            &prices,
            &mut dets,
        )
    });
    assert_eq!(stats[0].files, 3);
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn pipeline_recycles_buffers_over_batch() {
    let dir = test_dir("pipe-batch");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let ts = "2026-11-10T00:00:00Z";
    for i in 0..18 {
        fs::write(
            dir.join(format!("f{i:02}.jsonl")),
            format!(r#"{{"type":"user","timestamp":"{ts}","uuid":"u{i}"}}"#) + "\n",
        )
        .expect("write");
    }
    let prices = Rc::new(Prices::bundled());
    let programs = Rc::new(Programs::from_env());
    let mut dets = detectors::build(Command::Models, &programs, &prices);
    let stats = scan(
        &[(Agent::Claude, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut dets,
    );
    assert_eq!(stats[0].files, 18);
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn zst_over_budget_falls_back_to_streaming() {
    let dir = test_dir("zst-budget");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let ts = "2026-11-10T00:00:00Z";
    let zst_path = dir.join("over.jsonl.zst");
    let plain = format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"uuid\":\"z1\"}}\n\
         {{\"type\":\"user\",\"timestamp\":\"{ts}\",\"uuid\":\"z2\"}}\n\
         {{\"type\":\"user\",\"timestamp\":\"{ts}\",\"uuid\":\"z3\"}}\n"
    );
    let len8 = u8::try_from(plain.len()).expect("short");
    let len32 = u32::try_from(plain.len()).expect("short");
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, len8];
    let header = (len32 << 3) | 1;
    frame.extend_from_slice(&header.to_le_bytes()[..3]);
    frame.extend_from_slice(plain.as_bytes());
    fs::write(&zst_path, frame).expect("write zst");

    let prices = Rc::new(Prices::bundled());
    let programs = Rc::new(Programs::from_env());
    let mut st = RootStats::new(Agent::Claude, dir.clone());
    let mut earlier = Earlier::default();
    let window = Window {
        since: Some(Timestamp::MIN),
        until: None,
        prices: &prices,
    };
    let mut dets = detectors::build(Command::All, &programs, &prices);
    let mut refs: Vec<&mut (dyn Detector + 'static)> = dets.iter_mut().map(|d| &mut **d).collect();
    let active: Vec<usize> = (0..refs.len()).collect();
    scan_files_with_budget(
        vec![zst_path],
        &window,
        &mut refs,
        &active,
        &mut st,
        &mut earlier,
        1,
        MAX_PREP_RAW_BYTES,
    );
    assert_eq!(st.files, 1);
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn retained_value_and_slim_heap_bytes_trigger_too_large_directly() {
    let dir = test_dir("retained-budget");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let ts = "2026-11-10T00:00:00Z";
    let pad = "x".repeat(400);
    let prices = Prices::bundled();
    let opts = PrepareOpts {
        agent: Agent::Claude,
        root: &dir,
        prefilters: None,
        claude_bits: None,
        hints_skip_raw_mask: u64::MAX,
        api_request_mask: u64::MAX,
        allow_claude_pruning: true,
        prices: &prices,
        max_events: MAX_PREP_EVENTS,
        max_raw_bytes: 512,
        antigravity_hierarchy: None,
    };
    let tool = format!(
        r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"u1","message":{{"id":"m1","model":"claude-sonnet-4-6","content":[{{"type":"tool_use","id":"t1","name":"Read","input":{{"file_path":"{pad}"}}}}]}}}}"#
    );
    let p_tool = dir.join("big_tool.jsonl");
    fs::write(&p_tool, format!("{tool}\n{tool}\n")).expect("write tool");
    assert!(matches!(
        prepare_file(&p_tool, &opts),
        PreparedFile::TooLarge
    ));

    let p_asst = dir.join("big_slim_asst.jsonl");
    let big_asst =
        format!(r#"{{"type":"assistant","sessionId":"{pad}","timestamp":"{ts}","uuid":"{pad}"}}"#);
    fs::write(&p_asst, format!("{big_asst}\n")).expect("write asst");
    assert!(matches!(
        prepare_file(&p_asst, &opts),
        PreparedFile::TooLarge
    ));

    let p_user = dir.join("big_slim_user.jsonl");
    let big_user = format!(r#"{{"type":"user","timestamp":"{ts}","uuid":"{pad}{pad}"}}"#);
    fs::write(&p_user, format!("{big_user}\n")).expect("write user");
    let user_opts = PrepareOpts {
        claude_bits: Some(&[(crate::scan::claude_bits::TYPE_USER, 0)]),
        ..opts
    };
    assert!(matches!(
        prepare_file(&p_user, &user_opts),
        PreparedFile::TooLarge
    ));
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn timestamp_policy_matches_across_slim_and_full_paths() {
    let dir = test_dir("ts-policy");
    let _ = fs::remove_dir_all(&dir);
    let u = r#""usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}"#;
    let body = format!(
        concat!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp": "2026-11-10T00:00:00Z","uuid":"t1","message":{{"model":"claude-sonnet-4-6","id":"m1",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-09T00:00:00Z","timestamp":"2026-11-10T00:00:00Z","uuid":"t2","message":{{"model":"claude-sonnet-4-6","id":"m2",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"not-a-date","uuid":"t3","message":{{"model":"claude-sonnet-4-6","id":"m3","timestamp":"2026-11-10T00:00:00Z",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","uuid":"t4","message":{{"model":"claude-sonnet-4-6","id":"m4",{u}}},"$serde_json::private::RawValue":"ok"}}"#,
            "\n"
        ),
        u = u
    );
    let (slim_dir, full_dir) = (dir.join("slim"), dir.join("full"));
    fs::create_dir_all(&slim_dir).expect("slim");
    fs::create_dir_all(&full_dir).expect("full");
    fs::write(slim_dir.join("a.jsonl"), &body).expect("write slim");
    fs::write(
        full_dir.join("a.jsonl"),
        format!("{body}{{\"type\":\"api-request\",\"timestamp\":\"2026-11-10T00:00:00Z\",\"uuid\":\"ar1\"}}\n"),
    )
    .expect("write full");
    let prices = Rc::new(Prices::bundled());
    let programs = Rc::new(Programs::from_env());
    let mut d_slim = detectors::build(Command::All, &programs, &prices);
    let mut d_full = detectors::build(Command::All, &programs, &prices);
    scan(
        &[(Agent::Claude, slim_dir)],
        Some(Timestamp::MIN),
        &prices,
        &mut d_slim,
    );
    scan(
        &[(Agent::Claude, full_dir)],
        Some(Timestamp::MIN),
        &prices,
        &mut d_full,
    );
    let get_models = |ds: &[Box<dyn Detector>]| {
        ds.iter()
            .map(|d| d.section(&Opts::default()).summary)
            .find(|s| s.iter().any(|(k, _)| k == "replies"))
            .expect("models")
    };
    assert_eq!(get_models(&d_slim), get_models(&d_full));
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn duplicate_type_key_preserves_reply_id_for_cross_file_dedup() {
    let dir = test_dir("dup-type-key");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let ts = "2026-11-10T00:00:00Z";
    let u = r#""usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}"#;
    fs::write(
        dir.join("a.jsonl"),
        format!(
            r#"{{"type":"user","type": "assistant","sessionId":"s1","timestamp":"{ts}","uuid":"a","message":{{"id":"m_dup","model":"claude-sonnet-4-6",{u}}}}}"#
        ) + "\n",
    )
    .expect("write a");
    fs::write(
        dir.join("b.jsonl"),
        format!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"{ts}","uuid":"b","message":{{"id":"m_dup","model":"claude-sonnet-4-6",{u}}}}}"#
        ) + "\n",
    )
    .expect("write b");

    let prices = Rc::new(Prices::bundled());
    let programs = Rc::new(Programs::from_env());
    let mut dets = vec![
        Box::new(crate::detectors::context::Context::default()) as Box<dyn Detector>,
        detectors::build(Command::Models, &programs, &prices)
            .pop()
            .expect("models"),
    ];
    let stats = scan(
        &[(Agent::Claude, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut dets,
    );
    assert_eq!(stats[0].files, 2);
    // Reply m_dup from file a must suppress the duplicate in file b.
    let sec = dets[1].section(&Opts::default());
    let replies = sec
        .summary
        .iter()
        .find(|(k, _)| k == "replies")
        .map(|(_, v)| v.clone());
    assert_eq!(replies, Some(serde_json::json!(0)));
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
#[should_panic(expected = "prep boom")]
fn pipeline_propagates_worker_panic_without_hanging() {
    let dir = test_dir("pipe-panic");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let files: Vec<PathBuf> = (0..4).map(|i| dir.join(format!("p{i}.jsonl"))).collect();
    let prices = Prices::bundled();
    let window = Window {
        since: Some(Timestamp::MIN),
        until: None,
        prices: &prices,
    };
    let mut dets: Vec<&mut (dyn Detector + 'static)> = Vec::new();
    let mut st = RootStats::new(Agent::Claude, dir.clone());
    let mut earlier = Earlier::default();
    let mut ctx = ApplyCtx {
        window: &window,
        dets: &mut dets,
        active: &[],
        st: &mut st,
        earlier: &mut earlier,
        uuids: std::collections::HashSet::new(),
        replies: std::collections::HashSet::new(),
    };
    let _ = fs::remove_dir_all(&dir);
    run_pipeline_with(&files, &mut ctx, 2, |path, _| {
        assert!(!path.ends_with("p1.jsonl"), "prep boom");
        PreparedFile::Empty(0)
    });
}
