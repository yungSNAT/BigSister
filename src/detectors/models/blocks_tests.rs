use std::collections::BTreeMap;

use serde_json::json;

use super::blocks::{
    BLOCK_HOURS, active_block, block_table, format_utc_hour, hour_floor, rolling_blocks,
};
use super::{Cost, Group};
use crate::report::Opts;
use crate::time::parse_ts;

fn group(replies: u64, tokens: [u64; 4], cost: (f64, f64), unpriced: u64) -> Group {
    Group {
        replies,
        input: tokens[0],
        write: tokens[1],
        read: tokens[2],
        output: tokens[3],
        cost: Cost {
            weighted: cost.0,
            weighted_usd: cost.1,
        },
        unpriced,
        ..Group::default()
    }
}

fn sample_hours() -> BTreeMap<Option<i64>, Group> {
    let h0 = hour_floor(parse_ts("2026-11-01T02:00:00Z").expect("ts"));
    let h1 = hour_floor(parse_ts("2026-11-01T07:00:00Z").expect("ts"));
    let h2 = hour_floor(parse_ts("2026-11-02T01:00:00Z").expect("ts"));
    let mut hours = BTreeMap::new();
    // Give the oldest block the highest USD so sorting must override group_table's USD sort.
    hours.insert(
        Some(h0),
        group(1, [10, 0, 0, 1], (1_000_000.0, 9_000_000.0), 0),
    );
    hours.insert(
        Some(h1),
        group(1, [10, 0, 0, 1], (1_000_000.0, 2_000_000.0), 0),
    );
    hours.insert(
        Some(h2),
        group(1, [10, 0, 0, 1], (1_000_000.0, 1_000_000.0), 0),
    );
    hours.insert(None, group(1, [10, 0, 0, 1], (1_000_000.0, 5_000_000.0), 0));
    hours
}

#[test]
fn hour_floor_truncates_to_whole_utc_hour() {
    let exact = parse_ts("2026-11-01T10:00:00Z").expect("ts");
    let late = parse_ts("2026-11-01T10:59:59Z").expect("ts");
    let next = parse_ts("2026-11-01T11:00:00Z").expect("ts");
    assert_eq!(hour_floor(jiff::Timestamp::UNIX_EPOCH), 0);
    assert_eq!(hour_floor(exact), hour_floor(late));
    assert_eq!(hour_floor(next), hour_floor(exact) + 1);
    assert_eq!(format_utc_hour(hour_floor(late)), "2026-11-01T10:00Z");
    assert_eq!(format_utc_hour(10_000_000_000), "(none)");
    assert_eq!(format_utc_hour(i64::MAX), "(none)");
}

#[test]
fn rolling_blocks_groups_within_five_hours_and_splits_at_boundary() {
    let h0 = hour_floor(parse_ts("2026-11-01T02:15:00Z").expect("ts"));
    let mut hours = BTreeMap::new();
    hours.insert(
        Some(h0),
        group(2, [100, 200, 300, 50], (1_000_000.0, 2_000_000.0), 1),
    );
    // 4 hours later stays in the same 5-hour block and merges every counter.
    hours.insert(
        Some(h0 + BLOCK_HOURS - 1),
        group(3, [400, 500, 600, 70], (500_000.0, 1_500_000.0), 2),
    );
    hours.get_mut(&Some(h0)).unwrap().output_usd = 0.125;
    let next = hours.get_mut(&Some(h0 + BLOCK_HOURS - 1)).unwrap();
    next.output_usd = 0.25;
    next.unpriced_output = 8;
    // Exactly 5 hours later starts a new block.
    hours.insert(
        Some(h0 + BLOCK_HOURS),
        group(1, [50, 0, 0, 10], (250_000.0, 1_000_000.0), 0),
    );
    // Unreadable timestamps land in a trailing (none) block.
    hours.insert(None, group(1, [10, 0, 0, 5], (10_000.0, 0.0), 1));

    let blocks = rolling_blocks(&hours);
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0].0, Some(h0));
    assert_eq!(blocks[0].1.replies, 5);
    assert_eq!(blocks[0].1.input, 500);
    assert_eq!(blocks[0].1.write, 700);
    assert_eq!(blocks[0].1.read, 900);
    assert_eq!(blocks[0].1.output, 120);
    assert!((blocks[0].1.output_usd - 0.375).abs() < 1e-12);
    assert_eq!(blocks[0].1.unpriced_output, 8);
    assert_eq!(blocks[0].1.unpriced, 3);
    assert!((blocks[0].1.cost.weighted - 1_500_000.0).abs() < 1e-6);
    assert!((blocks[0].1.cost.weighted_usd - 3_500_000.0).abs() < 1e-6);
    assert_eq!(blocks[1].0, Some(h0 + BLOCK_HOURS));
    assert_eq!(blocks[2].0, None);
}

#[test]
fn block_table_lists_latest_first() {
    let all = block_table(
        &sample_hours(),
        &Opts {
            limit: 10,
            by_block: true,
            ..Opts::default()
        },
    );
    let starts: Vec<&serde_json::Value> = all.rows.iter().map(|r| &r[0]).collect();
    let ends: Vec<&serde_json::Value> = all.rows.iter().map(|r| &r[1]).collect();
    assert_eq!(
        starts,
        [
            &json!("2026-11-02T01:00Z"),
            &json!("2026-11-01T07:00Z"),
            &json!("2026-11-01T02:00Z"),
            &json!("(none)"),
        ]
    );
    assert_eq!(
        ends,
        [
            &json!("2026-11-02T06:00Z"),
            &json!("2026-11-01T12:00Z"),
            &json!("2026-11-01T07:00Z"),
            &json!("(none)"),
        ]
    );
    assert_eq!(all.omitted, 0);
}

#[test]
fn block_table_limit_keeps_latest() {
    let limited = block_table(
        &sample_hours(),
        &Opts {
            limit: 2,
            by_block: true,
            ..Opts::default()
        },
    );
    let kept: Vec<&serde_json::Value> = limited.rows.iter().map(|r| &r[0]).collect();
    assert_eq!(
        kept,
        [&json!("2026-11-02T01:00Z"), &json!("2026-11-01T07:00Z")]
    );
    assert_eq!(limited.omitted, 2);
}

#[test]
fn active_block_respects_boundaries_and_burn_rate_threshold() {
    let h0 = hour_floor(parse_ts("2026-11-01T10:00:00Z").expect("ts"));
    let mut hours = BTreeMap::new();
    hours.insert(
        Some(h0),
        group(2, [100, 200, 300, 400], (200_000.0, 2_000_000.0), 1),
    );
    hours.insert(None, group(1, [5, 0, 0, 0], (5.0, 0.0), 1));

    // Before start and at exact end are not active.
    assert!(active_block(&hours, None, parse_ts("2026-11-01T09:59:59Z").expect("ts")).is_none());
    assert!(active_block(&hours, None, parse_ts("2026-11-01T15:00:00Z").expect("ts")).is_none());

    // Exact start and 59 s elapsed: active, no burn/projection yet; div_ceil keeps remaining 300m.
    let at_start =
        active_block(&hours, None, parse_ts("2026-11-01T10:00:00Z").expect("ts")).expect("start");
    assert_eq!(at_start.elapsed_mins, 0);
    assert_eq!(at_start.remaining_mins, 300);
    assert_eq!(at_start.burn_usd_per_hour, None);
    assert_eq!(at_start.projected_input_usd_est, None);
    assert_eq!(at_start.unpriced_replies, 1);

    let at_59 =
        active_block(&hours, None, parse_ts("2026-11-01T10:00:59Z").expect("ts")).expect("59s");
    assert_eq!(at_59.remaining_mins, 300);
    assert_eq!(at_59.burn_usd_per_hour, None);

    // At 60 s elapsed, rates appear; at 1 h elapsed with $2.00, burn=$2.00/h, projected=$10.00.
    let at_60 =
        active_block(&hours, None, parse_ts("2026-11-01T10:01:00Z").expect("ts")).expect("60s");
    assert!(at_60.burn_usd_per_hour.is_some());

    let at_1h = active_block(
        &hours,
        Some(10.0),
        parse_ts("2026-11-01T11:00:00Z").expect("ts"),
    )
    .expect("1h");
    assert_eq!(at_1h.elapsed_mins, 60);
    assert_eq!(at_1h.remaining_mins, 240);
    assert_eq!(at_1h.replies, 2);
    assert_eq!(at_1h.tokens, 1_000);
    assert_eq!(at_1h.input_usd_est, 2.0);
    assert_eq!(at_1h.unpriced_replies, 0);
    assert_eq!(at_1h.burn_usd_per_hour, Some(2.0));
    assert_eq!(at_1h.projected_input_usd_est, Some(10.0));

    // Last second of block is still active (1 min remaining).
    let at_end =
        active_block(&hours, None, parse_ts("2026-11-01T14:59:59Z").expect("ts")).expect("end");
    assert_eq!(at_end.remaining_mins, 1);
}

#[test]
fn status_snapshot_aggregates_groups_and_cache_hit_ratio() {
    let mut m = super::Models::new(std::rc::Rc::new(crate::prices::Prices::bundled()));
    let empty = m.status_snapshot(None, parse_ts("2026-11-01T11:00:00Z").expect("ts"));
    assert_eq!(empty.replies, 0);
    assert_eq!(empty.cache_hit_pct, None);
    assert_eq!(empty.block, None);

    m.groups.insert(
        (
            "main",
            crate::scan::CompactId::from_str("m"),
            crate::scan::CompactId::from_str("(none)"),
            crate::scan::CompactId::from_str("(none)"),
        ),
        group(2, [100, 100, 700, 50], (100_000.0, 1_500_000.0), 1),
    );
    let snap = m.status_snapshot(None, parse_ts("2026-11-01T11:00:00Z").expect("ts"));
    assert_eq!(snap.replies, 2);
    assert_eq!(snap.total_tokens, 950);
    assert_eq!(snap.cache_hit_pct, Some(77.8));
    assert_eq!(snap.input_usd_est, 1.5);
    assert_eq!(snap.unpriced_replies, 1);

    let priced = m.status_snapshot(Some(20.0), parse_ts("2026-11-01T11:00:00Z").expect("ts"));
    assert_eq!(priced.input_usd_est, 2.0);
    assert_eq!(priced.unpriced_replies, 0);
}
