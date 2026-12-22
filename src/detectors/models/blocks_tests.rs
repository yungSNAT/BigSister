use std::collections::BTreeMap;

use serde_json::json;

use super::blocks::{BLOCK_HOURS, block_table, format_utc_hour, hour_floor, rolling_blocks};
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
