//! Sub-TTL (< 5 min) cache-bust detection and divergence tests.

use serde_json::{Value, json};

use super::{find_row, reply as raw_reply, table_rows};

fn reply(ts: &str, id: &str, model: &str, write: u64, read: u64, content: &Value) -> String {
    raw_reply(ts, id, model, 10, write, read, content)
}

fn bust_rows(doc: &Value) -> &[Value] {
    table_rows(doc, "cache", "Sub-TTL cache busts (< 5 min)")
}

fn find_bust<'a>(rows: &'a [Value], scope: &str, cause: &str) -> &'a Value {
    find_row(rows, &[("scope", json!(scope)), ("cause", json!(cause))])
}

fn fixture_part_a() -> Vec<String> {
    let txt = json!([{"type": "text", "text": "SENTINEL-BUST-TEXT"}]);
    let exit_plan = json!([{"type": "tool_use", "id": "tu1", "name": "ExitPlanMode", "input": {}}]);
    vec![
        json!({"type": "api-request-shape", "timestamp": "2026-11-08T01:00:00Z", "shapeHash": "sh1"}).to_string(),
        json!({"type": "api-request", "timestamp": "2026-11-08T01:00:00Z", "shapeHash": "sh1"}).to_string(),
        json!({"type": "api-request", "timestamp": "2026-11-08T01:00:00Z", "shapeHash": "sh1", "keep": 0, "tail": ["a", "b"]}).to_string(),
        reply("2026-11-08T01:00:05Z", "m1", "claude-opus-5-5", 100_000, 0, &txt),
        reply("2026-11-08T01:00:06Z", "m1", "claude-opus-5-5", 100_000, 0, &exit_plan).replacen("u-m1", "u-m1b", 1),
        json!({"type": "assistant", "uuid": "u-m1c", "timestamp": "2026-11-08T01:00:06Z", "message": {"id": "m1", "model": "claude-opus-5-5"}}).to_string(),
        reply("2026-11-08T01:00:07Z", "m2", "claude-opus-5-5", 85_000, 20_000, &txt),
        json!({"type": "api-request-shape", "timestamp": "2026-11-08T01:00:30Z", "shapeHash": "sh2"}).to_string(),
        json!({"type": "attachment", "timestamp": "2026-11-08T01:00:31Z", "attachment": {"type": "deferred_tools_delta"}}).to_string(),
        reply("2026-11-08T01:00:35Z", "m3", "claude-opus-5-5", 60_000, 45_000, &txt),
    ]
}

fn fixture_part_b() -> Vec<String> {
    let txt = json!([{"type": "text", "text": "ok"}]);
    let rewind = reply(
        "2026-11-08T01:02:10Z",
        "m6",
        "claude-sonnet-5-5",
        40_000,
        10_000,
        &txt,
    )
    .replacen('{', r#"{"parentUuid":"u-m1b","#, 1);
    let mut v = vec![
        reply("2026-11-08T01:01:00Z", "m4", "claude-sonnet-5-5", 100_000, 5_000, &txt),
        json!({"type": "api-request", "timestamp": "2026-11-08T01:01:20Z", "shapeHash": "sh2", "keep": 1, "tail": ["c"]}).to_string(),
        json!({"type": "system", "subtype": "microcompact_boundary", "timestamp": "2026-11-08T01:01:21Z"}).to_string(),
        reply("2026-11-08T01:01:30Z", "m5", "claude-sonnet-5-5", 50_000, 55_000, &txt),
        rewind,
    ];
    v.extend(fixture_part_c(&txt));
    v
}

fn fixture_part_c(txt: &Value) -> Vec<String> {
    vec![
        json!({"type": "api-request-shape", "timestamp": "2026-11-08T01:02:15Z"}).to_string(),
        reply("2026-11-08T01:02:20Z", "m7", "claude-sonnet-5-5", 45_000, 5_000, txt),
        json!({"type": "system", "subtype": "compact_boundary", "timestamp": "2026-11-08T01:02:25Z"}).to_string(),
        reply("2026-11-08T01:02:30Z", "m8", "claude-sonnet-5-5", 30_000, 0, txt),
    ]
}

#[test]
fn sub_ttl_cache_busts_classify_causes_and_divergence() {
    let dir = super::temp_dir("cb", "causes");
    let mut lines = fixture_part_a();
    lines.extend(fixture_part_b());
    super::write_jsonl(&dir, "proj/s1.jsonl", &lines);
    let unpriced = vec![
        reply(
            "2026-11-08T02:00:00Z",
            "u1",
            "claude-custom-unpriced",
            100_000,
            0,
            &json!([]),
        ),
        reply(
            "2026-11-08T02:00:10Z",
            "u2",
            "claude-custom-unpriced",
            90_000,
            10_000,
            &json!([]),
        ),
        reply(
            "2026-11-08T02:00:20Z",
            "u3",
            "claude-custom-unpriced-2",
            90_000,
            10_000,
            &json!([]),
        ),
        reply(
            "2026-11-08T02:00:19.500Z",
            "u4",
            "claude-custom-unpriced-2",
            80_000,
            10_000,
            &json!([]),
        ),
    ];
    super::write_jsonl(&dir, "proj/subagents/agent-1.jsonl", &unpriced);

    let root = dir.to_str().expect("utf8");
    let doc = super::run_json("cache", &["--claude-root", root]);
    assert!(!doc.to_string().contains("SENTINEL-BUST-TEXT"));
    assert_causes(&doc);
    assert_pricing_and_unpriced(root, &unpriced);
}

fn assert_causes(doc: &Value) {
    let s = &doc["detectors"]["cache"]["summary"];
    assert_eq!(s["sub_ttl_busts"], 8);
    assert!(
        s["sub_ttl_bust_usd_share"].as_f64().unwrap()
            > s["sub_ttl_bust_token_share"].as_f64().unwrap()
    );
    let rows = bust_rows(doc);
    let tool = find_bust(rows, "main", "tool load / schema change");
    assert_eq!(
        (tool["busts"].clone(), tool["rebuilt_tokens"].clone()),
        (json!(2), json!(140_000))
    );
    assert!(tool["usd_to_token_ratio"].as_f64().unwrap() > 1.0);
    assert_eq!(
        find_bust(rows, "main", "model swap")["rebuilt_tokens"],
        100_000
    );
    assert_eq!(
        find_bust(rows, "main", "mid-history edit / rewind")["busts"],
        2
    );
    assert_eq!(
        find_bust(rows, "main", "proxy or prefix change")["busts"],
        1
    );
    let sub = find_bust(rows, "subagent", "proxy or prefix change");
    assert_eq!(
        (
            sub["unpriced_tokens"].clone(),
            sub["usd_to_token_ratio"].clone()
        ),
        (json!(90_000), Value::Null)
    );
}

fn assert_pricing_and_unpriced(root: &str, unpriced: &[String]) {
    let flat = super::run_json("cache", &["--claude-root", root, "--usd-per-mtok", "10"]);
    let sub = find_bust(bust_rows(&flat), "subagent", "proxy or prefix change");
    assert_eq!(sub["unpriced_tokens"], 0);
    assert!(sub["penalty_usd_est"].as_f64().unwrap() > 0.0);

    let udir = super::temp_dir("cb", "unpriced");
    super::write_jsonl(&udir, "proj/u.jsonl", unpriced);
    let udoc = super::run_json("cache", &["--claude-root", udir.to_str().unwrap()]);
    assert_eq!(
        udoc["detectors"]["cache"]["summary"]["sub_ttl_bust_usd_share"],
        Value::Null
    );
}

#[test]
fn unpriced_sessions_do_not_inflate_priced_divergence_ratio() {
    let priced_dir = super::temp_dir("cb", "ratio-priced");
    let mixed_dir = super::temp_dir("cb", "ratio-mixed");
    let mut lines = fixture_part_a();
    lines.extend(fixture_part_b());
    super::write_jsonl(&priced_dir, "proj/s1.jsonl", &lines);
    super::write_jsonl(&mixed_dir, "proj/s1.jsonl", &lines);
    let unpriced = vec![
        reply(
            "2026-11-08T02:00:00Z",
            "u1",
            "claude-custom-unpriced",
            500_000,
            0,
            &json!([]),
        ),
        reply(
            "2026-11-08T02:00:10Z",
            "u2",
            "claude-custom-unpriced",
            400_000,
            100_000,
            &json!([]),
        ),
    ];
    super::write_jsonl(&mixed_dir, "proj/subagents/agent-1.jsonl", &unpriced);

    let pure = super::run_json("cache", &["--claude-root", priced_dir.to_str().unwrap()]);
    let mixed = super::run_json("cache", &["--claude-root", mixed_dir.to_str().unwrap()]);
    let r_pure =
        find_bust(bust_rows(&pure), "main", "tool load / schema change")["usd_to_token_ratio"]
            .clone();
    let r_mixed =
        find_bust(bust_rows(&mixed), "main", "tool load / schema change")["usd_to_token_ratio"]
            .clone();
    assert_eq!(r_pure, r_mixed);
}

#[test]
fn extreme_price_file_scales_before_multiplying_and_marks_overflow_null() {
    let dir = super::temp_dir("cb", "extreme-price");
    let price_file = dir.join("prices.json");
    std::fs::write(
        &price_file,
        r#"{"claude-opus-5-5":{"input_cost_per_token":1e300}}"#,
    )
    .expect("write price file");
    let pf = price_file.to_str().unwrap();
    assert_finite_extreme_price(&dir, pf);
    assert_overflow_extreme_price(&dir, pf);
}

fn assert_finite_extreme_price(dir: &std::path::Path, price_file: &str) {
    let txt = json!([{"type": "text", "text": "ok"}]);
    let lines = vec![
        reply(
            "2026-11-08T01:00:00Z",
            "e1",
            "claude-opus-5-5",
            100_000,
            0,
            &txt,
        ),
        reply(
            "2026-11-08T01:00:10Z",
            "e2",
            "claude-opus-5-5",
            90_000,
            10_000,
            &txt,
        ),
    ];
    super::write_jsonl(dir, "finite/proj/s.jsonl", &lines);
    let doc = super::run_json(
        "cache",
        &[
            "--claude-root",
            dir.join("finite").to_str().unwrap(),
            "--prices",
            price_file,
        ],
    );
    let row = find_bust(bust_rows(&doc), "main", "proxy or prefix change");
    assert!(row["write_usd_est"].as_f64().unwrap() > 1e304);
    assert!(row["penalty_usd_est"].as_f64().unwrap() > 1e304);
    assert!(row["usd_to_token_ratio"].as_f64().unwrap() > 1.0);
    assert!(
        doc["detectors"]["cache"]["summary"]["sub_ttl_bust_penalty_usd_est"]
            .as_f64()
            .unwrap()
            > 1e304
    );
}

fn assert_overflow_extreme_price(dir: &std::path::Path, price_file: &str) {
    let txt = json!([{"type": "text", "text": "ok"}]);
    // 1e9 * 1e300 overflows f64 to +inf; 2e7 * 1e300 is finite (~2.5e307) but * 100.0 overflows.
    for (name, write, read) in [("inf", 900_000_000, 100_000_000), ("scale", 20_000_000, 0)] {
        let lines = vec![
            reply(
                "2026-11-08T01:00:00Z",
                "h1",
                "claude-opus-5-5",
                write + read,
                0,
                &txt,
            ),
            reply(
                "2026-11-08T01:00:10Z",
                "h2",
                "claude-opus-5-5",
                write,
                read,
                &txt,
            ),
        ];
        super::write_jsonl(dir, &format!("{name}/proj/s.jsonl"), &lines);
        let over = super::run_json(
            "cache",
            &[
                "--claude-root",
                dir.join(name).to_str().unwrap(),
                "--prices",
                price_file,
            ],
        );
        let row = find_bust(bust_rows(&over), "main", "proxy or prefix change");
        assert_eq!(row["write_usd_est"], Value::Null, "{name}");
        assert_eq!(row["penalty_usd_est"], Value::Null, "{name}");
        assert_eq!(
            over["detectors"]["cache"]["summary"]["sub_ttl_bust_penalty_usd_est"],
            Value::Null,
            "{name}"
        );
    }
}

#[test]
fn s_ctx_fixture_uses_shapehash_for_sub_ttl_bust_attribution() {
    let base: Vec<String> = include_str!("../fixtures/context/claude/proj-x/s-ctx.jsonl")
        .lines()
        .map(str::to_owned)
        .collect();
    let dir = super::temp_dir("cb", "s-ctx");
    let bust_reply = reply(
        "2026-11-08T01:05:15.000Z",
        "msg_3",
        "claude-opus-5-5",
        1000,
        210,
        &json!([{"type": "text", "text": "ok"}]),
    );

    // 1. Real s-ctx.jsonl (shapeHash = shape-1) followed by api-request-shape shape-2.
    let mut shape_case = base.clone();
    shape_case.push(
        json!({"type": "api-request-shape", "timestamp": "2026-11-08T01:05:10.000Z", "shapeHash": "shape-2", "shape": {"system": [], "tools": []}})
            .to_string(),
    );
    shape_case.push(bust_reply.clone());
    super::write_jsonl(&dir, "shape/proj-x/s.jsonl", &shape_case);

    // 2. s-ctx.jsonl with api-request-shape omitted (so api-request lines set shape-1) + api-request shape-2.
    let mut req_case: Vec<String> = base
        .into_iter()
        .filter(|l| !l.contains("\"api-request-shape\""))
        .collect();
    req_case.push(
        json!({"type": "api-request", "timestamp": "2026-11-08T01:05:10.000Z", "id": "req-5", "keep": 5, "tail": ["a"], "shapeHash": "shape-2"})
            .to_string(),
    );
    req_case.push(bust_reply);
    super::write_jsonl(&dir, "req/proj-x/s.jsonl", &req_case);

    for sub in ["shape", "req"] {
        let doc = super::run_json("cache", &["--claude-root", dir.join(sub).to_str().unwrap()]);
        let row = find_bust(bust_rows(&doc), "main", "tool load / schema change");
        assert_eq!(row["busts"], 1, "{sub}: {doc}");
        assert_eq!(row["rebuilt_tokens"], 1000, "{sub}: {doc}");
    }
}

fn reason_rows(doc: &Value) -> &[Value] {
    table_rows(doc, "cache", "Cache rebuild reasons")
}

fn find_reason<'a>(rows: &'a [Value], scope: &str, reason: &str) -> &'a Value {
    find_row(rows, &[("scope", json!(scope)), ("reason", json!(reason))])
}

fn reply_with_split(
    ts: &str,
    id: &str,
    model: &str,
    write: u64,
    read: u64,
    five: u64,
    hour: u64,
) -> String {
    json!({
        "type": "assistant",
        "uuid": format!("u-{id}"),
        "timestamp": ts,
        "message": {
            "model": model,
            "id": id,
            "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "usage": {
                "input_tokens": 10,
                "cache_creation_input_tokens": write,
                "cache_read_input_tokens": read,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": five,
                    "ephemeral_1h_input_tokens": hour
                }
            }
        }
    })
    .to_string()
}

fn reply_unsplit(ts: &str, id: &str, model: &str, write: u64, read: u64) -> String {
    json!({
        "type": "assistant",
        "uuid": format!("u-{id}"),
        "timestamp": ts,
        "message": {
            "model": model,
            "id": id,
            "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "usage": {
                "input_tokens": 10,
                "cache_creation_input_tokens": write,
                "cache_read_input_tokens": read
            }
        }
    })
    .to_string()
}

#[test]
fn cache_rebuild_reasons_distinguish_api_ttl_and_unknown_with_baseline() {
    let dir = super::temp_dir("cb", "miss-reasons");
    let session_a = vec![
        json!({"type": "attachment", "timestamp": "2026-11-08T01:00:00Z", "attachment": {"type": "prompt_snapshot", "systemPrompt": ["sys-v1"]}}).to_string(),
        reply_with_split("2026-11-08T01:00:05Z", "a1", "claude-opus-5-5", 100_000, 0, 100_000, 0),
        reply_with_split("2026-11-08T01:00:30Z", "a2", "claude-opus-5-5", 2_000, 100_000, 2_000, 0),
        reply_with_split("2026-11-08T01:01:00Z", "a3", "claude-opus-5-5", 2_000, 102_000, 2_000, 0),
        json!({"type": "attachment", "timestamp": "2026-11-08T01:01:20Z", "attachment": {"type": "prompt_snapshot", "systemPrompt": ["sys-v2"]}}).to_string(),
        reply_with_split("2026-11-08T01:01:30Z", "a4", "claude-opus-5-5", 90_000, 14_000, 90_000, 0),
        reply_with_split("2026-11-08T01:11:30Z", "a5", "claude-opus-5-5", 20_000, 84_000, 20_000, 0),
        reply_with_split("2026-11-08T01:12:00Z", "a6", "claude-opus-5-5", 1_000, 104_000, 0, 1_000),
        reply_with_split("2026-11-08T01:37:00Z", "a7", "claude-opus-5-5", 105_000, 0, 0, 105_000),
        reply_with_split("2026-11-08T02:42:00Z", "a8", "claude-opus-5-5", 105_000, 0, 0, 105_000),
        reply_with_split("2026-11-08T02:42:30Z", "a9", "claude-sonnet-5-5", 105_000, 0, 105_000, 0),
    ];
    let session_b = vec![
        reply_unsplit("2026-11-08T03:00:00Z", "b1", "claude-opus-5-5", 200_000, 0),
        reply_unsplit("2026-11-08T03:00:30Z", "b2", "claude-opus-5-5", 0, 200_000),
        reply_unsplit(
            "2026-11-08T03:10:30Z",
            "b3",
            "claude-opus-5-5",
            190_000,
            10_000,
        ),
    ];
    super::write_jsonl(&dir, "proj/s-a.jsonl", &session_a);
    super::write_jsonl(&dir, "proj/s-b.jsonl", &session_b);

    let doc = super::run_json("cache", &["--claude-root", dir.to_str().unwrap()]);
    assert_miss_reason_summary_and_rows(&doc);
}

fn assert_miss_reason_summary_and_rows(doc: &Value) {
    let s = &doc["detectors"]["cache"]["summary"];
    // Window warm reads: [100_000, 102_000, 104_000, 200_000] -> nearest-rank median = 102_000.
    assert_eq!(s["median_prior_cache_read_tokens"], 102_000);
    assert_eq!(s["api_driven_rebuilds"], 2);
    assert_eq!(s["ttl_5m_expiry_rebuilds"], 1);
    assert_eq!(s["ttl_1h_expiry_rebuilds"], 1);
    assert_eq!(s["unknown_rebuilds"], 2);
    assert_eq!(s["abnormal_rebuilds"], 5);

    let rows = reason_rows(doc);
    let check = |reason: &str, count: u64, abnormal: u64| {
        let row = find_reason(rows, "main", reason);
        assert_eq!(
            (row["rebuilds"].clone(), row["abnormal_rebuilds"].clone()),
            (json!(count), json!(abnormal)),
            "{reason}"
        );
        row
    };
    assert_eq!(
        check("system / prompt / tools change", 1, 1)["median_baseline_tokens"],
        100_000
    );
    check("5m ttl expiry (> 5m to 60m)", 1, 0);
    check("ttl expiry (> 60m)", 1, 1);
    check("unknown (within ttl)", 1, 1);
    assert_eq!(check("unknown", 1, 1)["median_baseline_tokens"], 200_000);
    check("model change", 1, 1);
}

#[test]
fn cache_rebuild_reasons_respect_usd_override_and_unsplit_reset_after_5m() {
    let dir = super::temp_dir("cb", "unsplit-reset");
    let lines = vec![
        // Starts with a 5m split, then writes without a split -> loses 5m certainty.
        reply_with_split("2026-11-08T04:00:00Z", "r1", "claude-unpriced-z", 50_000, 0, 50_000, 0),
        reply_unsplit("2026-11-08T04:01:00Z", "r2", "claude-unpriced-z", 10_000, 50_000),
        // 10m later: TTL split was lost by r2's unsplit write -> explicit unknown.
        reply_unsplit("2026-11-08T04:11:00Z", "r3", "claude-unpriced-z", 60_000, 0),
        // Hashless api-request-shape mutation triggers system / prompt / tools change.
        json!({"type": "api-request-shape", "timestamp": "2026-11-08T04:11:10Z", "shape": {"system": ["a"], "tools": []}}).to_string(),
        reply_unsplit("2026-11-08T04:11:20Z", "r4", "claude-unpriced-z", 0, 60_000),
        json!({"type": "api-request-shape", "timestamp": "2026-11-08T04:11:30Z", "shape": {"system": ["b"], "tools": []}}).to_string(),
        reply_unsplit("2026-11-08T04:11:40Z", "r5", "claude-unpriced-z", 55_000, 5_000),
    ];
    super::write_jsonl(&dir, "proj/s-r.jsonl", &lines);
    let root = dir.to_str().unwrap();

    let doc = super::run_json("cache", &["--claude-root", root]);
    let rows = reason_rows(&doc);
    assert_eq!(
        find_reason(rows, "main", "unknown")["unpriced_tokens"],
        60_000
    );
    assert_eq!(
        find_reason(rows, "main", "system / prompt / tools change")["rebuilds"],
        1
    );

    let rated = super::run_json("cache", &["--claude-root", root, "--usd-per-mtok", "10"]);
    let unk = find_reason(reason_rows(&rated), "main", "unknown");
    assert_eq!(unk["unpriced_tokens"], 0);
    assert!(unk["penalty_usd_est"].as_f64().unwrap() > 0.0);
}

#[test]
fn skipped_reply_clears_5m_ttl_certainty_and_keeps_post_skip_read_out_of_baseline() {
    let dir = super::temp_dir("cb", "skip-clears-ttl");
    let m = "claude-opus-5-5";
    let bad = r#"{"type":"assistant","uuid":"u-s-bad","timestamp":"2026-11-08T05:01:00Z","message":{"model":"claude-opus-5-5","id":"s-bad","role":"assistant","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":10,"cache_creation_input_tokens":"bad","cache_read_input_tokens":0}}}"#.to_owned();
    let lines = vec![
        reply_with_split("2026-11-08T05:00:00Z", "s1", m, 100_000, 0, 100_000, 0),
        reply_with_split("2026-11-08T05:00:30Z", "s2", m, 2_000, 100_000, 2_000, 0),
        bad,
        reply_with_split("2026-11-08T05:01:30Z", "s4", m, 0, 20_000, 0, 0),
        reply_with_split("2026-11-08T05:11:30Z", "s5", m, 20_000, 0, 20_000, 0),
    ];
    super::write_jsonl(&dir, "proj/s-skip.jsonl", &lines);

    let doc = super::run_json("cache", &["--claude-root", dir.to_str().unwrap()]);
    let s = &doc["detectors"]["cache"]["summary"];
    assert_eq!(s["replies_skipped"], 1);
    assert_eq!(s["median_prior_cache_read_tokens"], 100_000);
    assert_eq!(s["ttl_5m_expiry_rebuilds"], 0);
    assert_eq!(s["unknown_rebuilds"], 1);
    let unk = find_reason(reason_rows(&doc), "main", "unknown");
    assert_eq!(
        (
            unk["rebuilds"].clone(),
            unk["median_baseline_tokens"].clone(),
            unk["abnormal_rebuilds"].clone(),
        ),
        (json!(1), json!(100_000), json!(1))
    );
}
