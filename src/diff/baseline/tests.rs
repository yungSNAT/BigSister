use clap::Parser;
use serde_json::json;

use super::*;
use crate::cli::Cli;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-base-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn baseline_save_diff_and_fail_on_delta_round_trip() {
    let dir = temp_dir("rt");
    let file = dir.join("pre-prune.json");
    let cli_save = Cli::parse_from([
        "bigsister",
        "baseline",
        "save",
        file.to_str().unwrap(),
        "--sample",
        "--label",
        "pre-prune",
    ]);
    let (msg, code, failures) = crate::run(&cli_save).unwrap();
    assert_eq!(code, 0);
    assert!(failures.is_empty());
    assert!(msg.contains("saved baseline 'pre-prune'"), "{msg}");

    let cli_same = Cli::parse_from([
        "bigsister",
        "diff",
        file.to_str().unwrap(),
        file.to_str().unwrap(),
        "--fail-on-delta",
        "input_tokens=0",
    ]);
    assert_eq!(crate::run(&cli_same).unwrap().1, 0);

    let mut higher = load_baseline(&file, "pre-prune").unwrap();
    higher.snapshot.input_total = higher.snapshot.input_total.saturating_mul(2).max(100);
    let file2 = dir.join("post-prune.json");
    write_baseline(&file2, &higher).unwrap();
    let cli_breach = Cli::parse_from([
        "bigsister",
        "diff",
        file.to_str().unwrap(),
        file2.to_str().unwrap(),
        "--fail-on-delta",
        "input_tokens=10",
    ]);
    let (_out, code, failures) = crate::run(&cli_breach).unwrap();
    assert_eq!(code, 3);
    assert!(failures.iter().any(|f| f.contains("input_tokens")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fail_on_delta_handles_zero_unpriced_empty_and_pricing_mismatch() {
    let dir = temp_dir("edge");
    let f1 = dir.join("b1.json");
    let f2 = dir.join("b2.json");
    let make =
        |turns: u64, unpriced: u64, files: u64, basis: &str, rate: Option<f64>| SavedBaseline {
            schema_version: BASELINE_SCHEMA_VERSION,
            saved_at: "2026-12-10T00:00:00Z".into(),
            label: "b".into(),
            agent: "all".into(),
            basis: basis.into(),
            usd_per_mtok: rate,
            files_with_records: files,
            snapshot: Snapshot {
                turns,
                unpriced_replies: unpriced,
                ..Snapshot::default()
            },
        };
    // 0 -> 0 passes, 0 -> 1 breaches (exit 3), unpriced input_usd_est breaches, 0 files breaches.
    write_baseline(&f1, &make(0, 0, 1, "bundled", None)).unwrap();
    write_baseline(&f2, &make(0, 0, 1, "bundled", None)).unwrap();
    let run_diff = |metric: &str| {
        crate::run(&Cli::parse_from([
            "bigsister",
            "diff",
            f1.to_str().unwrap(),
            f2.to_str().unwrap(),
            "--fail-on-delta",
            metric,
        ]))
    };
    assert_eq!(run_diff("turns=0").unwrap().1, 0);

    write_baseline(&f2, &make(1, 0, 1, "bundled", None)).unwrap();
    assert_eq!(run_diff("turns=10").unwrap().1, 3);

    write_baseline(&f2, &make(0, 1, 1, "bundled", None)).unwrap();
    assert_eq!(run_diff("input_usd_est=10").unwrap().1, 3);

    write_baseline(&f2, &make(0, 0, 0, "bundled", None)).unwrap();
    assert_eq!(run_diff("turns=10").unwrap().1, 3);

    // Incompatible pricing bases fail closed with an error.
    write_baseline(&f2, &make(0, 0, 1, "usd_per_mtok", Some(5.0))).unwrap();
    assert!(run_diff("turns=10").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn baseline_writer_validates_floats_size_cap_and_preserves_existing_on_failure() {
    let dir = temp_dir("val");
    let file = dir.join("ok.json");
    let mut b = SavedBaseline {
        schema_version: BASELINE_SCHEMA_VERSION,
        saved_at: "2026-12-10T00:00:00Z".into(),
        label: "ok".into(),
        agent: "all".into(),
        basis: "bundled".into(),
        usd_per_mtok: None,
        files_with_records: 1,
        snapshot: Snapshot::default(),
    };
    write_baseline(&file, &b).unwrap();
    let orig = std::fs::read_to_string(&file).unwrap();

    // Oversized label (> 64 KiB) fails BEFORE modifying the existing baseline.
    let mut huge = b.clone();
    huge.label = "x".repeat(MAX_BASELINE_BYTES);
    assert!(write_baseline(&file, &huge).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), orig);

    // Non-finite and negative floats fail validation.
    for bad_usd in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        b.snapshot.input_usd = bad_usd;
        assert!(write_baseline(&file, &b).is_err());
    }
    b.snapshot.input_usd = 0.0;
    b.snapshot.cache_hit_pct = Some(101.0);
    assert!(write_baseline(&file, &b).is_err());

    // Unsupported schema_version is rejected by reader.
    let bad_ver = dir.join("bad-ver.json");
    b.snapshot.cache_hit_pct = None;
    let mut raw = b.to_json().unwrap();
    raw["schema_version"] = json!(99);
    std::fs::write(&bad_ver, raw.to_string()).unwrap();
    assert!(load_baseline(&bad_ver, "bad-ver").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
