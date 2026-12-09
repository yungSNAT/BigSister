use super::*;
use serde_json::json;

fn sum_input(out: &[String], session: &str) -> u64 {
    out.iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["sessionId"] == session)
        .map(|v| v["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0))
        .sum()
}

#[test]
fn order_independent_reconciliation_call_turn_link_and_disjoint_ids() {
    let lines = [
        // Unidentified line 0 vs explicit callId "copilot-cli-0" must not collide.
        r#"{"sessionId":"idtest","usage":{"inputTokens":12}}"#,
        r#"{"sessionId":"idtest","callId":"copilot-cli-0","usage":{"inputTokens":18}}"#,
        // Call-to-turn association across per-call (no turnId) + cumulative (with turnId).
        r#"{"sessionId":"ct","callId":"c1","usage":{"inputTokens":100}}"#,
        r#"{"sessionId":"ct","callId":"c1","turnId":"t1","totalUsage":{"inputTokens":100}}"#,
        // Cumulative BEFORE per-call in s1: 300 cum + (100 + 200) = 300.
        r#"{"sessionId":"s1","timestamp":"2026-12-05T00:00:01Z","model":"gpt-5","cumulativeUsage":{"inputTokens":300,"outputTokens":0}}"#,
        r#"{"callId":"c1","sessionId":"s1","usage":{"inputTokens":100,"outputTokens":0}}"#,
        r#"{"callId":"c2","sessionId":"s1","usage":{"inputTokens":200,"outputTokens":0}}"#,
        // Turn + session overlap in s2: 100 + turn(150) + session(200) = 200.
        r#"{"callId":"tc1","sessionId":"s2","turnId":"t1","usage":{"inputTokens":100}}"#,
        r#"{"sessionId":"s2","turnId":"t1","totalUsage":{"inputTokens":150}}"#,
        r#"{"sessionId":"s2","cumulativeUsage":{"inputTokens":200}}"#,
        // Non-monotonic 1k -> 5k -> 3k = 5000.
        r#"{"callId":"r1","sessionId":"s3","cumulativeUsage":{"inputTokens":1000}}"#,
        r#"{"callId":"r1","sessionId":"s3","cumulativeUsage":{"inputTokens":5000}}"#,
        r#"{"callId":"r1","sessionId":"s3","cumulativeUsage":{"inputTokens":3000}}"#,
        "bad-json",
        "",
    ];
    let mut c = CopilotCli::default();
    for l in lines {
        c.index(l);
    }
    let mut out = Vec::new();
    let bad: u64 = lines.iter().map(|l| c.read(l, &mut out)).sum();
    assert_eq!(bad, 1);
    assert_eq!(sum_input(&out, "idtest"), 30);
    assert_eq!(sum_input(&out, "ct"), 100);
    assert_eq!(sum_input(&out, "s1"), 300);
    assert_eq!(sum_input(&out, "s2"), 200);
    assert_eq!(sum_input(&out, "s3"), 5000);
}

#[test]
fn explicit_zero_cumulative_and_overflow_reconciliation_stay_exact() {
    let lines = [
        r#"{"sessionId":"z","cumulativeUsage":{"inputTokens":0,"outputTokens":0}}"#,
        r#"{"callId":"dup","usage":{"inputTokens":10}}"#,
        r#"{"callId":"dup","turnId":"t9","status":"finished"}"#,
        r#"{"data":{"usage":{"inputTokens":15}}}"#,
        r#"{"usage":{}}"#,
    ];
    let mut c = CopilotCli::default();
    for l in lines {
        c.index(l);
    }
    let mut out = Vec::new();
    for l in lines {
        assert_eq!(c.read(l, &mut out), 0);
    }
    let z = out
        .iter()
        .find(|s| s.contains("\"sessionId\":\"z\""))
        .expect("zero record");
    let zv: Value = serde_json::from_str(z).expect("json");
    assert_eq!(zv["message"]["usage"]["input_tokens"], json!(0));
    assert_eq!(sum_input(&out, "copilot-cli-session"), 25);

    // Key-cap overflow: c1(5) + c2(6) + session_cum(11) must equal 11 (not 17),
    // and overflowed turn/session cumulative buckets still emit cleanly.
    let mut capped = CopilotCli::with_max_keys(1);
    let cap_lines = [
        r#"{"sessionId":"a","callId":"c1","turnId":"t1","usage":{"inputTokens":5}}"#,
        r#"{"sessionId":"a","callId":"c2","turnId":"t1","usage":{"inputTokens":6}}"#,
        r#"{"sessionId":"a","callId":"c3","toolCalls":[{"name":"Read"}]}"#,
        r#"{"sessionId":"a","cumulativeUsage":{"inputTokens":11}}"#,
        r#"{"sessionId":"a","turnId":"t1","totalUsage":{"inputTokens":11}}"#,
        r#"{"sessionId":"b","turnId":"t2","totalUsage":{"inputTokens":20}}"#,
        r#"{"sessionId":"b","cumulativeUsage":{"inputTokens":25}}"#,
    ];
    for l in cap_lines {
        capped.index(l);
    }
    let mut cap_out = Vec::new();
    for l in cap_lines {
        assert_eq!(capped.read(l, &mut cap_out), 0);
    }
    assert_eq!(sum_input(&cap_out, "a"), 11);
    assert_eq!(sum_input(&cap_out, "b"), 45);
}
