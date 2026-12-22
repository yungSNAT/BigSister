use serde_json::Value;

use super::*;
use crate::cli::parse_from;
use crate::time::parse_ts;

fn base_snap() -> StatusSnapshot {
    StatusSnapshot {
        replies: 4,
        input_tokens: 1_000,
        cache_write_tokens: 2_000,
        cache_read_tokens: 7_000,
        output_tokens: 500,
        total_tokens: 10_500,
        cache_hit_pct: Some(70.0),
        input_usd_est: 1.42,
        unpriced_replies: 0,
        block: None,
    }
}

#[test]
fn format_tokens_covers_raw_k_and_m_boundaries() {
    assert_eq!(format_tokens(0), "0");
    assert_eq!(format_tokens(999), "999");
    assert_eq!(format_tokens(1_000), "1.0k");
    assert_eq!(format_tokens(12_340), "12.3k");
    assert_eq!(format_tokens(999_999), "1000.0k");
    assert_eq!(format_tokens(1_000_000), "1.00M");
    assert_eq!(format_tokens(2_560_000), "2.56M");
}

#[test]
fn format_hm_covers_zero_minutes_and_hours() {
    assert_eq!(format_hm(-5), "0m");
    assert_eq!(format_hm(0), "0m");
    assert_eq!(format_hm(59), "59m");
    assert_eq!(format_hm(60), "1h00m");
    assert_eq!(format_hm(135), "2h15m");
}

#[test]
fn render_text_handles_empty_idle_unpriced_and_active_blocks() {
    let mut snap = base_snap();
    assert_eq!(render_text(&snap, false), "bigsister: no records\n");
    assert_eq!(
        render_text(&snap, true),
        "bigsister: $1.42 est | 10.5k tok | 70% cache | block idle\n"
    );

    snap.unpriced_replies = 2;
    snap.cache_hit_pct = None;
    snap.block = Some(ActiveBlock {
        start: "2026-11-01T10:00Z".to_owned(),
        end: "2026-11-01T15:00Z".to_owned(),
        elapsed_mins: 0,
        remaining_mins: 300,
        replies: 1,
        tokens: 800,
        input_usd_est: 0.05,
        unpriced_replies: 1,
        burn_usd_per_hour: None,
        projected_input_usd_est: None,
    });
    assert_eq!(
        render_text(&snap, true),
        "bigsister: $1.42 est (2 unpriced) | 10.5k tok | 5h $0.05 est (5h00m left)\n"
    );

    let blk = snap.block.as_mut().expect("block");
    blk.elapsed_mins = 165;
    blk.remaining_mins = 135;
    blk.burn_usd_per_hour = Some(0.14);
    blk.projected_input_usd_est = Some(0.69);
    assert_eq!(
        render_text(&snap, true),
        "bigsister: $1.42 est (2 unpriced) | 10.5k tok | 5h $0.05 est (2h15m left, $0.14/h, ~$0.69)\n"
    );
}

#[test]
fn render_json_serialises_flat_single_line_object_with_and_without_block() {
    let mut snap = base_snap();
    let idle = render_json(&snap, true, "bundled");
    assert_eq!(idle.lines().count(), 1);
    let doc: Value = serde_json::from_str(&idle).expect("json");
    assert_eq!(doc["schema_version"], json!(2));
    assert_eq!(doc["records_scanned"], json!(true));
    assert_eq!(doc["usd_basis"], json!("bundled"));
    assert_eq!(doc["total_tokens"], json!(10_500));
    assert_eq!(doc["cache_hit_pct"], json!(70.0));
    assert_eq!(doc["block"], Value::Null);

    snap.block = Some(ActiveBlock {
        start: "2026-11-01T10:00Z".to_owned(),
        end: "2026-11-01T15:00Z".to_owned(),
        elapsed_mins: 60,
        remaining_mins: 240,
        replies: 2,
        tokens: 5_000,
        input_usd_est: 2.0,
        unpriced_replies: 0,
        burn_usd_per_hour: Some(2.0),
        projected_input_usd_est: Some(10.0),
    });
    let active: Value = serde_json::from_str(&render_json(&snap, true, "usd_per_mtok")).expect("j");
    assert_eq!(active["usd_basis"], json!("usd_per_mtok"));
    assert_eq!(active["block"]["start"], json!("2026-11-01T10:00Z"));
    assert_eq!(active["block"]["end"], json!("2026-11-01T15:00Z"));
    assert_eq!(active["block"]["elapsed_mins"], json!(60));
    assert_eq!(active["block"]["remaining_mins"], json!(240));
    assert_eq!(active["block"]["burn_usd_per_hour"], json!(2.0));
    assert_eq!(active["block"]["projected_input_usd_est"], json!(10.0));
}

#[test]
fn reject_unsupported_refuses_every_incompatible_flag() {
    for flag in [
        "--csv",
        "--markdown",
        "--html",
        "--paths",
        "--by-branch",
        "--by-day",
        "--by-block",
        "--by-folder",
    ] {
        let cli = parse_from(["bigsister", "statusline", "--sample", flag]).expect("parse");
        let err = run(&cli).expect_err(flag);
        assert!(err.contains(flag), "{flag}: {err}");
    }
    for (flag, val) in [("--fail-on", "models=0"), ("--min-files", "1")] {
        let cli = parse_from(["bigsister", "statusline", "--sample", flag, val]).expect("parse");
        let err = run(&cli).expect_err(flag);
        assert!(err.contains(flag), "{flag}: {err}");
    }
}

#[test]
fn run_at_on_sample_detects_active_block_and_otlp_requires_root() {
    let cli = parse_from(["bigsister", "statusline", "--sample", "--json"]).expect("parse");
    let now = parse_ts("2026-11-10T03:00:00Z").expect("ts");
    let (out, code, msgs) = run_at(&cli, now).expect("run_at");
    assert_eq!(code, 0);
    assert!(msgs.is_empty());
    let doc: Value = serde_json::from_str(&out).expect("json");
    assert_eq!(doc["records_scanned"], json!(true));
    assert_eq!(doc["block"]["start"], json!("2026-11-10T02:00Z"));
    assert_eq!(doc["block"]["end"], json!("2026-11-10T07:00Z"));
    assert_eq!(doc["block"]["elapsed_mins"], json!(60));
    assert_eq!(doc["block"]["remaining_mins"], json!(240));

    let cursor = parse_from([
        "bigsister",
        "statusline",
        "--sample",
        "--agent",
        "cursor",
        "--json",
    ])
    .expect("parse");
    let (c_out, _, _) = run_at(&cursor, now).expect("cursor");
    let c_doc: Value = serde_json::from_str(&c_out).expect("json");
    assert_eq!(c_doc["records_scanned"], json!(false));

    let otlp = parse_from(["bigsister", "statusline", "--agent", "otlp"]).expect("parse");
    assert!(
        run_at(&otlp, now)
            .expect_err("otlp without root")
            .contains("--otlp-root")
    );
}
