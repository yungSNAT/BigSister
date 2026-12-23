//! Rolling 5-hour UTC billing-window aggregation for `models --by-block` and `statusline`.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::json;

use super::report::group_table;
use super::{Group, Models, NONE, cents};
use crate::report::{Opts, Table};

/// Length of one rolling billing window, in whole UTC hours.
pub(crate) const BLOCK_HOURS: i64 = 5;

/// Seconds in one UTC hour.
pub(crate) const SECS_PER_HOUR: i64 = 3600;

/// Seconds in one hour as floating-point for burn-rate calculation.
const HOUR_SECS_F64: f64 = 3_600.0;

/// Seconds in one 5-hour billing window as floating-point for projection.
const BLOCK_SECS_F64: f64 = 18_000.0;

/// Active 5-hour UTC billing window containing `now`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ActiveBlock {
    pub start: String,
    pub end: String,
    pub elapsed_mins: i64,
    pub remaining_mins: i64,
    pub replies: u64,
    pub tokens: u64,
    pub input_usd_est: f64,
    pub unpriced_replies: u64,
    pub burn_usd_per_hour: Option<f64>,
    pub projected_input_usd_est: Option<f64>,
}

/// Window totals and active 5-hour billing block for `bigsister statusline`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StatusSnapshot {
    pub replies: u64,
    pub input_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: Option<f64>,
    pub input_usd_est: f64,
    pub unpriced_replies: u64,
    pub block: Option<ActiveBlock>,
}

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
        self.output_usd += other.output_usd;
        self.unpriced_output = self.unpriced_output.saturating_add(other.unpriced_output);
        self.cost.weighted += other.cost.weighted;
        self.cost.weighted_usd += other.cost.weighted_usd;
        self.unpriced = self.unpriced.saturating_add(other.unpriced);
    }

    /// Total recorded tokens across input, cache write, cache read and output.
    fn total_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.write)
            .saturating_add(self.read)
            .saturating_add(self.output)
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
            Some((Some(start), acc)) if h < start.saturating_add(BLOCK_HOURS) => acc.merge(group),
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
            |h| {
                (
                    format_utc_hour(h),
                    format_utc_hour(h.saturating_add(BLOCK_HOURS)),
                )
            },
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

impl Models {
    pub(super) fn totals(&self) -> Group {
        let mut total = Group::default();
        for g in self.groups.values() {
            total.merge(g);
        }
        total
    }

    /// Summarises window totals and the active 5-hour UTC billing block at `now`.
    pub(crate) fn status_snapshot(&self, rate: Option<f64>, now: Timestamp) -> StatusSnapshot {
        let total = self.totals();
        let total_in = total
            .input
            .saturating_add(total.write)
            .saturating_add(total.read);
        let cache_hit_pct = (total_in > 0).then(|| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "token counts stay far below 2^52"
            )]
            let pct = (total.read as f64 / total_in as f64) * 100.0;
            (pct * 10.0).round() / 10.0
        });
        StatusSnapshot {
            replies: total.replies,
            input_tokens: total.input,
            cache_write_tokens: total.write,
            cache_read_tokens: total.read,
            output_tokens: total.output,
            total_tokens: total.total_tokens(),
            cache_hit_pct,
            input_usd_est: cents(total.cost.usd(rate)),
            unpriced_replies: if rate.is_some() { 0 } else { total.unpriced },
            block: active_block(&self.hours, rate, now),
        }
    }
}

/// The rolling 5-hour UTC block containing `now`, if any.
pub(super) fn active_block(
    hours: &BTreeMap<Option<i64>, Group>,
    rate: Option<f64>,
    now: Timestamp,
) -> Option<ActiveBlock> {
    let now_sec = now.as_second();
    let (start_hour, start_sec, end_sec, group) =
        rolling_blocks(hours).into_iter().find_map(|(start, g)| {
            let h = start?;
            let s = h.checked_mul(SECS_PER_HOUR)?;
            let e = h.checked_add(BLOCK_HOURS)?.checked_mul(SECS_PER_HOUR)?;
            (now_sec >= s && now_sec < e).then_some((h, s, e, g))
        })?;
    let elapsed_secs = now_sec - start_sec;
    let remaining_secs = end_sec - now_sec;
    let usd = group.cost.usd(rate);
    let (burn, projected) = block_rates(usd, elapsed_secs);
    Some(ActiveBlock {
        start: format_utc_hour(start_hour),
        end: format_utc_hour(start_hour + BLOCK_HOURS),
        elapsed_mins: elapsed_secs / 60,
        remaining_mins: (remaining_secs + 59) / 60,
        replies: group.replies,
        tokens: group.total_tokens(),
        input_usd_est: cents(usd),
        unpriced_replies: if rate.is_some() { 0 } else { group.unpriced },
        burn_usd_per_hour: burn,
        projected_input_usd_est: projected,
    })
}

/// Hourly burn rate and 5-hour linear projection once at least 60 seconds have elapsed.
fn block_rates(usd: f64, elapsed_secs: i64) -> (Option<f64>, Option<f64>) {
    if elapsed_secs < 60 {
        return (None, None);
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "5-hour window is at most 18000 seconds"
    )]
    let elapsed = elapsed_secs as f64;
    let burn = cents(usd * HOUR_SECS_F64 / elapsed);
    let projected = cents(usd * BLOCK_SECS_F64 / elapsed);
    (Some(burn), Some(projected))
}
