use std::rc::Rc;

use super::parallel::test_dir;
use super::*;
use crate::cli::Command;
use crate::detectors;
use crate::programs::Programs;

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

fn effective_test_prices() -> Rc<Prices> {
    let json = r#"{
        "claude-sonnet-4-6": {
            "effective_schedules": [
                {"effective_from": "2026-11-10T00:00:00Z", "input_cost_per_token": 1e-4},
                {"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-5}
            ]
        }
    }"#;
    Rc::new(Prices::from_file(json, "dated.json").expect("prices"))
}

fn ts_policy_body() -> String {
    let u = r#""usage":{"input_tokens":1000000,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}"#;
    format!(
        concat!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp": "2026-11-10T12:00:00Z","uuid":"t1","message":{{"model":"claude-sonnet-4-6","id":"m1",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-09T12:00:00Z","timestamp":"2026-11-10T12:00:00Z","uuid":"t2","message":{{"model":"claude-sonnet-4-6","id":"m2",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"not-a-date","uuid":"t3","message":{{"model":"claude-sonnet-4-6","id":"m3","timestamp":"2026-11-10T12:00:00Z",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-10T12:00:00Z","uuid":"t4","message":{{"model":"claude-sonnet-4-6","id":"m4",{u}}},"extra":{{"$serde_json::private::RawValue":"0"}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-10T12:00:00Z","uuid":"t5","message":{{"model":"claude-sonnet-4-6","id":"m5",{u}}},"extra":{{"$serde_json::private::RawValue":"not-json"}}}}"#,
            "\n"
        ),
        u = u
    )
}

fn scan_sections(dir: PathBuf, prices: &Rc<Prices>) -> Vec<Section> {
    let programs = Rc::new(Programs::from_env());
    let mut dets = detectors::build(Command::All, &programs, prices);
    let since = crate::time::parse_ts("2026-11-01T00:00:00Z");
    scan(&[(Agent::Claude, dir)], since, prices, &mut dets);
    let opts = Opts {
        limit: 10,
        by_day: true,
        ..Opts::default()
    };
    dets.iter().map(|d| d.section(&opts)).collect()
}

fn scan_models_section(dir: PathBuf, prices: &Rc<Prices>) -> Section {
    scan_sections(dir, prices)
        .into_iter()
        .find(|s| s.summary.iter().any(|(k, _)| k == "replies"))
        .expect("models")
}

#[test]
fn timestamp_policy_matches_across_slim_and_full_paths() {
    let dir = test_dir("ts-policy");
    let _ = fs::remove_dir_all(&dir);
    let body = ts_policy_body();
    let (slim_dir, full_dir) = (dir.join("slim"), dir.join("full"));
    fs::create_dir_all(&slim_dir).expect("slim");
    fs::create_dir_all(&full_dir).expect("full");
    fs::write(slim_dir.join("a.jsonl"), &body).expect("write slim");
    fs::write(
        full_dir.join("a.jsonl"),
        format!(
            "{body}{{\"type\":\"api-request\",\"timestamp\":\"2026-11-10T12:00:00Z\",\"uuid\":\"ar1\"}}\n"
        ),
    )
    .expect("write full");
    let prices = effective_test_prices();
    let (s_slim, s_full) = (
        scan_models_section(slim_dir, &prices),
        scan_models_section(full_dir, &prices),
    );
    assert_eq!(s_slim.summary, s_full.summary);
    assert_eq!(s_slim.tables[0].rows, s_full.tables[0].rows);
    assert_eq!(s_slim.tables[1].rows, s_full.tables[1].rows);
    let field = |k| s_slim.summary.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    assert_eq!(field("replies"), Some(&serde_json::json!(4)));
    assert_eq!(field("replies_unpriced"), Some(&serde_json::json!(1)));
    assert!(s_slim.tables[0].rows[0].contains(&serde_json::json!(300.0)));
    let expected_day = crate::time::parse_ts("2026-11-10T12:00:00Z")
        .expect("ts")
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .date()
        .to_string();
    assert!(s_slim.tables[1].rows.iter().any(|r| r[0] == "(none)"));
    assert!(
        s_slim.tables[1]
            .rows
            .iter()
            .any(|r| r[0] == expected_day && r.contains(&serde_json::json!(300.0)))
    );
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn reply_priced_whatever_the_order_or_spacing_of_its_message_keys() {
    let dir = test_dir("model-key-order");
    let _ = fs::remove_dir_all(&dir);
    let u = r#""usage":{"input_tokens":1000000,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}"#;
    // `model` after other keys, then spaced, then a synthetic reply in the same order.
    let body = format!(
        concat!(
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-10T12:00:00Z","uuid":"t1","message":{{"id":"m1","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-10T12:00:00Z","uuid":"t2","message": {{"model": "claude-sonnet-4-5-20250929","id":"m2",{u}}}}}"#,
            "\n",
            r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-10T12:00:00Z","uuid":"t3","message":{{"id":"m3","model":"<synthetic>",{u}}}}}"#,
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
        format!(
            "{body}{{\"type\":\"api-request\",\"timestamp\":\"2026-11-10T12:00:00Z\",\"uuid\":\"ar1\"}}\n"
        ),
    )
    .expect("write full");
    let prices = Rc::new(Prices::bundled());
    let (s_slim, s_full) = (
        scan_models_section(slim_dir, &prices),
        scan_models_section(full_dir, &prices),
    );
    assert_eq!(s_slim.summary, s_full.summary);
    let field = |k| s_slim.summary.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    assert_eq!(field("replies"), Some(&serde_json::json!(2)));
    assert_eq!(field("replies_unpriced"), Some(&serde_json::json!(0)));
    assert_eq!(field("unpriced_input_tokens"), Some(&serde_json::json!(0)));
    // 2 million input tokens at USD 3 per million.
    assert!(s_slim.tables[0].rows[0].contains(&serde_json::json!(6.0)));
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn spaced_transcript_reads_as_its_compact_form() {
    let dir = test_dir("spaced-records");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let u = r#""usage":{"input_tokens":1000,"output_tokens":5,"cache_read_input_tokens":4000,"cache_creation_input_tokens":200}"#;
    let turn = |n: u8, ask: &str, reply: &str| {
        format!(
            concat!(
                r#"{{"type":"user","sessionId":"s1","timestamp":"2026-11-10T12:00:0{n}Z","uuid":"u{n}","message":{{"role":"user","content":{ask}}}}}"#,
                "\n",
                r#"{{"type":"assistant","sessionId":"s1","timestamp":"2026-11-10T12:00:1{n}Z","uuid":"a{n}","parentUuid":"u{n}","message":{{"model":"claude-sonnet-4-5-20250929","id":"m{n}","role":"assistant","content":{reply},{u}}}}}"#,
                "\n"
            ),
            n = n,
            ask = ask,
            reply = reply,
            u = u
        )
    };
    let text = r#"[{"type":"text","text":"ok"}]"#;
    let plain = turn(1, r#""hi""#, text) + &turn(2, r#""more""#, text);
    let tools = turn(
        1,
        r#""hi""#,
        r#"[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"/w/a.txt"}}]"#,
    ) + &turn(
        2,
        r#"[{"type":"tool_result","tool_use_id":"toolu_1","content":"x"}]"#,
        text,
    );
    // Claude Code's own `api-request` record, always compact, turns slim parsing off;
    // tool records turn pruning off.
    let api =
        "{\"type\":\"api-request\",\"timestamp\":\"2026-11-10T12:00:00Z\",\"uuid\":\"ar1\"}\n";
    let prices = Rc::new(Prices::bundled());
    let read = |body: &str| {
        fs::write(dir.join("a.jsonl"), body).expect("write");
        scan_sections(dir.clone(), &prices)
    };
    for (compact, tail) in [(&plain, ""), (&plain, api), (&tools, "")] {
        // As Python's `json.dumps` writes it: a space after each colon and comma.
        let spaced = compact.replace("\":", "\": ").replace(",\"", ", \"");
        assert!(spaced.contains(r#"{"type": "assistant", "sessionId": "s1""#));
        let want = read(&format!("{compact}{tail}"));
        let got = read(&format!("{spaced}{tail}"));
        assert_eq!(format!("{want:?}"), format!("{got:?}"), "{spaced}");
        let replies = got
            .iter()
            .flat_map(|s| &s.summary)
            .find(|(k, _)| k == "replies");
        assert_eq!(replies.map(|(_, v)| v), Some(&serde_json::json!(2)));
    }
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn late_model_is_any_model_key_but_the_first_of_message() {
    use crate::scan::feed::has_late_model;
    assert!(has_late_model(r#"{"message":{"id":"m","model":"x"}}"#));
    assert!(has_late_model(r#"{"message": {"model": "x"}}"#));
    assert!(!has_late_model(r#"{"message":{"model":"x","id":"m"}}"#));
    assert!(!has_late_model(r#"{"message":{"id":"m"}}"#));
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
    // Reply m_dup counts once: its spaced, last `type` in file a, then not its copy in file b.
    let sec = dets[1].section(&Opts::default());
    let replies = sec
        .summary
        .iter()
        .find(|(k, _)| k == "replies")
        .map(|(_, v)| v.clone());
    assert_eq!(replies, Some(serde_json::json!(1)));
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

struct PanicOnBegin;

impl Detector for PanicOnBegin {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Claude]
    }
    fn wants(&self, _s: &Session, _line: &str) -> bool {
        false
    }
    fn begin(&mut self, _s: &Session) {
        panic!("apply boom");
    }
    fn record(&mut self, _s: &Session, _r: &Record<'_>) {}
    fn section(&self, _opts: &Opts) -> Section {
        Section::default()
    }
}

fn empty_ready_file() -> PreparedFile {
    PreparedFile::Ready(ReadyFile {
        session: Session {
            agent: Agent::Claude,
            subagent: false,
        },
        bad_lines: 0,
        raw_buf: String::new(),
        slim: Vec::new(),
        events: Vec::new(),
        read_err: None,
        has_api_request: false,
    })
}

#[test]
fn pipeline_propagates_main_thread_apply_panic_without_hanging() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let dir = test_dir("pipe-apply-panic");
        let _ = fs::remove_dir_all(&dir);
        let files: Vec<PathBuf> = (0..4).map(|i| dir.join(format!("a{i}.jsonl"))).collect();
        let prices = Prices::bundled();
        let window = Window {
            since: Some(Timestamp::MIN),
            until: None,
            prices: &prices,
        };
        let mut panic_det = PanicOnBegin;
        let mut dets: Vec<&mut (dyn Detector + 'static)> = vec![&mut panic_det];
        let mut st = RootStats::new(Agent::Claude, dir);
        let mut earlier = Earlier::default();
        let mut ctx = ApplyCtx {
            window: &window,
            dets: &mut dets,
            active: &[0],
            st: &mut st,
            earlier: &mut earlier,
            uuids: std::collections::HashSet::new(),
            replies: std::collections::HashSet::new(),
        };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_pipeline_with(&files, &mut ctx, 2, |_, _| empty_ready_file());
        }));
        let _ = tx.send(res);
    });
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("pipeline deadlocked after apply panic");
    handle.join().expect("thread join");
    let err = res.expect_err("expected apply panic to propagate");
    let msg = err
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| err.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("");
    assert!(msg.contains("apply boom"), "{msg:?}");
}
