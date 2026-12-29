//! Runs the offline pricing comparison on synthetic catalogues.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

fn fixture(name: &str, bundled: &[u8], reference: &[u8]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("bundled.json"), bundled).unwrap();
    fs::write(dir.join("reference.json"), reference).unwrap();
    dir
}

fn compare(dir: &Path, reference: &Path, as_json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_check-prices-drift"));
    command
        .current_dir(dir)
        .args(["--bundled", "bundled.json", "--reference"])
        .arg(reference);
    if as_json {
        command.args(["--json", "--root", "."]);
    }
    command.output().unwrap()
}

#[test]
fn reports_sorted_drift_without_counting_unpriced_models() {
    let dir = fixture(
        "pricing-drift",
        br#"{
            "gone": {"input_cost_per_token": 1},
            "same": {"input_cost_per_token": 0, "input_cost_per_token_above_1_tokens": -1},
            "change": {"input_cost_per_token": 2, "input_cost_per_token_above_5_tokens": 3},
            "young": {"input_cost_per_token": true},
            "metadata": "ignored"
        }"#,
        br#"{
            "young": {"input_cost_per_token": 1},
            "same": {"input_cost_per_token": 0, "irrelevant": 8},
            "change": {"input_cost_per_token": 2, "input_cost_per_token_above_5_tokens": 4},
            "alpha": {"input_cost_per_token": 2}
        }"#,
    );
    let output = compare(&dir, Path::new("reference.json"), true);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({
            "status": "drift",
            "unchanged": 1,
            "added": ["alpha", "young"],
            "removed": ["gone"],
            "changed": {"change": {
                "bundled": {"input_cost_per_token": 2.0, "input_cost_per_token_above_5_tokens": 3.0},
                "reference": {"input_cost_per_token": 2.0, "input_cost_per_token_above_5_tokens": 4.0}
            }},
            "dated": {},
            "upcoming": {}
        })
    );
}

#[test]
fn reports_output_changes_even_when_input_rates_match() {
    let dir = fixture(
        "pricing-output",
        br#"{
            "base": {"input_cost_per_token": 1, "output_cost_per_token": 2},
            "tier": {"input_cost_per_token": 1, "output_cost_per_token": 2, "output_cost_per_token_above_2k_tokens": 3},
            "lost": {"input_cost_per_token": 1, "output_cost_per_token": 2},
            "same": {"input_cost_per_token": 1, "output_cost_per_token": 0},
            "unpriced": {"output_cost_per_token": 2}
        }"#,
        br#"{
            "base": {"input_cost_per_token": 1, "output_cost_per_token": 5},
            "tier": {"input_cost_per_token": 1, "output_cost_per_token": 2, "output_cost_per_token_above_2k_tokens": 6},
            "lost": {"input_cost_per_token": 1},
            "same": {"input_cost_per_token": 1, "output_cost_per_token": 0, "output_cost_per_token_above_2k_requests": 9}
        }"#,
    );
    let output = compare(&dir, Path::new("reference.json"), true);
    assert_eq!(output.status.code(), Some(2));
    let report = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert_eq!(report["unchanged"], 1);
    assert_eq!(report["removed"], json!([]));
    let changed = &report["changed"];
    assert_eq!(changed.as_object().unwrap().len(), 3);
    assert_eq!(changed["base"]["reference"]["output_cost_per_token"], 5.0);
    assert_eq!(
        changed["tier"]["reference"]["output_cost_per_token_above_2k_tokens"],
        6.0
    );
    assert_eq!(changed["lost"]["bundled"]["output_cost_per_token"], 2.0);
    assert!(
        changed["lost"]["reference"]
            .get("output_cost_per_token")
            .is_none()
    );
}

#[test]
fn accepts_bom_and_summarises_no_drift() {
    let dir = fixture(
        "pricing-unchanged",
        b"\xef\xbb\xbf{\"m\": {\"input_cost_per_token\": 1e-6}}",
        br#"{"m": {"input_cost_per_token": 0.000001}}"#,
    );
    let output = compare(&dir, Path::new("reference.json"), false);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "status=ok unchanged=1 added=0 removed=0 changed=0 dated=0 upcoming=0"
    );
}

#[test]
fn errors_are_distinct_from_pricing_drift() {
    let cases = [
        (vec![0xff, 0xfe, 0xfd], "failed to read"),
        (b"[1, 2, 3]".to_vec(), "must be a JSON object"),
        (b"{\"m\": 1e309}".to_vec(), "failed to parse"),
        (
            format!("{{\"m\": 1{}}}", "0".repeat(309)).into_bytes(),
            "failed to parse",
        ),
        (b"{\"m\": NaN}".to_vec(), "failed to parse"),
    ];
    let dir = fixture("pricing-bad", b"{}", b"{}");
    for (bytes, message) in cases {
        fs::write(dir.join("reference.json"), bytes).unwrap();
        let output = compare(&dir, Path::new("reference.json"), true);
        assert_eq!(output.status.code(), Some(1));
        let error = serde_json::from_slice::<Value>(&output.stdout).unwrap();
        assert_eq!(error["status"], "retrieval_or_parse_error");
        assert!(error["error"].as_str().unwrap().contains(message));
    }

    let missing = compare(&dir, Path::new("missing.json"), false);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("must exist inside root"));

    let folder = compare(&dir, Path::new("."), false);
    assert_eq!(folder.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&folder.stderr).contains("is not a regular file"));

    fs::write(dir.join("bundled.json"), b"{} junk").unwrap();
    let bundled = compare(&dir, Path::new("reference.json"), false);
    assert_eq!(bundled.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bundled.stderr).contains("failed to parse bundled catalogue"));
}

#[test]
fn refuses_a_reference_outside_its_root() {
    let dir = fixture("pricing-root", b"{}", b"{}");
    let sibling = fixture("pricing-sibling", b"{}", b"{}");
    let outside = compare(&dir, &sibling.join("reference.json"), false);
    assert_eq!(outside.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&outside.stderr).contains("must exist inside root"));
}

#[test]
fn ignores_deep_and_non_scalar_metadata_and_allows_flag_overrides() {
    let metadata = format!(
        r#"{{"m": {{"input_cost_per_token": 1e-6, "metadata": {}null{}, "text": "a\"\ud8001e400", "\ud800": true}}}}"#,
        "[".repeat(150),
        "]".repeat(150)
    );
    let dir = fixture("pricing-metadata", metadata.as_bytes(), metadata.as_bytes());
    let output = Command::new(env!("CARGO_BIN_EXE_check-prices-drift"))
        .current_dir(dir)
        .args([
            "--bundled",
            "missing.json",
            "--bundled",
            "bundled.json",
            "--reference",
            "missing.json",
            "--reference",
            "reference.json",
            "--json",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let report = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert_eq!(report["status"], "ok");
    assert_eq!(report["unchanged"], 1);
}

fn check_schedules(dir: &Path, yaml: &str, as_of: &str) -> Output {
    fs::write(dir.join("google.yml"), yaml).unwrap();
    Command::new(env!("CARGO_BIN_EXE_check-prices-drift"))
        .current_dir(dir)
        .args(["--bundled", "bundled.json", "--genai-prices", "google.yml"])
        .args(["--as-of", as_of, "--json"])
        .output()
        .unwrap()
}

const SCHEDULES: &str = r#"# Synthetic provider file in the pydantic/genai-prices layout.
id: google
models:
  - id: gemini-3.6-flash
    prices:
      - prices:
          input_mtok: 0.75
          cache_read_mtok: 0.075
          output_mtok: 3.75
      - constraint:
          start_date: 2027-01-01
        prices:
          input_mtok: 1.5
          output_mtok: 7.5
  - id: applied
    prices:
      - prices: {input_mtok: 9, output_mtok: 9}
      - constraint: {start_date: 2026-03-13}
        prices:
          input_mtok: {base: 5, tiers: [{start: 200000, price: 10}, {start: 1500, price: 99}]}
          output_mtok: 25
      - constraint: {start_date: 2025-01-01}
        prices: {input_mtok: 9, output_mtok: 9}
  - id: no-output
    prices:
      - constraint: {start_date: 2027-02-01}
        prices: {input_mtok: 2, output_mtok: 8}
  - id: undated
    prices:
      - prices: {input_mtok: 4}
      - constraint: {start_time: "00:30:00Z"}
        prices: {input_mtok: 8}
  - id: unknown
    prices: {input_mtok: 3}
"#;

#[test]
fn lists_later_schedules_as_upcoming_and_fails_once_they_apply() {
    let dir = fixture(
        "pricing-schedules",
        br#"{
            "gemini-3.6-flash": {"input_cost_per_token": 7.5e-07, "output_cost_per_token": 3.75e-06},
            "applied": {"input_cost_per_token": 5e-06, "input_cost_per_token_above_200k_tokens": 1e-05, "output_cost_per_token": 2.5e-05},
            "no-output": {"input_cost_per_token": 2e-06},
            "undated": {"input_cost_per_token": 1e-06}
        }"#,
        b"{}",
    );
    let gemini = json!({
        "start_date": "2027-01-01",
        "bundled": {"input_cost_per_token": 7.5e-07, "output_cost_per_token": 3.75e-06},
        "genai_prices": {"input_cost_per_token": 1.5e-06, "output_cost_per_token": 7.5e-06}
    });
    let no_output = json!({"no-output": {
        "start_date": "2027-02-01",
        "bundled": {"input_cost_per_token": 2e-06},
        "genai_prices": {"input_cost_per_token": 2e-06, "output_cost_per_token": 8e-06}
    }});

    let before = check_schedules(&dir, SCHEDULES, "2026-12-31");
    assert!(before.status.success(), "{before:?}");
    let report = serde_json::from_slice::<Value>(&before.stdout).unwrap();
    assert_eq!(report["unchanged"], 4);
    assert_eq!(report["dated"], json!({}));
    let mut upcoming = no_output.clone();
    upcoming["gemini-3.6-flash"] = gemini.clone();
    assert_eq!(report["upcoming"], upcoming);

    let after = check_schedules(&dir, SCHEDULES, "2027-01-01");
    assert_eq!(after.status.code(), Some(2), "{after:?}");
    let report = serde_json::from_slice::<Value>(&after.stdout).unwrap();
    assert_eq!(report["status"], "drift");
    assert_eq!(report["dated"], json!({"gemini-3.6-flash": gemini}));
    assert_eq!(report["upcoming"], no_output);
}

#[test]
fn genai_prices_input_errors_are_reported() {
    let dir = fixture("pricing-schedules-bad", b"{}", b"{}");
    let output = check_schedules(&dir, "models: [", "2027-01-01");
    assert_eq!(output.status.code(), Some(1));
    let error = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("failed to parse genai-prices file")
    );

    let bad_date = check_schedules(&dir, "models: []", "2027-1-1");
    assert_eq!(bad_date.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_date.stderr).contains("expected YYYY-MM-DD"));

    let bad_cal = check_schedules(&dir, "models: []", "2026-02-29");
    assert_eq!(bad_cal.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_cal.stderr).contains("expected YYYY-MM-DD"));

    let no_date = Command::new(env!("CARGO_BIN_EXE_check-prices-drift"))
        .current_dir(&dir)
        .args(["--bundled", "bundled.json", "--genai-prices", "google.yml"])
        .output()
        .unwrap();
    assert_eq!(no_date.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&no_date.stderr).contains("--as-of"));
}

const MATCH_AND_EFFECTIVE_YAML: &str = r#"
id: mixed
models:
  - id: claude-opus-4-5
    match:
      starts_with: claude-opus-4-5
    prices:
      - prices: {input_mtok: 5, output_mtok: 25}
      - constraint: {start_date: 2027-01-01}
        prices: {input_mtok: 6, output_mtok: 30}
  - id: catch-all-claude
    match:
      contains: claude
    prices:
      - constraint: {start_date: 2025-01-01}
        prices: {input_mtok: 99, output_mtok: 99}
  - id: input-only-dated
    prices:
      - prices: {input_mtok: 0.75}
      - constraint: {start_date: 2027-01-01}
        prices: {input_mtok: 1.5}
      - constraint: {start_date: 2027-06-01}
        prices: {input_mtok: 2.0}
  - id: dated-with-output
    prices:
      - constraint: {start_date: 2027-01-01}
        prices:
          input_mtok: 1.5
          output_mtok: {base: 7.5, tiers: [{start: 200000, price: 15}]}
  - id: dated-missing-output
    prices:
      - constraint: {start_date: 2027-01-01}
        prices: {input_mtok: 1.5, output_mtok: 7.5}
"#;

const MATCH_BUNDLED: &[u8] = br#"{
    "claude-opus-4-5-20251101": {
        "input_cost_per_token": 5e-06,
        "output_cost_per_token": 2.5e-05
    },
    "input-only-dated": {
        "effective_schedules": [
            "ignored-non-object",
            {"missing_date": true},
            {"effective_from": 123},
            {"effective_from": "2027-01-01garbage"},
            {"effective_from": "2026-06-01T00:00:00Z"},
            {"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 7.5e-07},
            {"effective_from": "2027-01-01T00:00:00Z", "input_cost_per_token": 1.5e-06}
        ]
    },
    "dated-with-output": {
        "effective_schedules": [
            {"effective_from": "2027-01-01T00:00:00Z", "input_cost_per_token": 1.5e-06, "output_cost_per_token": 7.5e-06, "output_cost_per_token_above_200k_tokens": 1.5e-05}
        ]
    },
    "dated-missing-output": {
        "effective_schedules": [
            {"effective_from": "2027-01-01T00:00:00Z", "input_cost_per_token": 1.5e-06}
        ]
    },
    "bad-sched": {
        "input_cost_per_token": 1e-06,
        "effective_schedules": "not-an-array"
    }
}"#;

#[test]
fn matches_provider_rules_and_respects_bundled_effective_schedules() {
    let dir = fixture("pricing-match-and-effective", MATCH_BUNDLED, b"{}");
    let before = check_schedules(&dir, MATCH_AND_EFFECTIVE_YAML, "2026-12-31");
    assert!(before.status.success(), "{before:?}");
    let report = serde_json::from_slice::<Value>(&before.stdout).unwrap();
    assert_eq!(report["dated"], json!({}));
    assert!(report["upcoming"].get("claude-opus-4-5-20251101").is_some());
    assert_eq!(
        report["upcoming"]["input-only-dated"]["start_date"],
        "2027-06-01"
    );
    assert!(report["upcoming"].get("dated-with-output").is_none());
    assert!(report["upcoming"].get("dated-missing-output").is_some());

    let after = check_schedules(&dir, MATCH_AND_EFFECTIVE_YAML, "2027-01-01");
    assert_eq!(after.status.code(), Some(2), "{after:?}");
    let report = serde_json::from_slice::<Value>(&after.stdout).unwrap();
    assert!(report["dated"].get("claude-opus-4-5-20251101").is_some());
    assert!(report["dated"].get("input-only-dated").is_none());
    assert!(report["dated"].get("dated-with-output").is_none());
    assert!(report["dated"].get("dated-missing-output").is_some());
}
