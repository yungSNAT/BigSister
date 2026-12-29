use super::*;

fn value(s: &str) -> Value {
    serde_json::from_str(s).expect("valid JSON")
}

/// A file holding shape `s` and the requests `lines`, each in the window.
fn file_of(lines: &[&str]) -> File {
    let mut f = File::default();
    f.shapes.insert("s".to_owned(), 0);
    f.shape_list
        .push(shape_parts(&value(r#"{"system":[],"tools":[]}"#)));
    for line in lines {
        add_request(&mut f, &value(line), true);
    }
    f
}

fn messages(f: &File, i: usize) -> Vec<u32> {
    let mut out = Vec::new();
    f.each_message(i, |m| out.push(m));
    out
}

/// Each request's estimated tokens add up to its recorded tokens; a tie in remainders
/// gives the token to the earlier part.
#[test]
fn apportion_splits_by_largest_remainder() {
    assert_eq!(apportion(300, &[37, 153, 37]), [49, 202, 49]);
    assert_eq!(apportion(2, &[1, 1, 1]), [1, 1, 0]);
    assert_eq!(apportion(5, &[0, 0]), [0, 0]);
    assert_eq!(apportion(0, &[3, 4]), [0, 0]);
}

fn segment_report() -> Section {
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Context::default();
    let old = "a".repeat(64);
    let new = "b".repeat(64);
    let blob = |hash: &str, text: &str| {
        json!({"type":"api-request-blob","hash":hash,
        "message":{"role":"user","content":[{"type":"text","text":text}]}})
    };
    for v in [
        json!({"type":"api-request-shape","shapeHash":"s","shape":{"system":[{"text":"ππ"}]}}),
        blob(&old, "teacup"),
        blob(&new, "ok"),
        json!({"type":"api-request","id":"base","shapeHash":"s","keep":0,"tail":[old,new]}),
        json!({"type":"api-request","id":"next","shapeHash":"s","base":"base","keep":1,"tail":[new]}),
        json!({"type":"assistant","requestRef":"next","message":{"usage":{
            "input_tokens":1,"cache_read_input_tokens":5,"cache_creation_input_tokens":4}}}),
        json!({"type":"assistant","requestRef":"next","message":{"usage":{"input_tokens":99}}}),
        json!({"type":"api-request-shape","shapeHash":"blank","shape":{}}),
        json!({"type":"api-request","shapeHash":"blank","id":"empty","keep":0,"tail":[]}),
        json!({"type":"assistant","requestRef":"empty","message":{"usage":{"input_tokens":7}}}),
        json!({"type":"api-request","shapeHash":"s","id":"missing","keep":0,"tail":["c".repeat(64)]}),
        json!({"type":"assistant","requestRef":"missing","message":{"usage":{"input_tokens":999}}}),
    ] {
        d.record(
            &s,
            &Record {
                value: &v,
                in_window: v["id"] != "base",
            },
        );
    }
    d.end(&s);
    d.section(&Opts {
        limit: 10,
        ..Opts::default()
    })
}

#[test]
fn cache_boundaries_restart_for_each_request_even_with_only_one_segment() {
    let mut context = Context::default();
    for weights in [[3, 0, 0], [0, 3, 0], [0, 0, 3], [0, 0, 0]] {
        context.add_segments(
            InputUsage {
                total: 9,
                read: 4,
                write: 3,
            },
            weights,
        );
    }
    assert_eq!(context.segments, [[4, 3, 2]; 4]);
}

#[test]
fn cache_boundaries_cross_retained_and_added_messages() {
    let report = segment_report();
    // The retained and new text still contribute to the original part totals.
    let text = report.tables[0]
        .rows
        .iter()
        .find(|r| r[0] == "text")
        .unwrap();
    assert_eq!(text[3], json!(8));
    assert_eq!(text[5], json!(8));
    let table = &report.tables[3];
    assert_eq!(
        table.columns,
        [
            "segment",
            "est_cache_read_tokens",
            "est_cache_write_tokens",
            "est_uncached_tokens"
        ]
    );
    assert_eq!(
        json!(table.rows),
        json!([
            ["system and tools", 2, 0, 0],
            ["retained messages", 3, 3, 0],
            ["tail messages", 0, 1, 1],
            ["unattributed", 0, 0, 7],
        ])
    );
}

/// Claude Code sends text content as one text block, and consecutive user records as
/// one message holding their blocks, up to `MAX_RUN` records; a reply ends a run.
#[test]
fn user_records_match_as_sent_alone_and_in_runs() {
    let role = json!("user");
    let text = |t: &str| json!({"type": "text", "text": t});
    let held =
        |f: &File, blocks: Vec<Value>| f.ids.contains_key(&hash_of(&role, &Value::Array(blocks)));
    let mut f = File::default();
    f.add_user(&role, &json!("a"));
    f.add_user(&role, &json!([text("b")]));
    assert!(held(&f, vec![text("a")]));
    assert!(held(&f, vec![text("a"), text("b")]));
    f.run = (Vec::new(), 0);
    f.add_user(&role, &json!([text("c")]));
    assert!(!held(&f, vec![text("a"), text("b"), text("c")]));
    for i in 1..=MAX_RUN {
        f.add_user(&role, &json!([text(&i.to_string())]));
    }
    let run: Vec<Value> = std::iter::once(text("c"))
        .chain((1..=MAX_RUN).map(|i| text(&i.to_string())))
        .collect();
    assert!(held(&f, run[..MAX_RUN].to_vec()));
    assert!(!held(&f, run), "a run longer than MAX_RUN is not matched");
}

/// Only a reply ends a run of user records: a user or assistant record without a
/// message object, and a record of another kind, leave it whole.
#[test]
fn only_a_reply_with_a_message_ends_a_run() {
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let user = |t: &str| {
        json!({"type": "user", "message": {"role": "user",
                                    "content": [{"type": "text", "text": t}]}})
    };
    let mut d = Context::default();
    d.begin(&s);
    for v in [
        user("a"),
        json!({"type": "user", "message": "a"}),
        json!({"type": "assistant", "message": null}),
        json!({"type": "api-request-other"}),
        user("b"),
    ] {
        d.record(
            &s,
            &Record {
                value: &v,
                in_window: true,
            },
        );
    }
    let blocks = json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]);
    assert!(d.cur.ids.contains_key(&hash_of(&json!("user"), &blocks)));
}

/// A user record whose content is neither text nor blocks, or whose role is not
/// `user`, ends a run: the records either side are not one message.
#[test]
fn a_record_of_another_shape_or_role_ends_a_run() {
    let user = json!("user");
    let text = |t: &str| json!({"type": "text", "text": t});
    let held =
        |f: &File, blocks: Vec<Value>| f.ids.contains_key(&hash_of(&user, &Value::Array(blocks)));
    for (role, content) in [(json!("user"), json!(7)), (json!("system"), json!("x"))] {
        let mut f = File::default();
        f.add_user(&user, &json!([text("a")]));
        f.add_user(&role, &content);
        f.add_user(&user, &json!([text("b")]));
        assert!(held(&f, vec![text("b")]), "{role} {content}");
        assert!(!held(&f, vec![text("a"), text("b")]), "{role} {content}");
    }
    assert_eq!(message_parts(&user, &json!(7)), [0; PARTS.len()]);
}

/// A request keeps its base's first `keep` messages, all of them when `keep` is
/// larger, then adds its tail, through any number of generations.
#[test]
fn each_message_follows_bases_through_several_generations() {
    let h = |c: char| format!("\"{}\"", c.to_string().repeat(64));
    let (a, b, c, d, e, g) = (h('a'), h('b'), h('c'), h('d'), h('e'), h('f'));
    let f = file_of(&[
        &format!(r#"{{"id":"r1","keep":0,"tail":[{a},{b},{c}],"shapeHash":"s"}}"#),
        &format!(r#"{{"id":"r2","base":"r1","keep":2,"tail":[{d}],"shapeHash":"s"}}"#),
        &format!(r#"{{"id":"r3","base":"r2","keep":9,"tail":[{e}],"shapeHash":"s"}}"#),
        &format!(r#"{{"id":"r4","base":"r3","keep":0,"tail":[{g}],"shapeHash":"s"}}"#),
        r#"{"id":"r5","base":"r3","keep":1,"tail":[],"shapeHash":"s"}"#,
    ]);
    assert_eq!(f.not_rebuilt, 0);
    assert_eq!(messages(&f, 0), [0, 1, 2]);
    assert_eq!(messages(&f, 1), [0, 1, 3]);
    assert_eq!(messages(&f, 2), [0, 1, 3, 4]);
    assert_eq!(messages(&f, 3), [5]);
    assert_eq!(messages(&f, 4), [0]);
    assert_eq!((1..5).map(|i| f.len(i)).collect::<Vec<_>>(), [3, 4, 1, 1]);
}

/// A request whose `base`, `keep` or `tail` is missing where needed or of the wrong
/// type is not rebuilt, rather than read as a request with fewer messages.
#[test]
fn a_request_with_a_malformed_field_is_not_rebuilt() {
    let f = file_of(&[
        r#"{"id":"r0","keep":0,"tail":[],"shapeHash":"s"}"#,
        r#"{"id":"r1","base":5,"keep":0,"tail":[],"shapeHash":"s"}"#,
        r#"{"id":"r2","base":"r0","keep":"0","tail":[],"shapeHash":"s"}"#,
        r#"{"id":"r3","base":"r0","keep":-1,"tail":[],"shapeHash":"s"}"#,
        r#"{"id":"r4","base":"r0","tail":[],"shapeHash":"s"}"#,
        r#"{"id":"r5","keep":0,"tail":"x","shapeHash":"s"}"#,
        r#"{"id":"r6","keep":0,"shapeHash":"s"}"#,
        r#"{"id":"r7","keep":0,"tail":[1],"shapeHash":"s"}"#,
        r#"{"id":"r8","base":null,"keep":0,"tail":[],"shapeHash":"s"}"#,
    ]);
    assert_eq!(f.not_rebuilt, 7);
    assert_eq!(f.requests.len(), 2, "r0, and r8 with a null base");
}

/// The digest Python's `hashlib.sha256(json.dumps(m, separators=(",", ":"),
/// ensure_ascii=False, sort_keys=True).encode())` gives for the fixture's first prompt.
#[test]
fn a_message_hashes_as_sorted_compact_json() {
    let m: Value =
        serde_json::from_str(r#"{"role":"user","content":"Find the sentinel-prompt file."}"#)
            .expect("valid JSON");
    assert_eq!(
        hash_of(&m["role"], &m["content"]),
        hex32("f90cf44c749421a11b1900b7762b044b9477e3bb6bf90ad40849adf1a2884654").expect("hex")
    );
}

#[test]
fn hex32_takes_only_64_hex_digits() {
    assert_eq!(hex32(&"0".repeat(63)), None);
    assert_eq!(hex32(&"g".repeat(64)), None);
    assert_eq!(hex32(&"aB".repeat(32)), Some([0xab; 32]));
}

#[test]
fn each_block_counts_in_one_part() {
    let m: Value = serde_json::from_str(
        r#"{"role":"user","content":[
                {"type":"text","text":"  <system-reminder>r</system-reminder>"},
                {"type":"text","text":"hi"},
                {"type":"tool_result","tool_use_id":"t","content":"x"},
                {"type":"redacted_thinking","data":"abc"},
                {"type":"document","source":{}}]}"#,
    )
    .expect("valid JSON");
    let p = message_parts(&m["role"], &m["content"]);
    assert_eq!(p[REMINDERS], 38);
    assert_eq!(p[TEXT], 2);
    assert_eq!(p[TOOL_RESULTS], 54);
    assert_eq!(p[THINKING], 3);
    assert_eq!(p[OTHER_BLOCKS], 31);
    assert_eq!(p.iter().sum::<u64>(), 38 + 2 + 54 + 3 + 31);
}

fn chain_records() -> Vec<Value> {
    let h = |c: char| c.to_string().repeat(64);
    let (h0, h1, h2, h3, h4, h5) = (h('0'), h('1'), h('2'), h('3'), h('4'), h('5'));
    let (miss1, miss2) = (h('d'), h('e'));
    let blob = |hash: &str, text: &str| {
        json!({"type":"api-request-blob","hash":hash,
               "message":{"role":"user","content":[{"type":"text","text":text}]}})
    };
    let req = |id: &str, base: Option<&str>, keep: usize, tail: Vec<String>| {
        let mut v = json!({"type":"api-request","id":id,"shapeHash":"s","keep":keep,"tail":tail});
        if let Some(b) = base {
            v["base"] = json!(b);
        }
        v
    };
    vec![
        json!({"type":"api-request-shape","shapeHash":"s","shape":{"system":[],
               "tools":[{"name":"mcp__srv\x07__a","input_schema":{}},
                        {"name":"mcp__srv?__b","input_schema":{}},
                        {"name":"mcp__other__c","input_schema":{}}]}}),
        blob(&h0, "aa"),
        blob(&h1, "bbb"),
        blob(&h2, "cccc"),
        blob(&h3, "ddddd"),
        blob(&h4, "eeeeee"),
        blob(&h5, "fffffff"),
        req("r0", None, 0, vec![h0.clone()]),
        req("r1", Some("r0"), 1, vec![h1.clone()]),
        req("r2", Some("r1"), 1, vec![h2.clone()]),
        req("r3", Some("r2"), 2, vec![h3]),
        req("r4", Some("r3"), 3, vec![h4]),
        req("r5", Some("r4"), 2, vec![h5]),
        req("r6", Some("r0"), 1, vec![h1.clone()]),
        req("r7", Some("r4"), 0, vec![miss1.clone()]),
        req("r8", Some("r7"), 1, vec![miss2]),
        req("r9", Some("r8"), 2, vec![h0.clone()]),
        req("r10", None, 0, vec![h0.clone()]),
        req("r11", Some("r10"), 1, vec![h1]),
        req("r12", Some("r11"), 2, vec![h2]),
        req("r13", None, 0, vec![miss1]),
        req("r14", Some("r13"), 1, vec![h0]),
        json!({"type":"assistant","requestRef":"r4","message":{"usage":{"input_tokens":100}}}),
        json!({"type":"assistant","requestRef":"r5","message":{"usage":{"input_tokens":50}}}),
    ]
}

fn chain_fixture() -> Context {
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Context::default();
    for v in &chain_records() {
        let in_window = !matches!(
            v["id"].as_str(),
            Some("r0" | "r1" | "r2" | "r10" | "r11" | "r13")
        );
        d.record(
            &s,
            &Record {
                value: v,
                in_window,
            },
        );
    }
    d
}

#[test]
fn memoised_chains_match_direct_walk_across_truncation_missing_and_servers() {
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = chain_fixture();
    let mut fresh_missing = HashSet::new();
    let mut cache = vec![None; d.cur.requests.len()];
    let mut expected_missing = HashSet::new();
    for i in 0..d.cur.requests.len() {
        if !d.cur.requests[i].in_window {
            continue;
        }
        let got = d.cur.request_parts(i, &mut cache, &mut fresh_missing);
        let mut direct_msgs = Vec::new();
        d.cur.each_message(i, |m| direct_msgs.push(m));
        let mut direct_parts = d.cur.shape_list[d.cur.requests[i].shape].parts;
        let mut direct_ok = true;
        for m in direct_msgs {
            match d.cur.messages[m as usize] {
                Some(p) => direct_parts = add_parts(direct_parts, p),
                None => {
                    direct_ok = false;
                    expected_missing.insert(m);
                }
            }
        }
        assert_eq!(
            got.map(|(p, _)| p),
            direct_ok.then_some(direct_parts),
            "req {i}"
        );
    }
    assert_eq!(fresh_missing, expected_missing);
    d.end(&s);
    assert_eq!((d.not_found, d.partly_rebuilt, d.measured.len()), (2, 4, 5));
    let section = d.section(&Opts {
        limit: 10,
        ..Opts::default()
    });
    assert_eq!(
        section.tables[1].rows.len(),
        2,
        "collapsed printed server name"
    );
}

#[test]
fn empty_prefix_and_missing_in_truncated_base_are_handled() {
    let h = |c: char| format!("\"{}\"", c.to_string().repeat(64));
    let (a, b, c) = (h('a'), h('b'), h('c'));
    let mut f = file_of(&[
        &format!(r#"{{"id":"r0","keep":0,"tail":[{a},{b}],"shapeHash":"s"}}"#),
        &format!(r#"{{"id":"r1","base":"r0","keep":1,"tail":[{c}],"shapeHash":"s"}}"#),
    ]);
    // Provide only message 2 (`c`); message 0 (`a`) is missing.
    f.messages[2] = Some([1; PARTS.len()]);
    let mut cache = vec![None; f.requests.len()];
    let mut missing = HashSet::new();
    assert!(f.request_parts(1, &mut cache, &mut missing).is_none());
    assert_eq!(missing.len(), 1);
    assert!(missing.contains(&0));
    // prefix_parts stops cleanly when `want` exceeds the root's messages.
    let mut extra_missing = HashSet::new();
    let (parts, ok) = f.prefix_parts(0, 5, &mut extra_missing);
    assert!(!ok);
    assert_eq!(parts, [0; PARTS.len()]);
    assert!(extra_missing.contains(&0));
    assert!(extra_missing.contains(&1));
}

#[test]
fn cache_guards_stop_at_zero_kept_and_populate_append_only_bases() {
    let h = |c: char| format!("\"{}\"", c.to_string().repeat(64));
    let (a, b, c) = (h('a'), h('b'), h('c'));
    let mut f = file_of(&[
        r#"{"id":"r0","keep":0,"tail":[],"shapeHash":"s"}"#,
        &format!(r#"{{"id":"r1","base":"r0","keep":0,"tail":[{a}],"shapeHash":"s"}}"#),
        &format!(r#"{{"id":"r2","base":"r1","keep":1,"tail":[{b}],"shapeHash":"s"}}"#),
        &format!(r#"{{"id":"r3","base":"r2","keep":2,"tail":[{c}],"shapeHash":"s"}}"#),
    ]);
    // Set `base` directly in case `add_request` omits it when `keep == 0`.
    f.requests[1].base = Some(0);
    for (idx, expect_base_0, expect_base_1, expect_base_2) in [
        (1, false, true, false),
        (2, false, true, true),
        (3, false, true, true),
    ] {
        let mut cache = vec![None; f.requests.len()];
        let mut missing = HashSet::new();
        let _ = f.request_parts(idx, &mut cache, &mut missing);
        assert_eq!(cache[0].is_some(), expect_base_0, "idx={idx} cache[0]");
        assert_eq!(cache[1].is_some(), expect_base_1, "idx={idx} cache[1]");
        assert_eq!(cache[2].is_some(), expect_base_2, "idx={idx} cache[2]");
    }
}
