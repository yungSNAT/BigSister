//! Contract tests for A3 (pricing expansion, request-level tiers, unpriced safety)
//! and A5 (`reformed-agent` OTLP/JSON interoperability).

use std::path::Path;
use std::process::Command;

use bigsister::prices::{Priced, Prices};
use serde_json::{Value, json};

const SINCE: &str = "2026-12-01T00:00:00Z";

fn run_bigsister(args: &[&str]) -> (i32, String, String) {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("home-a3-a5");
    std::fs::create_dir_all(&home).expect("home folder");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigsister"));
    cmd.args(args);
    for k in ["HOME", "USERPROFILE", "LOCALAPPDATA"] {
        cmd.env(k, &home);
    }
    for k in ["APPDATA", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"] {
        cmd.env_remove(k);
    }
    let out = cmd.output().expect("run bigsister");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a3_bundled_gemini_and_grok_tier_boundaries_and_unpriced_safety() {
    let prices = Prices::bundled();

    assert_eq!(
        prices.usd_per_mtok("gemini-4-neon", || Some(10_000)),
        Some(3.0)
    );
    assert_eq!(
        prices.usd_per_mtok("gemini-3.8-flash", || Some(10_000)),
        Some(0.75)
    );
    // Grok reaches its long rate one token before Gemini does.
    for (model, at_limit) in [("gemini-3.1-pro-preview", 2.0), ("grok-4.7", 4.0)] {
        assert_eq!(prices.usd_per_mtok(model, || Some(199_999)), Some(2.0));
        assert_eq!(prices.usd_per_mtok(model, || Some(200_000)), Some(at_limit));
        assert_eq!(prices.usd_per_mtok(model, || Some(200_001)), Some(4.0));
        assert_eq!(prices.usd_per_mtok(model, || None), None);
    }

    assert_eq!(
        prices.usd_per_mtok("unknown-synthetic-model", || Some(1_000)),
        None
    );
    let mut priced = Priced::default();
    priced.add(
        4_000,
        prices.usd_per_mtok("unknown-synthetic-model", || Some(1_000)),
    );
    assert_eq!(priced.unpriced_tokens(4_000), 1_000);
}

fn run_models_input_usd(dir: &Path, spans: Vec<Value>) -> f64 {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).expect("session dir");
    write_otlp_export(&dir.join("export.json"), spans);
    let (code, stdout, stderr) = run_bigsister(&[
        "models",
        "--otlp-root",
        dir.to_str().expect("utf8"),
        "--agent",
        "otlp",
        "--since",
        SINCE,
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let doc: Value = serde_json::from_str(&stdout).expect("json");
    doc["detectors"]["models"]["tables"][0]["rows"][0]["input_usd_est"]
        .as_f64()
        .expect("input_usd_est")
}

#[test]
fn a3_end_to_end_session_prices_requests_individually_not_cumulatively() {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    // Two 120k-input requests in ONE session (cumulative 240k > 200k): both stay at $2/MTok = $0.48.
    let two_120k = vec![
        otlp_span(
            "33333333333333333333333333333333",
            "0000000000000001",
            "gemini-3.1-pro-preview",
            120_000,
            0,
            10,
        ),
        otlp_span(
            "33333333333333333333333333333333",
            "0000000000000002",
            "gemini-3.1-pro-preview",
            120_000,
            0,
            10,
        ),
    ];
    let usd_two = run_models_input_usd(&tmp.join("a3-two-120k"), two_120k);
    assert!(
        (usd_two - 0.48).abs() < 1e-6,
        "expected $0.48, got {usd_two}"
    );

    // Single 250k-input request (> 200k): activates $4/MTok long-context tier = $1.00.
    let one_250k = vec![otlp_span(
        "44444444444444444444444444444444",
        "0000000000000003",
        "gemini-3.1-pro-preview",
        250_000,
        0,
        10,
    )];
    let usd_one = run_models_input_usd(&tmp.join("a3-one-250k"), one_250k);
    assert!(
        (usd_one - 1.00).abs() < 1e-6,
        "expected $1.00, got {usd_one}"
    );
}

fn otlp_span(
    trace_id: &str,
    span_id: &str,
    model: &str,
    input: u64,
    cache_read: u64,
    output: u64,
) -> Value {
    json!({
        "traceId": trace_id,
        "spanId": span_id,
        "name": "chat",
        "endTimeUnixNano": "1796500000000000000",
        "attributes": [
            {"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}},
            {"key": "gen_ai.provider.name", "value": {"stringValue": "anthropic"}},
            {"key": "gen_ai.conversation.id", "value": {"stringValue": "ra-session-01"}},
            {"key": "gen_ai.request.model", "value": {"stringValue": model}},
            {"key": "gen_ai.response.model", "value": {"stringValue": model}},
            {"key": "gen_ai.usage.input_tokens", "value": {"intValue": input.to_string()}},
            {"key": "gen_ai.usage.cache_read.input_tokens", "value": {"intValue": cache_read.to_string()}},
            {"key": "gen_ai.usage.output_tokens", "value": {"intValue": output.to_string()}}
        ]
    })
}

fn write_otlp_export(path: &Path, spans: Vec<Value>) {
    let payload = json!({
        "resourceSpans": [{
            "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "reformed-agent"}}]},
            "scopeSpans": [{"scope": {"name": "hermes-telemetry"}, "spans": spans}]
        }]
    });
    std::fs::write(path, serde_json::to_string(&payload).expect("json")).expect("write");
}

fn run_otlp_models_rows(dir: &Path) -> Vec<Value> {
    let (code, stdout, stderr) = run_bigsister(&[
        "models",
        "--otlp-root",
        dir.to_str().expect("utf8"),
        "--agent",
        "otlp",
        "--since",
        SINCE,
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let doc: Value = serde_json::from_str(&stdout).expect("json");
    doc["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("rows")
        .clone()
}

fn a5_fixture_spans() -> (Value, Value, Value) {
    let s1 = otlp_span(
        "11111111111111111111111111111111",
        "aaaaaaaaaaaaaaaa",
        "gemini-4-neon",
        1_500,
        500,
        200,
    );
    // Same spanId in a DIFFERENT traceId must count as a distinct observation (composite key).
    let s2 = otlp_span(
        "22222222222222222222222222222222",
        "aaaaaaaaaaaaaaaa",
        "gemini-4-neon",
        1_500,
        500,
        200,
    );
    let s_unpriced = otlp_span(
        "11111111111111111111111111111111",
        "bbbbbbbbbbbbbbbb",
        "unpriced-test-model",
        300,
        0,
        50,
    );
    (s1, s2, s_unpriced)
}

#[test]
fn a5_reformed_agent_otlp_interop_composite_dedup_and_unpriced() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a5-ra-otlp-interop");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("otlp dir");

    let (s1, s2, s_unpriced) = a5_fixture_spans();
    write_otlp_export(&dir.join("export-1.json"), vec![s1.clone(), s2, s_unpriced]);
    write_otlp_export(&dir.join("export-2.json"), vec![s1]);

    let rows = run_otlp_models_rows(&dir);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let g4 = rows
        .iter()
        .find(|r| r["model"] == "gemini-4-neon")
        .expect("g4");
    assert_eq!(
        (
            &g4["replies"],
            &g4["input_tokens"],
            &g4["cache_read_tokens"]
        ),
        (&json!(2), &json!(2_000), &json!(1_000))
    );
    // Its cache reads have no bundled cache price, so both replies are unpriced.
    assert_eq!(
        (&g4["output_tokens"], &g4["unpriced_replies"]),
        (&json!(400), &json!(2))
    );
    let unpriced = rows
        .iter()
        .find(|r| r["model"] == "unpriced-test-model")
        .expect("unpriced");
    assert_eq!(
        (&unpriced["replies"], &unpriced["unpriced_replies"]),
        (&json!(1), &json!(1))
    );
}
