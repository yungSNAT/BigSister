//! Rolling 5-hour UTC billing-window aggregation for `models --by-block`.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::json;

use super::report::group_table;
use super::{Group, NONE};
use crate::report::{Opts, Table};

/// Length of one rolling billing window, in whole UTC hours.
pub(crate) const BLOCK_HOURS: i64 = 5;

/// Seconds in one UTC hour.
pub(crate) const SECS_PER_HOUR: i64 = 3600;

/// UTC hour index containing `ts` (floor to whole hour).
pub(super) fn hour_floor(ts: Timestamp) -> i64 {
    ts.as_second().div_euclid(SECS_PER_HOUR)
}

impl Group {
    /// Adds every count and weighted cost from `other` into `self`.
    pub(super) fn merge(&mut self, other: &Self) {
        self.replies = self.replies.saturating_add(other.replies);
        self.input = self.input.saturating_add(other.input);
        self.write = self.write.saturating_add(other.write);
        self.read = self.read.saturating_add(other.read);
        self.output = self.output.saturating_add(other.output);
        self.cost.weighted += other.cost.weighted;
        self.cost.weighted_usd += other.cost.weighted_usd;
        self.unpriced = self.unpriced.saturating_add(other.unpriced);
    }
}

/// Clusters UTC hour-bucketed replies into rolling 5-hour billing windows, earliest first,
/// placing unreadable-time replies (`None`) last.
pub(super) fn rolling_blocks(hours: &BTreeMap<Option<i64>, Group>) -> Vec<(Option<i64>, Group)> {
    let mut out: Vec<(Option<i64>, Group)> = Vec::new();
    for (&hour, group) in hours {
        let Some(h) = hour else {
            continue;
        };
        match out.last_mut() {
            Some((Some(start), acc)) if h < *start + BLOCK_HOURS => acc.merge(group),
            _ => out.push((Some(h), group.clone())),
        }
    }
    if let Some(none) = hours.get(&None) {
        out.push((None, none.clone()));
    }
    out
}

/// Formats UTC hour index `hour` as `YYYY-MM-DDTHH:00Z`, or `(none)` if out of range.
pub(super) fn format_utc_hour(hour: i64) -> String {
    hour.checked_mul(SECS_PER_HOUR)
        .and_then(|secs| Timestamp::from_second(secs).ok())
        .map_or_else(
            || NONE.to_owned(),
            |ts| {
                ts.to_zoned_datetime(TimeZone::UTC)
                    .strftime("%Y-%m-%dT%H:00Z")
                    .to_string()
            },
        )
}

/// The rolling 5-hour UTC billing blocks, latest first, so `--limit` keeps the latest.
pub(super) fn block_table(hours: &BTreeMap<Option<i64>, Group>, opts: &Opts) -> Table {
    let blocks = rolling_blocks(hours);
    let all = Opts {
        limit: usize::MAX,
        ..opts.clone()
    };
    let groups = blocks.iter().map(|(start, g)| {
        let (s, e) = start.map_or_else(
            || (NONE.to_owned(), NONE.to_owned()),
            |h| (format_utc_hour(h), format_utc_hour(h + BLOCK_HOURS)),
        );
        (vec![json!(s), json!(e)], g)
    });
    let mut table = group_table(
        "By 5-hour UTC billing block, latest first",
        &["block_start", "block_end"],
        groups,
        &all,
    );
    table.rows.sort_by(|a, b| b[0].as_str().cmp(&a[0].as_str()));
    table.truncate(opts.limit);
    table
}
