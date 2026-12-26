use super::*;

fn dated_update_fixture() -> Vec<u8> {
    bundled_with(|d| {
        d["claude-opus-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 4e-6,
            "output_cost_per_token": 2e-5,
            "extra_meta": "strip-me"
        }]);
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7,
            "input_cost_per_token_above_100k_tokens": 2e-7,
            "output_cost_per_token": 5e-7,
            "output_cost_per_token_above_100k_tokens": 2.5e-6
        }]);
        d["claude-sonnet-5-6"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 2e-6
        }]);
        d.insert(
            "dated-only-ok".into(),
            json!({"effective_schedules": [
                {"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 2e-6, "output_cost_per_token": 8e-6},
                {"effective_from": "2027-01-01T00:00:00Z", "input_cost_per_token": 2e-6, "output_cost_per_token": 0.0}
            ]}),
        );
        d.insert(
            "dated-only-bad".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 0.0}]}),
        );
        d.insert(
            "dated-out-over-cap".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 2e-6, "output_cost_per_token": 2e-3}]}),
        );
        d.insert(
            "dated-out-tier-over-cap".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 2e-6, "output_cost_per_token": 8e-6, "output_cost_per_token_above_100k_tokens": 2e-3}]}),
        );
    })
}

#[test]
fn effective_schedules_are_validated_and_pruned_by_updater() {
    let dir = folder("effective-update");
    let bytes = dated_update_fixture();
    let (prices, warnings) = current(Some(dir.as_path()), Some(|| Ok(bytes)), || ALL_DAYS, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(prices.models.contains_key("dated-only-ok"));
    for absent in [
        "dated-only-bad",
        "dated-out-over-cap",
        "dated-out-tier-over-cap",
    ] {
        assert!(!prices.models.contains_key(absent), "{absent}");
    }
    let kept = std::fs::read_to_string(dir.join("prices.json")).expect("kept");
    assert!(!kept.contains("strip-me"), "{kept}");
    for needle in [
        "effective_schedules",
        "0.00002",
        "8e-6",
        "output_cost_per_token_above_100k_tokens",
    ] {
        assert!(kept.contains(needle), "missing {needle} in {kept}");
    }
    let (reloaded, reload_warnings) = current(Some(dir.as_path()), NO_FETCH, || ALL_DAYS, None);
    assert!(reload_warnings.is_empty(), "{reload_warnings:?}");
    assert!(reloaded.models.contains_key("dated-only-ok"));
}

#[test]
fn updater_rejects_bundled_models_with_invalid_or_dated_only_schedules() {
    let dated_only_bundled = bundled_with(|d| {
        d["claude-opus-5-5"] = json!({
            "effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 4e-6}]
        });
    });
    assert!(checked(&dated_only_bundled).is_err());

    let extreme_schedule = bundled_with(|d| {
        d["claude-opus-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 9e-4
        }]);
    });
    assert!(checked(&extreme_schedule).is_err());

    let omitted_tier = bundled_with(|d| {
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7
        }]);
    });
    assert!(checked(&omitted_tier).is_err());

    let shifted_tier = bundled_with(|d| {
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7,
            "input_cost_per_token_above_200k_tokens": 2e-7
        }]);
    });
    assert!(checked(&shifted_tier).is_err());
}

#[test]
fn updater_rejects_invalid_bundled_dated_output_schedules() {
    let cases = [
        (
            "claude-opus-5-5",
            json!([{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 4e-6, "output_cost_per_token": 5e-4}]),
        ),
        (
            "claude-haiku-5-5",
            json!([{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-7, "input_cost_per_token_above_100k_tokens": 2e-7, "output_cost_per_token": 5e-7}]),
        ),
        (
            "claude-haiku-5-5",
            json!([{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 1e-7, "input_cost_per_token_above_100k_tokens": 2e-7, "output_cost_per_token": 5e-7, "output_cost_per_token_above_100k_tokens": 5e-4}]),
        ),
    ];
    for (model, sched) in cases {
        let bytes = bundled_with(|d| {
            d[model]["effective_schedules"] = sched;
        });
        assert!(checked(&bytes).is_err(), "expected err for {model}");
    }
}
