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
fn dated_schedule_provenance_and_fallback() {
    let prices = sample_prices();
    assert_eq!(
        prices.usd_per_mtok_at(
            "dated-model",
            Some(ts("2026-07-01T00:00:00Z")),
            TimestampProvenance::FileMtime,
            || Some(10_000),
        ),
        None
    );
    assert_eq!(
        prices.usd_per_mtok_at("dated-model", None, TimestampProvenance::Event, || Some(
            10_000
        )),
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
fn rejects_malformed_duplicate_and_empty_effective_schedules() {
    for bad in [
        r#"{"m": {"effective_schedules": {}}}"#,
        r#"{"m": {"effective_schedules": []}}"#,
        r#"{"m": {"effective_schedules": [true, -1, 1, 1.5, "x", null, []]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": 123, "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01", "input_cost_per_token": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-6}, {"effective_from": "2026-01-01T02:00:00+02:00", "input_cost_per_token": 2e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token_above_bad_tokens": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token_above_100k_tokens": 1e-6}]}}"#,
        r#"{"m": {"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": -1}]}}"#,
    ] {
        assert!(
            Prices::from_file(bad, "bad.json").is_err(),
            "expected error for {bad}"
        );
    }
}
