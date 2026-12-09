//! Contract tests for A3 (pricing expansion, request-level tiers, unpriced safety
//! and offline drift detection) and A5 (`reformed-agent` OTLP/JSON interoperability).

use std::path::Path;
use std::process::Command;

use bigsister::prices::{Priced, Prices};
use serde_json::{Value, json};

const SINCE: &str = "2026-12-01T00:00:00Z";

fn run_bigsister(args: &[&str]) -> (i32, String, String) {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("home-a3-a5");
    std::fs::create_dir_all(&home).expect("home folder");
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", &home)
        .env_remove("APPDATA")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("run bigsister");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a3_bundled_gemini_and_grok_request_level_tiers_and_unpriced_safety() {
    let prices = Prices::bundled();

    // Bundled Gemini 3/4 and Grok 4 flat & tiered models resolve accurately.
    assert_eq!(
        prices.usd_per_mtok("gemini-4-neon", || Some(10_000)),
        Some(3.0)
    );
    assert_eq!(
        prices.usd_per_mtok("gemini-3.8-flash", || Some(10_000)),
        Some(0.75)
    );
    assert_eq!(prices.usd_per_mtok("grok-4.7", || Some(120_000)), Some(2.0));
    assert_eq!(prices.usd_per_mtok("grok-4.7", || Some(250_000)), Some(4.0));

    // Request-level tiering: two 120k requests in one session stay at base tier ($2/MTok)
    // even though their session sum (240k) exceeds 200k; a single 250k request hits $4/MTok.
    let req1 = prices.usd_per_mtok("gemini-3.1-pro-preview", || Some(120_000));
    let req2 = prices.usd_per_mtok("gemini-3.1-pro-preview", || Some(120_000));
    let req3 = prices.usd_per_mtok("gemini-3.1-pro-preview", || Some(250_000));
    assert_eq!(req1, Some(2.0));
    assert_eq!(req2, Some(2.0));
    assert_eq!(req3, Some(4.0));

    // Tiered model with unknown prompt size stays unpriced rather than guessing base tier.
    assert_eq!(prices.usd_per_mtok("gemini-3.1-pro-preview", || None), None);

    // Unknown model stays unpriced and accounts tokens under unpriced_tokens, never $0.00 priced.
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

fn otlp_export(spans: Vec<Value>) -> Value {
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    {"key": "service.name", "value": {"stringValue": "reformed-agent"}}
                ]
            },
            "scopeSpans": [{
                "scope": {"name": "hermes-telemetry"},
                "spans": spans
            }]
        }]
    })
}

#[test]
fn a5_reformed_agent_otlp_interop_dedup_and_unpriced_model_reporting() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a5-ra-otlp-interop");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("otlp dir");

    let span_known = otlp_span(
        "11111111111111111111111111111111",
        "aaaaaaaaaaaaaaaa",
        "gemini-4-neon",
        1_500,
        500,
        200,
    );
    let span_unknown = otlp_span(
        "11111111111111111111111111111111",
        "bbbbbbbbbbbbbbbb",
        "unpriced-test-model",
        300,
        0,
        50,
    );

    // Export 1 contains both spans; Export 2 re-emits span_known with identical (traceId, spanId).
    std::fs::write(
        dir.join("export-1.json"),
        serde_json::to_string(&otlp_export(vec![span_known.clone(), span_unknown])).expect("json"),
    )
    .expect("write export-1");
    std::fs::write(
        dir.join("export-2.json"),
        serde_json::to_string(&otlp_export(vec![span_known])).expect("json"),
    )
    .expect("write export-2");

    let (code, stdout, stderr) = run_bigsister(&[
        "models",
        "--otlp-root",
        dir.to_str().expect("utf8 path"),
        "--agent",
        "otlp",
        "--since",
        SINCE,
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let doc: Value = serde_json::from_str(&stdout).expect("valid JSON");
    let rows = doc["detectors"]["models"]["tables"][0]["rows"]
        .as_array()
        .expect("rows");
    assert_eq!(rows.len(), 2, "{rows:?}");

    let g4 = rows
        .iter()
        .find(|r| r["model"] == "gemini-4-neon")
        .expect("gemini-4-neon row");
    assert_eq!(
        g4["replies"],
        json!(1),
        "duplicate (traceId, spanId) must be deduplicated"
    );
    assert_eq!(g4["input_tokens"], json!(1_000));
    assert_eq!(g4["cache_read_tokens"], json!(500));
    assert_eq!(g4["output_tokens"], json!(200));
    assert_eq!(g4["unpriced_replies"], json!(0));

    let unpriced = rows
        .iter()
        .find(|r| r["model"] == "unpriced-test-model")
        .expect("unpriced row");
    assert_eq!(unpriced["replies"], json!(1));
    assert_eq!(unpriced["unpriced_replies"], json!(1));
}
