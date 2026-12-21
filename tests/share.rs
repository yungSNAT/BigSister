//! Integration tests for allowlisted PII-free `--share` summaries and `bigsister handoff`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(args)
        .output()
        .expect("run bigsister");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("share-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn stage_priced_fixture(name: &str) -> (PathBuf, PathBuf) {
    let root = temp_dir(name);
    let claude = root.join("secret-client-folder-9999");
    let proj = claude.join("proj-secret");
    fs::create_dir_all(&proj).expect("create project dir");
    for file in ["s-polls.jsonl", "s-rereads.jsonl", "s-schemas.jsonl"] {
        fs::copy(
            format!("tests/fixtures/priced/claude/proj-p/{file}"),
            proj.join(file),
        )
        .expect("copy fixture");
    }
    let prices = root.join("secret-prices-9999.json");
    fs::write(
        &prices,
        r#"{"claude-opus-5-5":{"input_cost_per_token":4e-6}}"#,
    )
    .expect("write price file");
    (claude, prices)
}

#[test]
fn share_omits_paths_identifiers_and_private_names_across_all_formats() {
    let (claude, prices) = stage_priced_fixture("formats");
    let base = [
        "all",
        "--since",
        "2026-11-01",
        "--agent",
        "claude",
        "--claude-root",
        claude.to_str().expect("utf8"),
        "--prices",
        prices.to_str().expect("utf8"),
        "--share",
    ];
    let forbidden = [
        "secret-client-folder-9999",
        "secret-prices-9999",
        "proj-secret",
        "claude-opus-5-5",
        "mcp__alpha",
        "alpha_tool",
        "by agent and tool",
        "by verb class",
        "by hook name",
    ];
    for extra in [
        &[][..],
        &["--markdown"],
        &["--json"],
        &["--csv"],
        &["--html"],
    ] {
        let mut args = base.to_vec();
        args.extend_from_slice(extra);
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "args={args:?} stderr={stderr}");
        let lower = stdout.to_ascii_lowercase();
        for bad in forbidden {
            assert!(
                !lower.contains(bad),
                "leaked {bad:?} in {args:?}:\n{stdout}"
            );
        }
        assert!(stdout.contains("Share mode") && stdout.contains("totals only"));
    }
}

#[test]
fn share_json_keeps_allowlisted_totals_and_redacts_roots() {
    let (claude, prices) = stage_priced_fixture("json");
    let (code, json_out, stderr) = run(&[
        "all",
        "--since",
        "2026-11-01",
        "--agent",
        "claude",
        "--claude-root",
        claude.to_str().expect("utf8"),
        "--prices",
        prices.to_str().expect("utf8"),
        "--share",
        "--json",
    ]);
    assert_eq!(code, 0, "{stderr}");
    let doc: Value = serde_json::from_str(&json_out).expect("valid json");
    assert_eq!(doc["roots"][0]["root"], "(redacted)");
    assert_eq!(doc["roots"][0]["agent"], "claude");
    assert_eq!(doc["skipped_roots"], serde_json::json!([]));
    assert_eq!(
        doc["detectors"]["ranked"]["summary"]["usd_basis"],
        "prices_file"
    );
    assert_eq!(doc["detectors"]["schemas"]["tables"], serde_json::json!([]));
    assert_eq!(doc["detectors"]["tools"]["tables"], serde_json::json!([]));
}

#[test]
fn share_redacts_diff_folder_paths_and_live_session_identifiers() {
    let root = temp_dir("diff-live");
    let (before, after) = (
        root.join("secret-before-dir"),
        root.join("secret-after-dir"),
    );
    fs::create_dir_all(before.join("proj")).expect("before dir");
    fs::create_dir_all(after.join("proj")).expect("after dir");
    fs::copy(
        "tests/fixtures/models/proj-m/p1.jsonl",
        before.join("proj/p1.jsonl"),
    )
    .expect("a");
    fs::copy(
        "tests/fixtures/models-tiers/proj-t/t1.jsonl",
        after.join("proj/t1.jsonl"),
    )
    .expect("b");
    let (b_s, a_s) = (before.to_str().expect("b"), after.to_str().expect("a"));

    let (code, stdout, stderr) = run(&["diff", b_s, a_s, "--agent", "claude", "--share", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!stdout.contains("secret-before-dir") && !stdout.contains("secret-after-dir"));
    let doc: Value = serde_json::from_str(&stdout).expect("diff share json");
    assert!(doc["detectors"]["diff"]["summary"].get("before").is_none());
    assert!(doc["detectors"]["diff"]["summary"].get("after").is_none());
    assert_eq!(doc["detectors"]["diff"]["summary"]["usd_basis"], "bundled");
    assert!(
        !doc["detectors"]["diff"]["tables"][0]["rows"]
            .as_array()
            .expect("rows")
            .is_empty()
    );

    let (code, live_out, stderr) = run(&[
        "live",
        "--agent",
        "claude",
        "--claude-root",
        b_s,
        "--share",
        "--json",
    ]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!live_out.contains("secret-before-dir"));
    let live_doc: Value = serde_json::from_str(&live_out).expect("live share json");
    assert_eq!(
        live_doc["detectors"]["live"]["tables"],
        serde_json::json!([])
    );
}

#[test]
fn share_rejects_paths_by_branch_and_by_folder_on_either_side() {
    for args in [
        &["all", "--sample", "--share", "--paths"][..],
        &["--share", "all", "--sample", "--by-branch"][..],
        &["--by-folder", "models", "--sample", "--share"][..],
    ] {
        let (code, _, stderr) = run(args);
        assert_eq!(code, 2, "args={args:?} stderr={stderr}");
        assert!(stderr.contains("cannot be used with"), "{stderr}");
    }
}

#[test]
fn handoff_exports_redacted_markdown_and_alternate_formats() {
    let (code, md, stderr) = run(&["handoff", "--sample"]);
    assert_eq!(code, 0, "{stderr}");
    for want in [
        "# BigSister redacted session handoff",
        "- version: ",
        "- window since: ",
        "- records scanned: true",
        "- redaction: Share mode: counts, percentages and totals only;",
        "## Scanned sources",
        "| claude |",
        "## Ranked waste estimates",
        "- usd basis: bundled",
        "## Section totals",
        "| pipes |",
    ] {
        assert!(md.contains(want), "missing {want:?}\n{md}");
    }
    for bad in [
        "mcp__browser",
        "sentinel",
        "proj-a",
        "tests/fixtures",
        "claude-opus",
        "| ranked |",
    ] {
        assert!(
            !md.to_ascii_lowercase().contains(bad),
            "leaked {bad:?}\n{md}"
        );
    }

    let (code, md_flag, stderr) = run(&["handoff", "--sample", "--markdown"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(md_flag, md);

    let (code, json_out, stderr) = run(&["handoff", "--sample", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    let doc: Value = serde_json::from_str(&json_out).expect("handoff json");
    assert_eq!(doc["roots"][0]["root"], "(redacted)");
    assert!(doc["detectors"].get("ranked").is_some());
    assert!(doc["detectors"].get("pipes").is_some());

    let (code, csv_out, stderr) = run(&["handoff", "--sample", "--csv"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(csv_out.starts_with("section,kind,table,row,column,value\r\n"));

    let (code, html_out, stderr) = run(&["handoff", "--sample", "--html"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(html_out.contains("<!DOCTYPE html>") && html_out.contains("(redacted)"));
}

#[test]
fn handoff_refuses_unredacting_flags() {
    for flag in ["--paths", "--by-branch", "--by-folder"] {
        let (code, _, stderr) = run(&["handoff", "--sample", flag]);
        assert_eq!(code, 1, "flag={flag} stderr={stderr}");
        assert!(
            stderr.contains("handoff omits paths, branches and folders"),
            "{stderr}"
        );
    }
}

#[test]
fn handoff_redacts_secret_root_folder_and_supports_gates() {
    let root = temp_dir("handoff-probe");
    let claude = root.join("private-org-workspace-777");
    let proj = claude.join("proj-p");
    fs::create_dir_all(&proj).expect("create proj");
    fs::copy(
        "tests/fixtures/probe/claude/proj-p/s-probe.jsonl",
        proj.join("s-probe.jsonl"),
    )
    .expect("copy probe");
    let claude_s = claude.to_str().expect("utf8 path");

    let (code, md, stderr) = run(&[
        "handoff",
        "--since",
        "2026-11-01",
        "--agent",
        "claude",
        "--claude-root",
        claude_s,
    ]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        !md.to_ascii_lowercase()
            .contains("private-org-workspace-777")
    );
    assert!(!md.to_ascii_lowercase().contains("sentinel"));
    assert!(md.contains("| claude | 1 | 1 |"), "{md}");

    let (code, _, stderr) = run(&[
        "handoff",
        "--since",
        "2099-01-01",
        "--agent",
        "claude",
        "--claude-root",
        claude_s,
        "--min-files",
        "1",
    ]);
    assert_eq!(code, 4, "{stderr}");
}
