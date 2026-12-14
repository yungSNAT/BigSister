//! Sub-TTL (< 5 minute) cache-bust detection, cause attribution and token-% vs dollar-%
//! divergence for Claude Code transcripts.

use std::collections::{BTreeMap, HashSet};

use jiff::SignedDuration;

use serde_json::{Value, json};

use super::models::read_multiplier;
use super::{name_of, tool_uses};
use crate::report::{Opts, Table, ratio};
use crate::scan::{CompactId, Record};

/// Threshold below which a cache rebuild cannot be explained by the 5-minute TTL.
const SUB_TTL_SECS: i64 = 5 * 60;
/// Upper bound of idle gaps that a 1-hour cache TTL would have survived.
const ONE_HOUR_SECS: i64 = 60 * 60;
/// Extra write-price multiplier (2.0 - 1.25) paid when moving 5-minute writes to 1-hour TTL.
const TTL_1H_PREMIUM: f64 = 0.75;

/// Tool calls that load new tool definitions or swap modes and can invalidate a prefix.
const BUST_COLUMNS: [&str; 10] = [
    "scope",
    "cause",
    "busts",
    "rebuilt_tokens",
    "bust_token_share",
    "write_usd_est",
    "penalty_usd_est",
    "bust_usd_share",
    "usd_to_token_ratio",
    "unpriced_tokens",
];

const TOOL_LOAD_CALLS: [&str; 3] = ["ToolSearch", "ExitPlanMode", "EnterPlanMode"];

/// Likely cause of a sub-TTL (< 5 min) cache bust, in report order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BustCause {
    ModelSwap,
    ToolLoad,
    MidHistoryEdit,
    ProxyOrPrefix,
}

impl BustCause {
    fn label(self) -> &'static str {
        match self {
            BustCause::ModelSwap => "model swap",
            BustCause::ToolLoad => "tool load / schema change",
            BustCause::MidHistoryEdit => "mid-history edit / rewind",
            BustCause::ProxyOrPrefix => "proxy or prefix change",
        }
    }
}

/// Inputs from one decoded Claude reply for sub-TTL cache-bust attribution.
pub(super) struct ReplyCtx<'a> {
    pub scope: &'static str,
    pub in_window: bool,
    pub model: &'a str,
    pub prev_model: Option<&'a str>,
    pub gap: Option<SignedDuration>,
    pub uncached_input: u64,
    pub read: u64,
    pub write: u64,
    pub rebuilt: u64,
    pub write_mult: f64,
    pub price: Option<f64>,
    pub fresh: bool,
    pub one_hour_session: bool,
    pub one_hour_write: bool,
    pub uuid: Option<CompactId>,
    pub parent_uuid: Option<CompactId>,
    pub has_tool_load: bool,
}

/// Aggregated sub-TTL cache busts for one `(scope, cause)` pair.
#[derive(Default, Clone, Copy)]
struct BustRow {
    count: u64,
    rebuilt: u64,
    priced_rebuilt: u64,
    write_mtok: f64,
    write_usd: f64,
    warm_mtok: f64,
    warm_usd: f64,
    unpriced: u64,
}

impl BustRow {
    fn add(&mut self, rebuilt: u64, write_mult: f64, read_mult: f64, price: Option<f64>) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "token counts stay far below 2^52"
        )]
        let mtok = rebuilt as f64 / 1e6;
        let write_m = mtok * write_mult;
        let warm_m = mtok * read_mult;
        self.count += 1;
        self.rebuilt = self.rebuilt.saturating_add(rebuilt);
        self.write_mtok += write_m;
        self.warm_mtok += warm_m;
        match price {
            Some(usd) => {
                self.priced_rebuilt = self.priced_rebuilt.saturating_add(rebuilt);
                self.write_usd += write_m * usd;
                self.warm_usd += warm_m * usd;
            }
            None => self.unpriced = self.unpriced.saturating_add(rebuilt),
        }
    }

    fn write_usd(&self, rate: Option<f64>) -> Option<f64> {
        let v = rate.map_or(self.write_usd, |r| self.write_mtok * r);
        v.is_finite().then_some(v)
    }

    fn penalty_usd(&self, rate: Option<f64>) -> Option<f64> {
        let write = self.write_usd(rate)?;
        let warm = rate.map_or(self.warm_usd, |r| self.warm_mtok * r);
        let diff = write - warm;
        (warm.is_finite() && diff.is_finite()).then(|| diff.max(0.0))
    }

    fn unpriced_for(&self, rate: Option<f64>) -> u64 {
        if rate.is_some() { 0 } else { self.unpriced }
    }

    fn priced_rebuilt_for(&self, rate: Option<f64>) -> u64 {
        if rate.is_some() {
            self.rebuilt
        } else {
            self.priced_rebuilt
        }
    }
}

/// Tracks sub-TTL cache busts and total input token vs dollar shares across sessions.
#[derive(Default)]
pub(super) struct Tracker {
    last_shape: Option<String>,
    last_msg_count: Option<usize>,
    seen_uuids: HashSet<CompactId>,
    pending_seen_uuids: Vec<CompactId>,
    prev_reply_uuids: Vec<CompactId>,
    tool_load_since_reply: bool,
    mid_edit_since_reply: bool,
    total_input: u64,
    priced_input: u64,
    total_mtok: f64,
    total_usd: f64,
    ttl_1h_avoidable_rebuilds: u64,
    ttl_1h_extra_mtok: f64,
    ttl_1h_extra_usd: f64,
    ttl_1h_saved_mtok: f64,
    ttl_1h_saved_usd: f64,
    busts: BTreeMap<(&'static str, BustCause), BustRow>,
}

impl Tracker {
    pub(super) fn begin(&mut self) {
        self.last_shape = None;
        self.last_msg_count = None;
        self.seen_uuids.clear();
        self.pending_seen_uuids.clear();
        self.prev_reply_uuids.clear();
        self.tool_load_since_reply = false;
        self.mid_edit_since_reply = false;
    }

    pub(super) fn on_compaction(&mut self) {
        self.tool_load_since_reply = false;
        self.mid_edit_since_reply = false;
        self.last_msg_count = None;
    }

    /// Inspects non-reply metadata records that explain why a subsequent prefix changed.
    pub(super) fn observe_meta(&mut self, r: &Record<'_>) {
        match r.kind() {
            "api-request-shape" => {
                self.note_shape(r.value.get("shapeHash").and_then(Value::as_str))
            }
            "api-request" => self.note_api_request(r.value),
            "attachment" => {
                let kind = r
                    .value
                    .pointer("/attachment/type")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.tool_load_since_reply |= matches!(
                    kind,
                    "deferred_tools_delta" | "mcp_tools_delta" | "tools_delta"
                );
            }
            "system" => {
                let sub = r.value.get("subtype").and_then(Value::as_str).unwrap_or("");
                self.mid_edit_since_reply |= sub.contains("rewind") || sub.contains("microcompact");
            }
            _ => {}
        }
    }

    /// Records tool-load calls and UUIDs on extra blocks of an already-counted reply.
    pub(super) fn observe_extra_block(&mut self, r: &Record<'_>) {
        let uuid = r
            .value
            .get("uuid")
            .and_then(Value::as_str)
            .map(CompactId::from_str);
        self.observe_extra_block_id(uuid, has_tool_load_call(r));
    }

    pub(super) fn observe_extra_block_id(&mut self, uuid: Option<CompactId>, has_tool_load: bool) {
        if let Some(uuid) = uuid {
            self.prev_reply_uuids.push(uuid);
        }
        if has_tool_load {
            self.tool_load_since_reply = true;
        }
    }

    pub(super) fn on_reply(&mut self, ctx: ReplyCtx<'_>) {
        let read_mult = read_multiplier(ctx.model);
        if ctx.in_window {
            self.add_total(&ctx, read_mult);
            self.add_ttl_roi(&ctx, read_mult);
            if !ctx.fresh
                && ctx.rebuilt > 0
                && ctx.gap.is_some_and(|g| {
                    g >= SignedDuration::ZERO && g < SignedDuration::from_secs(SUB_TTL_SECS)
                })
            {
                let cause = self.classify(&ctx);
                self.busts.entry((ctx.scope, cause)).or_default().add(
                    ctx.rebuilt,
                    ctx.write_mult,
                    read_mult,
                    ctx.price,
                );
            }
        }
        self.pending_seen_uuids.append(&mut self.prev_reply_uuids);
        if let Some(uuid) = ctx.uuid {
            self.prev_reply_uuids.push(uuid);
        }
        self.tool_load_since_reply = ctx.has_tool_load;
        self.mid_edit_since_reply = false;
    }

    pub(super) fn total_penalty_usd(&self, rate: Option<f64>) -> Option<f64> {
        sum_finite(self.busts.values().map(|b| b.penalty_usd(rate)))
    }

    pub(super) fn summary(&self, opts: &Opts) -> Vec<(String, Value)> {
        let count: u64 = self.busts.values().map(|b| b.count).sum();
        let rebuilt: u64 = self
            .busts
            .values()
            .map(|b| b.rebuilt)
            .fold(0, u64::saturating_add);
        let write_usd = sum_finite(self.busts.values().map(|b| b.write_usd(opts.usd_per_mtok)));
        let penalty_usd = self.total_penalty_usd(opts.usd_per_mtok);
        let total_usd = self.total_usd(opts.usd_per_mtok);
        let ttl_saved = self.ttl_1h_saved_usd(opts.usd_per_mtok);
        let ttl_extra = self.ttl_1h_extra_usd(opts.usd_per_mtok);
        let ttl_net = ttl_saved.zip(ttl_extra).map(|(s, e)| s - e);
        vec![
            ("sub_ttl_busts".to_owned(), json!(count)),
            ("sub_ttl_bust_tokens".to_owned(), json!(rebuilt)),
            (
                "sub_ttl_bust_token_share".to_owned(),
                ratio(rebuilt, self.total_input),
            ),
            (
                "sub_ttl_bust_usd_share".to_owned(),
                float_ratio(write_usd, total_usd),
            ),
            (
                "sub_ttl_bust_penalty_usd_est".to_owned(),
                round_cents(penalty_usd),
            ),
            (
                "ttl_1h_avoidable_rebuilds".to_owned(),
                json!(self.ttl_1h_avoidable_rebuilds),
            ),
            ("ttl_1h_saved_usd_est".to_owned(), round_cents(ttl_saved)),
            (
                "ttl_1h_extra_write_usd_est".to_owned(),
                round_cents(ttl_extra),
            ),
            ("ttl_1h_net_usd_est".to_owned(), round_cents(ttl_net)),
        ]
    }

    pub(super) fn table(&self, opts: &Opts) -> Table {
        let total_usd = self.total_usd(opts.usd_per_mtok);
        let mut rows: Vec<_> = self
            .busts
            .iter()
            .map(|(&key, b)| self.format_row(key, b, opts.usd_per_mtok, total_usd))
            .collect();
        rows.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut table = Table::new("Sub-TTL cache busts (< 5 min)", BUST_COLUMNS.to_vec());
        table.rows = rows.into_iter().map(|(_, _, _, r)| r).collect();
        table.truncate(opts.limit);
        table
    }

    fn format_row(
        &self,
        key: (&'static str, BustCause),
        b: &BustRow,
        rate: Option<f64>,
        total_usd: Option<f64>,
    ) -> (f64, u64, (&'static str, BustCause), Vec<Value>) {
        let write_usd = b.write_usd(rate);
        let penalty_usd = b.penalty_usd(rate);
        let row = vec![
            json!(key.0),
            json!(key.1.label()),
            json!(b.count),
            json!(b.rebuilt),
            ratio(b.rebuilt, self.total_input),
            round_cents(write_usd),
            round_cents(penalty_usd),
            float_ratio(write_usd, total_usd),
            divergence(
                b.priced_rebuilt_for(rate),
                self.total_priced_input(rate),
                write_usd,
                total_usd,
            ),
            json!(b.unpriced_for(rate)),
        ];
        (penalty_usd.unwrap_or(-1.0), b.rebuilt, key, row)
    }

    fn note_shape(&mut self, id: Option<&str>) {
        let Some(id) = id else {
            return;
        };
        if self.last_shape.as_deref().is_some_and(|prev| prev != id) {
            self.tool_load_since_reply = true;
        }
        self.last_shape = Some(id.to_owned());
    }

    fn note_api_request(&mut self, v: &Value) {
        if let Some(shape) = v.get("shapeHash").and_then(Value::as_str) {
            self.note_shape(Some(shape));
        }
        if let Some(keep) = v
            .get("keep")
            .and_then(Value::as_u64)
            .and_then(|k| usize::try_from(k).ok())
        {
            if self.last_msg_count.is_some_and(|prev| keep < prev) {
                self.mid_edit_since_reply = true;
            }
            let tail = v.get("tail").and_then(Value::as_array).map_or(0, Vec::len);
            self.last_msg_count = Some(keep.saturating_add(tail));
        }
    }

    fn classify(&mut self, ctx: &ReplyCtx<'_>) -> BustCause {
        if ctx.prev_model.is_some_and(|pm| pm != ctx.model) {
            BustCause::ModelSwap
        } else if self.tool_load_since_reply {
            BustCause::ToolLoad
        } else if self.mid_edit_since_reply || self.has_seen_parent(ctx.parent_uuid.as_ref()) {
            BustCause::MidHistoryEdit
        } else {
            BustCause::ProxyOrPrefix
        }
    }

    fn has_seen_parent(&mut self, parent: Option<&CompactId>) -> bool {
        let Some(p) = parent else {
            return false;
        };
        if !self.pending_seen_uuids.is_empty() {
            self.seen_uuids.extend(self.pending_seen_uuids.drain(..));
        }
        self.seen_uuids.contains(p)
    }

    fn add_total(&mut self, ctx: &ReplyCtx<'_>, read_mult: f64) {
        let sum = ctx
            .uncached_input
            .saturating_add(ctx.read)
            .saturating_add(ctx.write);
        self.total_input = self.total_input.saturating_add(sum);
        #[expect(
            clippy::cast_precision_loss,
            reason = "token counts stay far below 2^52"
        )]
        let mtok = (ctx.uncached_input as f64
            + ctx.write as f64 * ctx.write_mult
            + ctx.read as f64 * read_mult)
            / 1e6;
        self.total_mtok += mtok;
        if let Some(usd) = ctx.price {
            self.priced_input = self.priced_input.saturating_add(sum);
            self.total_usd += mtok * usd;
        }
    }

    fn total_priced_input(&self, rate: Option<f64>) -> u64 {
        if rate.is_some() {
            self.total_input
        } else {
            self.priced_input
        }
    }

    fn total_usd(&self, rate: Option<f64>) -> Option<f64> {
        let v = rate.map_or(self.total_usd, |r| self.total_mtok * r);
        v.is_finite().then_some(v)
    }

    fn add_ttl_roi(&mut self, ctx: &ReplyCtx<'_>, read_mult: f64) {
        if ctx.one_hour_session || ctx.one_hour_write {
            return;
        }
        let in_ttl_band = ctx.gap.is_some_and(|g| {
            g > SignedDuration::from_secs(SUB_TTL_SECS)
                && g < SignedDuration::from_secs(ONE_HOUR_SECS)
        });
        let non_ttl_bust = self.tool_load_since_reply
            || self.mid_edit_since_reply
            || self.has_seen_parent(ctx.parent_uuid.as_ref());
        let avoided = if !ctx.fresh
            && ctx.rebuilt > 0
            && in_ttl_band
            && !non_ttl_bust
            && ctx.prev_model.is_none_or(|pm| pm == ctx.model)
        {
            self.ttl_1h_avoidable_rebuilds += 1;
            #[expect(
                clippy::cast_precision_loss,
                reason = "token counts stay far below 2^52"
            )]
            let saved_m = (ctx.rebuilt as f64 / 1e6) * (ctx.write_mult - read_mult).max(0.0);
            self.ttl_1h_saved_mtok += saved_m;
            if let Some(usd) = ctx.price {
                self.ttl_1h_saved_usd += saved_m * usd;
            }
            ctx.rebuilt
        } else {
            0
        };
        let remaining_writes = ctx.write.saturating_sub(avoided);
        if remaining_writes > 0 {
            #[expect(
                clippy::cast_precision_loss,
                reason = "token counts stay far below 2^52"
            )]
            let extra_m = (remaining_writes as f64 / 1e6) * TTL_1H_PREMIUM;
            self.ttl_1h_extra_mtok += extra_m;
            if let Some(usd) = ctx.price {
                self.ttl_1h_extra_usd += extra_m * usd;
            }
        }
    }

    fn ttl_1h_saved_usd(&self, rate: Option<f64>) -> Option<f64> {
        let v = rate.map_or(self.ttl_1h_saved_usd, |r| self.ttl_1h_saved_mtok * r);
        v.is_finite().then_some(v)
    }

    fn ttl_1h_extra_usd(&self, rate: Option<f64>) -> Option<f64> {
        let v = rate.map_or(self.ttl_1h_extra_usd, |r| self.ttl_1h_extra_mtok * r);
        v.is_finite().then_some(v)
    }
}

fn sum_finite(mut iter: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let total = iter.try_fold(0.0_f64, |acc, v| Some(acc + v?))?;
    total.is_finite().then_some(total)
}

pub(super) fn has_tool_load_call(r: &Record<'_>) -> bool {
    tool_uses(r).any(|b| TOOL_LOAD_CALLS.contains(&name_of(b)))
}

fn round_cents(usd: Option<f64>) -> Value {
    let Some(scaled) = usd
        .filter(|v| v.is_finite())
        .map(|v| v * 100.0)
        .filter(|v| v.is_finite())
    else {
        return Value::Null;
    };
    let r = scaled.round() / 100.0;
    json!(if r == 0.0 { 0.0 } else { r })
}

fn float_ratio(num: Option<f64>, den: Option<f64>) -> Value {
    let Some((n, d)) = num
        .zip(den)
        .filter(|&(n, d)| n.is_finite() && d.is_finite() && d > 0.0)
    else {
        return Value::Null;
    };
    round_cents(Some(n / d))
}

fn divergence(
    rebuilt: u64,
    total_input: u64,
    write_usd: Option<f64>,
    total_usd: Option<f64>,
) -> Value {
    let Some((w, t)) = write_usd.zip(total_usd).filter(|&(w, t)| {
        rebuilt > 0 && total_input > 0 && w.is_finite() && t.is_finite() && w > 0.0 && t > 0.0
    }) else {
        return Value::Null;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "token counts stay far below 2^52"
    )]
    let token_share = rebuilt as f64 / total_input as f64;
    round_cents(Some((w / t) / token_share))
}

/// Note explaining the sub-TTL cache-bust table and token-vs-dollar divergence.
pub(super) const BUST_NOTE: &str = "Sub-TTL cache busts (< 5 min) flag replies that rebuilt cached tokens less than 5 minutes after the previous reply, before the shortest cache lifetime can expire, classified from transcript metadata into model swap, tool load / schema change (changed request shape, deferred tool delta, ToolSearch or plan-mode switch), mid-history edit / rewind (reduced api-request keep, rewind/microcompact system record or earlier parentUuid) or proxy or prefix change. Penalty usd est subtracts what warm cache reads would have cost at each model's cache read multiplier from write usd est; bust token share vs bust usd share and usd to token ratio show how cache-weighted dollars diverge from raw token share. The 1-hour TTL ROI lines (ttl 1h avoidable rebuilds, saved usd est, extra write usd est, net usd est) estimate whether moving 5-minute cache sessions to 1-hour TTL would save more on 5-to-60-minute idle rebuilds than the extra 0.75x write premium costs; positive net favours 1-hour TTL.";

/// Extra transcript lines needed for sub-TTL cache-bust attribution.
pub(super) fn wants_meta(line: &str) -> bool {
    line.contains("\"api-request\"")
        || line.contains("\"api-request-shape\"")
        || line.contains("\"deferred_tools_delta\"")
        || line.contains("\"mcp_tools_delta\"")
        || line.contains("\"tools_delta\"")
        || line.contains("\"rewind")
        || line.contains("\"microcompact")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(gap_secs: Option<i64>, write: u64, rebuilt: u64, one_hour: bool) -> ReplyCtx<'static> {
        ReplyCtx {
            scope: "session",
            in_window: true,
            model: "claude-sonnet-4-6",
            prev_model: Some("claude-sonnet-4-6"),
            gap: gap_secs.map(SignedDuration::from_secs),
            uncached_input: 0,
            read: 0,
            write,
            rebuilt,
            write_mult: if one_hour { 2.0 } else { 1.25 },
            price: Some(3.0),
            fresh: false,
            one_hour_session: one_hour,
            one_hour_write: one_hour,
            uuid: None,
            parent_uuid: None,
            has_tool_load: false,
        }
    }

    #[test]
    fn ttl_1h_roi_distinguishes_avoidable_rebuilds_from_keep_5m_and_1h_sessions() {
        let mut t = Tracker::default();
        // 1M 5m write entirely rebuilt at 10-min gap -> avoided write pays $0 extra, saves 1.15 * $3 = $3.45.
        t.on_reply(reply(Some(600), 1_000_000, 1_000_000, false));
        // Partial rebuild: 1M written, 400k rebuilt -> 600k new writes pay 0.75 * $3 = $1.35; 400k saved = $1.38.
        t.on_reply(reply(Some(600), 1_000_000, 400_000, false));
        // Boundaries: exactly 300s and exactly 3600s are NOT avoidable (1M each pays $2.25 extra).
        t.on_reply(reply(Some(300), 1_000_000, 1_000_000, false));
        t.on_reply(reply(Some(3600), 1_000_000, 1_000_000, false));
        // Non-TTL invalidation (tool load) at 10-min gap is NOT avoidable.
        t.tool_load_since_reply = true;
        t.on_reply(reply(Some(600), 1_000_000, 1_000_000, false));
        // 1h session is excluded from 5m->1h switching ROI.
        t.on_reply(reply(Some(600), 1_000_000, 1_000_000, true));

        let opts = Opts::default();
        let summary: BTreeMap<String, Value> = t.summary(&opts).into_iter().collect();
        assert_eq!(summary["ttl_1h_avoidable_rebuilds"], json!(2));
        // Saved: (1.0 + 0.4) * 1.15 * $3 = $4.83.
        assert_eq!(summary["ttl_1h_saved_usd_est"], json!(4.83));
        // Extra: (0.0 + 0.6 + 1.0 + 1.0 + 1.0) * 0.75 * $3 = 3.6 * 2.25 = $8.10.
        assert_eq!(summary["ttl_1h_extra_write_usd_est"], json!(8.1));
        assert_eq!(summary["ttl_1h_net_usd_est"], json!(-3.27));

        let rate_opts = Opts {
            usd_per_mtok: Some(10.0),
            ..Opts::default()
        };
        let rated: BTreeMap<String, Value> = t.summary(&rate_opts).into_iter().collect();
        assert_eq!(rated["ttl_1h_saved_usd_est"], json!(16.1));
        assert_eq!(rated["ttl_1h_extra_write_usd_est"], json!(27.0));
        assert_eq!(rated["ttl_1h_net_usd_est"], json!(-10.9));
    }
}
