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

fn sample_baseline(
    turns: u64,
    unpriced: u64,
    files: u64,
    agent: &str,
    basis: &str,
    rate: Option<f64>,
    fp: Option<String>,
) -> SavedBaseline {
    let mut files_by_agent = BTreeMap::new();
    if files > 0 {
        let key = if agent == "all" { "claude" } else { agent };
        files_by_agent.insert(key.to_owned(), files);
    }
    SavedBaseline {
        schema_version: BASELINE_SCHEMA_VERSION,
        saved_at: "2026-12-10T00:00:00Z".into(),
        label: "b".into(),
        agent: agent.into(),
        basis: basis.into(),
        usd_per_mtok: rate,
        pricing_fingerprint: fp,
        files_with_records: files,
        files_by_agent,
        snapshot: Snapshot {
            turns,
            unpriced_replies: unpriced,
            ..Snapshot::default()
        },
    }
}

fn diff_files(f1: &Path, f2: &Path, metric: &str) -> Result<(String, u8, Vec<String>), String> {
    crate::run(&Cli::parse_from([
        "bigsister",
        "diff",
        f1.to_str().unwrap(),
        f2.to_str().unwrap(),
        "--fail-on-delta",
        metric,
    ]))
}

#[test]
fn fail_on_delta_handles_zero_unpriced_and_empty() {
    let dir = temp_dir("edge");
    let f1 = dir.join("b1.json");
    let f2 = dir.join("b2.json");
    let fp = Some("a".repeat(64));
    write_baseline(
        &f1,
        &sample_baseline(0, 0, 1, "all", "bundled", None, fp.clone()),
    )
    .unwrap();
    write_baseline(
        &f2,
        &sample_baseline(0, 0, 1, "all", "bundled", None, fp.clone()),
    )
    .unwrap();
    assert_eq!(diff_files(&f1, &f2, "turns=0").unwrap().1, 0);

    write_baseline(
        &f2,
        &sample_baseline(1, 0, 1, "all", "bundled", None, fp.clone()),
    )
    .unwrap();
    assert_eq!(diff_files(&f1, &f2, "turns=10").unwrap().1, 3);

    write_baseline(
        &f2,
        &sample_baseline(0, 1, 1, "all", "bundled", None, fp.clone()),
    )
    .unwrap();
    assert_eq!(diff_files(&f1, &f2, "input_usd_est=10").unwrap().1, 3);

    write_baseline(&f2, &sample_baseline(0, 0, 0, "all", "bundled", None, fp)).unwrap();
    assert_eq!(diff_files(&f1, &f2, "turns=10").unwrap().1, 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn diff_rejects_pricing_fingerprint_and_agent_mismatches() {
    let dir = temp_dir("compat");
    let f1 = dir.join("b1.json");
    let f2 = dir.join("b2.json");
    let fp_a = Some("a".repeat(64));
    let fp_b = Some("b".repeat(64));
    write_baseline(
        &f1,
        &sample_baseline(0, 0, 1, "all", "bundled", None, fp_a.clone()),
    )
    .unwrap();

    write_baseline(
        &f2,
        &sample_baseline(0, 0, 1, "all", "usd_per_mtok", Some(5.0), None),
    )
    .unwrap();
    assert!(diff_files(&f1, &f2, "turns=10").is_err());

    write_baseline(&f2, &sample_baseline(0, 0, 1, "all", "bundled", None, fp_b)).unwrap();
    assert!(diff_files(&f1, &f2, "turns=10").is_err());

    write_baseline(
        &f2,
        &sample_baseline(0, 0, 1, "codex", "bundled", None, fp_a.clone()),
    )
    .unwrap();
    assert!(diff_files(&f1, &f2, "turns=10").is_err());
    assert_eq!(
        load_baseline(&f2, "b2").unwrap().root_stats()[0].agent,
        Agent::Codex
    );

    write_baseline(
        &f1,
        &sample_baseline(0, 0, 1, "codex", "bundled", None, fp_a.clone()),
    )
    .unwrap();
    assert_eq!(diff_files(&f1, &f2, "turns=0").unwrap().1, 0);

    // Multi-agent "all" baseline preserves per-agent RootStats without misattributing to Claude.
    let mut multi = sample_baseline(0, 0, 5, "all", "bundled", None, fp_a);
    multi.files_by_agent = BTreeMap::from([("claude".to_owned(), 2), ("codex".to_owned(), 3)]);
    write_baseline(&f1, &multi).unwrap();
    let loaded = load_baseline(&f1, "multi").unwrap().root_stats();
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].agent, Agent::Claude);
    assert_eq!(loaded[0].files_with_records, 2);
    assert_eq!(loaded[1].agent, Agent::Codex);
    assert_eq!(loaded[1].files_with_records, 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn baseline_writer_validates_floats_size_cap_and_preserves_existing_on_failure() {
    let dir = temp_dir("val");
    let file = dir.join("ok.json");
    let mut b = sample_baseline(0, 0, 1, "all", "bundled", None, Some("0".repeat(64)));
    b.label = "ok".into();
    write_baseline(&file, &b).unwrap();
    let orig = std::fs::read_to_string(&file).unwrap();

    // Oversized label (> 64 KiB) fails BEFORE modifying the existing baseline.
    let mut huge = b.clone();
    huge.label = "x".repeat(MAX_BASELINE_BYTES);
    assert!(write_baseline(&file, &huge).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), orig);

    // Non-finite and negative floats, unknown agent, and invalid pricing_fingerprint fail validation.
    for bad_usd in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        b.snapshot.input_usd = bad_usd;
        assert!(write_baseline(&file, &b).is_err());
    }
    b.snapshot.input_usd = 0.0;
    b.snapshot.cache_hit_pct = Some(101.0);
    assert!(write_baseline(&file, &b).is_err());
    b.snapshot.cache_hit_pct = None;
    b.agent = "bogus".into();
    assert!(write_baseline(&file, &b).is_err());
    b.agent = "all".into();
    b.pricing_fingerprint = Some("not-hex".into());
    assert!(write_baseline(&file, &b).is_err());
    b.pricing_fingerprint = Some("0".repeat(64));

    // Unsupported schema_version is rejected by reader.
    let bad_ver = dir.join("bad-ver.json");
    let mut raw = b.to_json().unwrap();
    raw["schema_version"] = json!(99);
    std::fs::write(&bad_ver, raw.to_string()).unwrap();
    assert!(load_baseline(&bad_ver, "bad-ver").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn baseline_validation_agent_lookup_and_io_edges() {
    let dir = std::env::temp_dir().join(format!("bs-base-edges-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = sample_baseline(10, 0, 2, "all", "bundled", None, Some("0".repeat(64)));

    // Cover usd_per_mtok bounds and pricing_fingerprint mutual exclusion.
    b.usd_per_mtok = Some(0.0);
    assert!(b.validate().is_err());
    b.usd_per_mtok = Some(10.0);
    b.pricing_fingerprint = Some("0".repeat(64));
    assert!(b.validate().is_err());
    b.usd_per_mtok = None;

    // Cover unknown top-level and snapshot keys.
    let mut extra_top = b.to_json().unwrap();
    extra_top["extra_key"] = json!(1);
    assert!(SavedBaseline::from_json(&extra_top, "extra-top").is_err());
    let mut extra_snap = b.to_json().unwrap();
    extra_snap["snapshot"]["extra_key"] = json!(1);
    assert!(SavedBaseline::from_json(&extra_snap, "extra-snap").is_err());

    assert!(load_baseline(&dir, "dir").is_err());
    assert!(write_baseline(&dir, &b).is_err());
    let bare_rel = PathBuf::from(format!(".bs-test-baseline-{}.json", std::process::id()));
    let bare_res = write_baseline(&bare_rel, &b);
    let _ = std::fs::remove_file(&bare_rel);
    assert!(bare_res.is_ok(), "{bare_res:?}");
    let big = dir.join("big.json");
    std::fs::write(&big, vec![b' '; MAX_BASELINE_BYTES + 2]).unwrap();
    assert!(load_baseline(&big, "big").is_err());
    #[cfg(unix)]
    {
        let file = dir.join("ok.json");
        write_baseline(&file, &b).unwrap();
        let link = dir.join("sym.json");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let cli = <crate::cli::Cli as clap::Parser>::parse_from(["bigsister", "--sample", "all"]);
        assert!(crate::diff::save_baseline(&cli, &link, None).is_err());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn baseline_scope_sum_empty_label_and_atomic_io_edges() {
    let dir = temp_dir("scope-edges");
    let b = sample_baseline(10, 0, 2, "all", "bundled", None, Some("0".repeat(64)));
    assert!(write_atomic_file(&dir, &dir, b"{}").is_err());

    let mut empty_label = b.clone();
    empty_label.label.clear();
    let empty_label_path = dir.join("empty-label.json");
    write_baseline(&empty_label_path, &empty_label).unwrap();
    assert_eq!(
        diff_files(&empty_label_path, &empty_label_path, "turns=0")
            .unwrap()
            .1,
        0
    );

    let mut bad = b.clone();
    bad.files_by_agent = BTreeMap::from([("bogus".to_owned(), 2)]);
    assert!(bad.validate().is_err());
    bad.agent = "claude".to_owned();
    bad.files_by_agent = BTreeMap::from([("codex".to_owned(), 2)]);
    assert!(bad.validate().is_err());
    bad.agent = "all".to_owned();
    bad.files_by_agent = BTreeMap::from([("claude".to_owned(), 1)]);
    assert!(bad.validate().is_err());
    bad.files_by_agent = BTreeMap::from([("claude".to_owned(), 2)]);
    bad.snapshot.sub_ttl_bust_usd = Some(-1.0);
    assert!(bad.validate().is_err());

    #[cfg(unix)]
    assert!(open_regular_nofollow(&dir, "dir").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agent_from_name_maps_all_known_agents() {
    for name in [
        "claude",
        "codex",
        "pi",
        "opencode",
        "gemini",
        "qwen",
        "antigravity-desktop",
        "antigravity-cli",
        "cline",
        "cursor",
        "copilot-cli",
        "copilot-vscode",
        "copilot-app",
        "hermes",
        "openclaw",
        "otlp",
    ] {
        assert!(agent_from_name(name).is_some(), "{name}");
    }
    assert!(agent_from_name("unknown").is_none());
}

#[test]
fn an_agent_scope_accepts_only_its_own_files() {
    let antigravity = ["antigravity-desktop", "antigravity-cli"];
    for (scope, own) in [
        ("antigravity", &antigravity[..]),
        ("antigravitydesktop", &antigravity[..1]),
        ("antigravitycli", &antigravity[1..]),
        ("copilotcli", &["copilot-cli"]),
        ("copilotvscode", &["copilot-vscode"]),
        ("copilotapp", &["copilot-app"]),
    ] {
        let mut b = sample_baseline(1, 0, 1, scope, "bundled", None, Some("a".repeat(64)));
        for name in [
            "antigravity-desktop",
            "antigravity-cli",
            "copilot-cli",
            "copilot-vscode",
            "copilot-app",
            "claude",
        ] {
            b.files_by_agent = BTreeMap::from([(name.to_owned(), 1)]);
            assert_eq!(b.validate().is_ok(), own.contains(&name), "{scope} {name}");
        }
    }
}

#[test]
fn a_malformed_baseline_field_is_named() {
    let valid = sample_baseline(1, 0, 1, "all", "bundled", None, Some("a".repeat(64)))
        .to_json()
        .unwrap();
    for (field, value, err) in [
        ("", json!([]), "baseline b must be a JSON object"),
        (
            "/saved_at",
            json!(1),
            "missing string 'saved_at' in baseline b",
        ),
        (
            "/usd_per_mtok",
            json!("5"),
            "invalid number 'usd_per_mtok' in baseline b",
        ),
        (
            "/pricing_fingerprint",
            json!(5),
            "invalid string 'pricing_fingerprint' in baseline b",
        ),
        (
            "/files_by_agent",
            json!([]),
            "missing object 'files_by_agent' in baseline b",
        ),
        (
            "/files_by_agent",
            json!({"claude": u64::MAX, "codex": 1}),
            "files_by_agent sum overflow",
        ),
        ("/snapshot", json!(null), "missing snapshot object in b"),
        (
            "/snapshot/turns",
            json!(-1),
            "missing integer 'turns' in baseline b",
        ),
        (
            "/snapshot/input_usd",
            json!("1"),
            "missing finite number 'input_usd' in baseline b",
        ),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(field).expect(field) = value;
        let got = SavedBaseline::from_json(&bad, "b").err();
        assert_eq!(got.as_deref(), Some(err), "{field}");
    }
}

#[test]
fn baseline_validates_saved_at_basis_and_sanitises_labels() {
    let dir = temp_dir("sanitise");
    let fp = Some("a".repeat(64));
    let mut b = sample_baseline(1, 0, 1, "all", "bundled", None, fp);
    b.label = "bad\u{1b}[2Jlabel\nline".into();

    let bad_basis_path = dir.join("bad-basis.json");
    let mut raw_basis = b.to_json().unwrap();
    raw_basis["basis"] = json!("free text\u{1b}[31m");
    std::fs::write(&bad_basis_path, raw_basis.to_string()).unwrap();
    let err = load_baseline(&bad_basis_path, "bad-basis").expect_err("free-text basis");
    assert!(err.contains("unknown baseline basis"), "{err}");
    assert!(!err.contains('\u{1b}'), "{err}");

    let bad_ts_path = dir.join("bad-ts.json");
    let mut raw_ts = b.to_json().unwrap();
    raw_ts["saved_at"] = json!("yesterday");
    std::fs::write(&bad_ts_path, raw_ts.to_string()).unwrap();
    let err = load_baseline(&bad_ts_path, "bad-ts").expect_err("invalid saved_at");
    assert!(err.contains("RFC 3339"), "{err}");

    let esc_label_path = dir.join("esc-label.json");
    write_baseline(&esc_label_path, &b).unwrap();
    let esc_path = esc_label_path.to_str().unwrap();
    for (args, expected) in [
        (
            vec!["bigsister", "diff", esc_path, esc_path],
            "bad?[2Jlabel?line",
        ),
        (
            vec!["bigsister", "diff", esc_path, esc_path, "--markdown"],
            r"bad\?\[2Jlabel\?line",
        ),
    ] {
        let (rendered, code, _) = crate::run(&Cli::parse_from(args)).unwrap();
        assert_eq!(code, 0);
        assert!(!rendered.contains('\u{1b}'), "{rendered}");
        assert!(!rendered.contains("label\nline"), "{rendered}");
        assert!(rendered.contains(expected), "{rendered}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn baseline_sanitises_empty_label_and_json_keys() {
    let dir = temp_dir("sanitise-keys");
    let b = sample_baseline(1, 0, 1, "all", "bundled", None, Some("a".repeat(64)));

    let mut empty_esc = sample_baseline(0, 0, 0, "all", "bundled", None, Some("a".repeat(64)));
    empty_esc.label = "bad\u{1b}[2Jempty\nline".into();
    let empty_esc_path = dir.join("esc-empty.json");
    write_baseline(&empty_esc_path, &empty_esc).unwrap();
    let ep = empty_esc_path.to_str().unwrap();
    let (rendered, code, _) = crate::run(&Cli::parse_from(["bigsister", "diff", ep, ep])).unwrap();
    assert_eq!(code, 0);
    assert!(!rendered.contains('\u{1b}'), "{rendered}");
    assert!(!rendered.contains("empty\nline"), "{rendered}");
    assert!(rendered.contains("bad?[2Jempty?line"), "{rendered}");

    let bad_key = "k\u{1b}[31m\nx";
    let mut raw_bad_count = b.to_json().unwrap();
    raw_bad_count["files_by_agent"] = json!({ bad_key: "nope" });
    let err = SavedBaseline::from_json(&raw_bad_count, "bad-count").unwrap_err();
    assert!(!err.contains('\u{1b}') && !err.contains('\n'), "{err}");

    let mut raw_bad_agent = b.to_json().unwrap();
    raw_bad_agent["files_by_agent"] = json!({ bad_key: 1 });
    let err = SavedBaseline::from_json(&raw_bad_agent, "bad-agent").unwrap_err();
    assert!(!err.contains('\u{1b}') && !err.contains('\n'), "{err}");

    let mut raw_bad_field = b.to_json().unwrap();
    raw_bad_field[bad_key] = json!(1);
    let err = SavedBaseline::from_json(&raw_bad_field, "bad-field").unwrap_err();
    assert!(!err.contains('\u{1b}') && !err.contains('\n'), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}
