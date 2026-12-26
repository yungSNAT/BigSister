use super::*;

#[test]
fn effective_schedules_are_validated_and_pruned_by_updater() {
    let dir = folder("effective-update");
    let bytes = bundled_with(|d| {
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
        d.insert(
            "dated-only-ok".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 2e-6, "output_cost_per_token": 8e-6}]}),
        );
        d.insert(
            "dated-only-bad".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 0.0}]}),
        );
        d.insert(
            "dated-out-over-cap".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 2e-6, "output_cost_per_token": 2e-3}]}),
        );
    });
    let (prices, warnings) = current(Some(dir.as_path()), Some(|| Ok(bytes)), || ALL_DAYS, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(prices.models.contains_key("dated-only-ok"));
    assert!(!prices.models.contains_key("dated-only-bad"));
    assert!(!prices.models.contains_key("dated-out-over-cap"));
    let kept = std::fs::read_to_string(dir.join("prices.json")).expect("kept");
    assert!(!kept.contains("strip-me"), "{kept}");
    assert!(kept.contains("effective_schedules"), "{kept}");
    assert!(kept.contains("0.00002"), "{kept}");
    assert!(kept.contains("8e-6"), "{kept}");
    assert!(
        kept.contains("output_cost_per_token_above_100k_tokens"),
        "{kept}"
    );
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

    let extreme_output = bundled_with(|d| {
        d["claude-opus-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 4e-6,
            "output_cost_per_token": 5e-4
        }]);
    });
    assert!(checked(&extreme_output).is_err());

    let omitted_output_tier = bundled_with(|d| {
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7,
            "input_cost_per_token_above_100k_tokens": 2e-7,
            "output_cost_per_token": 5e-7
        }]);
    });
    assert!(checked(&omitted_output_tier).is_err());
}
