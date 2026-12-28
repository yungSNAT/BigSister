use jiff::Timestamp;

use crate::detectors::codex_usage::TimestampProvenance;
use crate::prices::Prices;

fn ts(s: &str) -> Timestamp {
    s.parse().expect("valid RFC 3339 timestamp")
}

fn sample_prices() -> Prices {
    let json = r#"{
        "legacy-flat": {
            "input_cost_per_token": 2e-6,
            "input_cost_per_token_above_100k_tokens": 4e-6
        },
        "dated-model": {
            "effective_schedules": [
                {
                    "effective_from": "2026-06-01T00:00:00Z",
                    "input_cost_per_token": 3e-6,
                    "input_cost_per_token_above_272k_tokens": 6e-6
                },
                {
                    "effective_from": "2026-01-01T00:00:00Z",
                    "input_cost_per_token": 5e-6,
                    "input_cost_per_token_above_100k_tokens": 10e-6,
                    "extra_ignored": true
                }
            ]
        },
        "dated-with-fallback": {
            "input_cost_per_token": 1.5e-6,
            "effective_schedules": [
                {
                    "effective_from": "2026-03-01T00:00:00Z",
                    "input_cost_per_token": 2.5e-6
                }
            ]
        }
    }"#;
    Prices::from_file(json, "test.json").expect("valid dated prices")
}

#[test]
fn legacy_flat_prices_remain_compatible() {
    let prices = sample_prices();
    assert_eq!(
        prices.usd_per_mtok_at("legacy-flat", None, TimestampProvenance::Unknown, || Some(
            50_000
        )),
        Some(2.0)
    );
    assert_eq!(
        prices.usd_per_mtok_at("legacy-flat", None, TimestampProvenance::Unknown, || Some(
            100_000
        )),
        Some(2.0)
    );
    assert_eq!(
        prices.usd_per_mtok_at("legacy-flat", None, TimestampProvenance::Unknown, || Some(
            100_001
        )),
        Some(4.0)
    );
    assert_eq!(
        prices.usd_per_mtok_at("legacy-flat", None, TimestampProvenance::Unknown, || None),
        None
    );
}

#[test]
fn bundled_argon_rates_change_at_the_december_boundary() {
    let prices = Prices::bundled();
    let model = "gemini-4-argon";
    let rates = |at, source| {
        (
            prices.usd_per_mtok_at(model, at, source, || None),
            prices.output_usd_per_mtok_at(model, at, source, None),
        )
    };
    let event = |time| rates(Some(ts(time)), TimestampProvenance::Event);
    assert_eq!(rates(None, TimestampProvenance::Event), (None, None));
    assert_eq!(event("2026-10-12T23:59:59Z"), (None, None));
    assert_eq!(event("2026-10-13T00:00:00Z"), (Some(2.0), Some(10.0)));
    assert_eq!(event("2026-11-30T23:59:59Z"), (Some(2.0), Some(10.0)));
    assert_eq!(event("2026-12-01T00:00:00Z"), (Some(4.0), Some(20.0)));
    assert_eq!(
        rates(
            Some(ts("2026-12-01T00:00:00Z")),
            TimestampProvenance::FileMtime
        ),
        (None, None)
    );
}

#[test]
fn dated_schedule_boundaries_offsets_and_tiers() {
    let prices = sample_prices();
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-model",
            Some(ts("2025-12-31T23:59:59Z")),
            TimestampProvenance::Event,
            || Some(50_000),
        ),
        None
    );
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-model",
            Some(ts("2026-05-31T23:59:59Z")),
            TimestampProvenance::Event,
            || Some(150_000),
        ),
        Some(10.0)
    );
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-model",
            Some(ts("2026-06-01T00:00:00Z")),
            TimestampProvenance::Event,
            || Some(272_000),
        ),
        Some(3.0)
    );
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-model",
            Some(ts("2026-06-01T02:00:00+02:00")),
            TimestampProvenance::StreamPrevious,
            || Some(272_000),
        ),
        Some(3.0)
    );
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-model",
            Some(ts("2026-07-01T00:00:00Z")),
            TimestampProvenance::SessionStart,
            || Some(272_001),
        ),
        Some(6.0)
    );
}

#[test]
fn dated_schedule_provenance_gating() {
    let prices = sample_prices();
    for prov in [TimestampProvenance::FileMtime, TimestampProvenance::Unknown] {
        assert_eq!(
            prices.usd_per_mtok_at(
                "dated-model",
                Some(ts("2026-07-01T00:00:00Z")),
                prov,
                || { Some(10_000) }
            ),
            None
        );
        assert_eq!(
            prices.usd_per_mtok_at(
                "dated-with-fallback",
                Some(ts("2026-07-01T00:00:00Z")),
                prov,
                || Some(10_000),
            ),
            None
        );
    }
    assert_eq!(
        prices.usd_per_mtok_at("dated-model", None, TimestampProvenance::Event, || Some(
            10_000
        )),
        None
    );
}

#[test]
fn dated_with_fallback_contract() {
    let prices = sample_prices();
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-with-fallback",
            Some(ts("2026-03-01T00:00:00Z")),
            TimestampProvenance::Event,
            || Some(10_000),
        ),
        Some(2.5)
    );
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-with-fallback",
            Some(ts("2026-02-28T23:59:59Z")),
            TimestampProvenance::Event,
            || Some(10_000),
        ),
        None
    );
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-with-fallback",
            None,
            TimestampProvenance::Event,
            || { Some(10_000) }
        ),
        None
    );
    assert_eq!(prices.usd_per_mtok("dated-model", || Some(10_000)), None);
    assert_eq!(prices.base_usd_per_mtok("dated-model"), None);
    assert_eq!(
        prices.usd_per_mtok("dated-with-fallback", || Some(10_000)),
        Some(1.5)
    );
    assert_eq!(prices.base_usd_per_mtok("dated-with-fallback"), Some(1.5));
}

#[test]
fn rejects_strict_rfc3339_and_nested_duplicate_keys() {
    for bad in [
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00+02", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00Z", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z[UTC]", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01 00:00:00Z", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00.Z", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-02-30T00:00:00Z", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-6, "metadata": {"x": 1, "x": 2}}]}}"#,
    ] {
        assert!(
            Prices::from_file(bad, "bad.json").is_err(),
            "expected error for {bad}"
        );
    }
    let valid_frac = r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00.250Z", "input_cost_per_token": 1e-6}]}}"#;
    assert!(Prices::from_file(valid_frac, "ok.json").is_ok());
}

#[test]
fn rejects_non_object_elements_and_invalid_dated_numbers() {
    for elem in ["true", "-1", "1", "1.5", "\"x\"", "null", "[]"] {
        let bad = format!(r#"{{"m": {{"effective_schedules": [{elem}]}}}}"#);
        assert!(
            Prices::from_file(&bad, "bad.json").is_err(),
            "expected error for non-object element {elem}"
        );
    }
    for bad_num in ["-1", "1e400", "1e-320", "\"NaN\"", "\"Infinity\"", "null"] {
        let bad = format!(
            r#"{{"m": {{"effective_schedules": [{{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": {bad_num}}}]}}}}"#
        );
        assert!(
            Prices::from_file(&bad, "bad.json").is_err(),
            "expected error for bad price {bad_num}"
        );
    }
}

#[test]
fn rejects_malformed_duplicate_and_empty_effective_schedules() {
    for bad in [
        r#"{"m": {"effective_schedules": {}}}"#,
        r#"{"m": {"effective_schedules": []}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": 123, "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-6}, {"effective_from": "2026-01-01T02:00:00+02:00", "input_cost_per_token": 2e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token_above_bad_tokens": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token_above_100k_tokens": 1e-6}]}}"#,
    ] {
        assert!(
            Prices::from_file(bad, "bad.json").is_err(),
            "expected error for {bad}"
        );
    }
}

#[derive(Default)]
struct PriceSpy(Vec<(crate::scan::Agent, Option<f64>)>);

impl crate::scan::Detector for PriceSpy {
    fn agents(&self) -> &'static [crate::scan::Agent] {
        &[crate::scan::Agent::Claude, crate::scan::Agent::Codex]
    }
    fn wants(&self, _: &crate::scan::Session, _: &str) -> bool {
        false
    }
    fn record(&mut self, _: &crate::scan::Session, _: &crate::scan::Record<'_>) {}
    fn read_by(&mut self, s: &crate::scan::Session, usd: Option<f64>, _: bool) {
        self.0.push((s.agent, usd));
    }
    fn section(&self, _: &crate::report::Opts) -> crate::report::Section {
        crate::report::Section::default()
    }
}

#[test]
fn scan_uses_effective_date_schedules_for_claude_and_codex() {
    use crate::scan::{Agent, Detector, scan_range_dyn};

    let dir = std::env::temp_dir().join(format!("bs-eff-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (claude_dir, codex_dir) = (dir.join("claude"), dir.join("codex"));
    std::fs::create_dir_all(&claude_dir).expect("claude dir");
    std::fs::create_dir_all(&codex_dir).expect("codex dir");
    std::fs::write(
        claude_dir.join("s.jsonl"),
        concat!(
            "{\"type\":\"assistant\",\"uuid\":\"u1\",\"timestamp\":\"2026-02-01T00:00:00Z\",\"message\":{\"model\":\"dated-model\",\"id\":\"m1\",\"usage\":{\"input_tokens\":1000},\"content\":[{\"type\":\"text\",\"text\":\"a\"}]}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"u2\",\"message\":{\"model\":\"dated-model\",\"id\":\"m2\",\"usage\":{\"input_tokens\":1000},\"content\":[{\"type\":\"text\",\"text\":\"b\"}]}}\n"
        ),
    )
    .expect("claude");
    std::fs::write(
        codex_dir.join("rollout-1.jsonl"),
        concat!(
            "{\"timestamp\":\"2026-06-15T00:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"dated-model\"}}\n",
            "{\"timestamp\":\"2026-06-15T00:00:03Z\",\"type\":\"token_usage_record\",\"payload\":{\"usage\":{\"input_tokens\":1000}}}\n"
        ),
    )
    .expect("codex");
    let prices = sample_prices();
    let mut spy = PriceSpy::default();
    let mut dets: [&mut dyn Detector; 1] = [&mut spy];
    scan_range_dyn(
        &[(Agent::Claude, claude_dir), (Agent::Codex, codex_dir)],
        Some(ts("2026-01-01T00:00:00Z")),
        None,
        &prices,
        &mut dets,
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(spy.0.contains(&(Agent::Claude, Some(5.0))), "{:?}", spy.0);
    assert!(spy.0.contains(&(Agent::Claude, None)), "{:?}", spy.0);
    assert!(spy.0.contains(&(Agent::Codex, Some(3.0))), "{:?}", spy.0);
}

#[test]
fn codex_turn_boundary_uses_previous_turn_timestamp_not_incoming() {
    use crate::scan::{Agent, Detector, scan_range_dyn};

    let prices = Prices::from_file(
        r#"{"dated-flat":{"effective_schedules":[{"effective_from":"2026-01-01T00:00:00Z","input_cost_per_token":5e-6},{"effective_from":"2026-06-01T00:00:00Z","input_cost_per_token":3e-6}]}}"#,
        "flat.json",
    )
    .expect("valid flat schedules");
    let dir = std::env::temp_dir().join(format!("bs-eff-turn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cases = [
        (
            "c1",
            "{\"timestamp\":\"2026-02-01T00:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"dated-flat\"}}\n{\"timestamp\":\"2026-06-15T00:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"dated-flat\"}}\n",
            vec![
                (Agent::Codex, None),
                (Agent::Codex, Some(5.0)),
                (Agent::Codex, Some(3.0)),
            ],
        ),
        (
            "c2",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"dated-flat\"}}\n{\"timestamp\":\"2026-06-15T00:00:00Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"dated-flat\"}}\n",
            vec![
                (Agent::Codex, None),
                (Agent::Codex, None),
                (Agent::Codex, Some(3.0)),
            ],
        ),
    ];
    for (name, body, expected) in cases {
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).expect("dir");
        std::fs::write(sub.join("r.jsonl"), body).expect("write");
        let mut spy = PriceSpy::default();
        let mut dets: [&mut dyn Detector; 1] = [&mut spy];
        scan_range_dyn(
            &[(Agent::Codex, sub)],
            Some(ts("2026-01-01T00:00:00Z")),
            None,
            &prices,
            &mut dets,
        );
        assert_eq!(spy.0, expected, "case {name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

const DATED_OUT_JSON: &str = r#"{
    "flat": {
        "input_cost_per_token": 1e-6,
        "output_cost_per_token": 4e-6,
        "output_cost_per_token_above_100k_tokens": 8e-6
    },
    "dated-out": {
        "output_cost_per_token": 99e-6,
        "effective_schedules": [
            {
                "effective_from": "2026-01-01T00:00:00Z",
                "input_cost_per_token": 7.5e-7,
                "output_cost_per_token": 3.75e-6,
                "output_cost_per_token_above_200k_tokens": 7.5e-6
            },
            {
                "effective_from": "2027-01-01T00:00:00Z",
                "input_cost_per_token": 1.5e-6,
                "output_cost_per_token": 7.5e-6
            },
            {
                "effective_from": "2028-01-01T00:00:00Z",
                "input_cost_per_token": 2e-6
            },
            {
                "effective_from": "2029-01-01T00:00:00Z",
                "input_cost_per_token": 2e-6,
                "output_cost_per_token": 0.0
            }
        ]
    }
}"#;

#[test]
fn dated_output_rates_follow_tiers_and_effective_boundaries() {
    let prices = Prices::from_file(DATED_OUT_JSON, "dated-out.json").expect("valid dated output");
    let at = |m, t, p| prices.output_usd_per_mtok_at(m, Some(ts(t)), TimestampProvenance::Event, p);
    assert_eq!(
        prices.output_usd_per_mtok_at("flat", None, TimestampProvenance::Unknown, Some(50_000)),
        Some(4.0)
    );
    assert_eq!(
        prices.output_usd_per_mtok_at("flat", None, TimestampProvenance::Unknown, Some(200_000)),
        Some(8.0)
    );
    assert_eq!(
        at("dated-out", "2026-06-01T00:00:00Z", Some(100_000)),
        Some(3.75)
    );
    assert_eq!(
        at("dated-out", "2026-06-01T00:00:00Z", Some(250_000)),
        Some(7.5)
    );
    assert_eq!(at("dated-out", "2026-06-01T00:00:00Z", None), None);
    assert_eq!(
        at("dated-out", "2027-01-01T00:00:00Z", Some(50_000)),
        Some(7.5)
    );
    // Schedule with no output rate never falls back to undated 99e-6.
    assert_eq!(at("dated-out", "2028-06-01T00:00:00Z", Some(50_000)), None);
    assert_eq!(
        at("dated-out", "2029-06-01T00:00:00Z", Some(50_000)),
        Some(0.0)
    );
}

#[test]
fn dated_output_rates_gate_provenance_fingerprint_and_orphaned_tiers() {
    let prices = Prices::from_file(DATED_OUT_JSON, "dated-out.json").expect("valid dated output");
    assert_eq!(prices.output_usd_per_mtok("dated-out", Some(50_000)), None);
    assert_eq!(
        prices.output_usd_per_mtok_at(
            "dated-out",
            Some(ts("2025-12-31T23:59:59Z")),
            TimestampProvenance::Event,
            Some(50_000),
        ),
        None
    );
    assert_eq!(
        prices.output_usd_per_mtok_at(
            "dated-out",
            Some(ts("2026-06-01T00:00:00Z")),
            TimestampProvenance::FileMtime,
            Some(50_000),
        ),
        None
    );
    let altered = Prices::from_file(
        &DATED_OUT_JSON.replace("7.5e-6", "8.5e-6"),
        "dated-out-altered.json",
    )
    .expect("valid altered");
    assert_ne!(prices.fingerprint(), altered.fingerprint());

    let bad_tier = Prices::from_file(
        r#"{"m":{"effective_schedules":[{"effective_from":"2026-01-01T00:00:00Z","input_cost_per_token":1e-6,"output_cost_per_token_above_100k_tokens":5e-6}]}}"#,
        "bad-tier.json",
    );
    assert!(
        bad_tier
            .unwrap_err()
            .contains("a tier but no output_cost_per_token")
    );
}

#[test]
fn models_detector_prices_historical_and_new_outputs_by_timestamp() {
    use crate::detectors::models::Models;
    use crate::report::Opts;
    use crate::scan::{Agent, Detector, scan_range_dyn};

    let prices = std::rc::Rc::new(
        Prices::from_file(
            r#"{"gemini-test":{"effective_schedules":[{"effective_from":"2026-01-01T00:00:00Z","input_cost_per_token":7.5e-7,"output_cost_per_token":3.75e-6},{"effective_from":"2027-01-01T00:00:00Z","input_cost_per_token":1.5e-6,"output_cost_per_token":7.5e-6}]}}"#,
            "gemini.json",
        )
        .expect("valid gemini prices"),
    );
    let dir = std::env::temp_dir().join(format!("bs-eff-out-det-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    // 1,000,000 output tokens in 2026 ($3.75) + 1,000,000 output tokens in 2027 ($7.50) = $11.25.
    std::fs::write(
        dir.join("s.jsonl"),
        concat!(
            "{\"type\":\"assistant\",\"uuid\":\"u1\",\"sessionId\":\"s1\",\"timestamp\":\"2026-12-31T23:59:59Z\",\"message\":{\"model\":\"gemini-test\",\"id\":\"m1\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":1000000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0},\"content\":[{\"type\":\"text\",\"text\":\"a\"}]}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"u2\",\"sessionId\":\"s1\",\"timestamp\":\"2027-01-01T00:00:00Z\",\"message\":{\"model\":\"gemini-test\",\"id\":\"m2\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":1000000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0},\"content\":[{\"type\":\"text\",\"text\":\"b\"}]}}\n"
        ),
    )
    .expect("write");
    let mut models = Models::new(std::rc::Rc::clone(&prices));
    let mut dets: [&mut dyn Detector; 1] = [&mut models];
    scan_range_dyn(
        &[(Agent::Claude, dir.clone())],
        Some(ts("2026-01-01T00:00:00Z")),
        None,
        &prices,
        &mut dets,
    );
    let _ = std::fs::remove_dir_all(&dir);
    let section = models.section(&Opts::default());
    let metric = |name: &str| {
        section
            .summary
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(metric("output_usd_est"), Some(serde_json::json!(11.25)));
    assert_eq!(metric("unpriced_output_tokens"), Some(serde_json::json!(0)));
}
