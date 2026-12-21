//! Cache-bust and cache-rebuild reason detection, prior cache-read baseline tracking,
//! 1-hour TTL ROI and token-% vs dollar-% divergence for Claude Code transcripts.

use std::collections::{BTreeMap, HashSet};

use jiff::SignedDuration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{name_of, tool_uses};
use crate::report::{Opts, Table, median, ratio};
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

const REASON_COLUMNS: [&str; 9] = [
    "scope",
    "reason",
    "rebuilds",
    "abnormal_rebuilds",
    "rebuilt_tokens",
    "median_baseline_tokens",
    "write_usd_est",
    "penalty_usd_est",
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

/// Attributed reason for any cache rebuild, keeping unproven cases explicitly unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MissReason {
    ModelChange,
    SystemOrToolsChange,
    MidHistoryEdit,
    Ttl5mExpiry,
    Ttl1hExpiry,
    UnknownWithinTtl,
    Unknown,
}

impl MissReason {
    fn label(self) -> &'static str {
        match self {
            Self::ModelChange => "model change",
            Self::SystemOrToolsChange => "system / prompt / tools change",
            Self::MidHistoryEdit => "mid-history edit / rewind",
            Self::Ttl5mExpiry => "5m ttl expiry (> 5m to 60m)",
            Self::Ttl1hExpiry => "ttl expiry (> 60m)",
            Self::UnknownWithinTtl => "unknown (within ttl)",
            Self::Unknown => "unknown",
        }
    }

    fn is_api_driven(self) -> bool {
        matches!(
            self,
            Self::ModelChange | Self::SystemOrToolsChange | Self::MidHistoryEdit
        )
    }

    fn is_unknown(self) -> bool {
        matches!(self, Self::UnknownWithinTtl | Self::Unknown)
    }
}

/// Inputs from one decoded Claude reply for cache-bust and miss-reason attribution.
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
    pub read_mult: f64,
    pub price: Option<f64>,
    pub fresh: bool,
    pub one_hour_session: bool,
    pub one_hour_write: bool,
    pub ttl_known: bool,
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

/// Aggregated cache rebuilds for one `(scope, reason)` pair, with prior-read baselines.
#[derive(Default)]
struct ReasonRow {
    bust: BustRow,
    abnormal: u64,
    baselines: Vec<u64>,
}

impl ReasonRow {
    fn add(
        &mut self,
        rebuilt: u64,
        read: u64,
        baseline: Option<u64>,
        write_mult: f64,
        read_mult: f64,
        price: Option<f64>,
    ) {
        self.bust.add(rebuilt, write_mult, read_mult, price);
        if let Some(base) = baseline {
            self.baselines.push(base);
            if is_abnormal_rebuild(rebuilt, read, base) {
                self.abnormal += 1;
            }
        }
    }
}

fn is_abnormal_rebuild(rebuilt: u64, read: u64, baseline: u64) -> bool {
    rebuilt.saturating_mul(2) >= baseline || read.saturating_mul(2) <= baseline
}

/// Tracks cache rebuild reasons, sub-TTL busts, prior cache-read baselines and token vs dollar shares.
#[derive(Default)]
pub(super) struct Tracker {
    last_shape: Option<String>,
    last_shape_digest: Option<[u8; 32]>,
    last_prompt_snapshot: Option<[u8; 32]>,
    last_msg_count: Option<usize>,
    seen_uuids: HashSet<CompactId>,
    pending_seen_uuids: Vec<CompactId>,
    prev_reply_uuids: Vec<CompactId>,
    tool_load_since_reply: bool,
    system_change_since_reply: bool,
    mid_edit_since_reply: bool,
    session_warm_reads: Vec<u64>,
    window_baseline_reads: Vec<u64>,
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
    reasons: BTreeMap<(&'static str, MissReason), ReasonRow>,
}

impl Tracker {
    pub(super) fn begin(&mut self) {
        self.last_shape = None;
        self.last_shape_digest = None;
        self.last_prompt_snapshot = None;
        self.last_msg_count = None;
        self.seen_uuids.clear();
        self.pending_seen_uuids.clear();
        self.prev_reply_uuids.clear();
        self.tool_load_since_reply = false;
        self.system_change_since_reply = false;
        self.mid_edit_since_reply = false;
        self.session_warm_reads.clear();
    }

    pub(super) fn on_compaction(&mut self) {
        self.tool_load_since_reply = false;
        self.system_change_since_reply = false;
        self.mid_edit_since_reply = false;
        self.last_msg_count = None;
        self.session_warm_reads.clear();
    }

    /// Inspects non-reply metadata records that explain why a subsequent prefix changed.
    pub(super) fn observe_meta(&mut self, r: &Record<'_>) {
        match r.kind() {
            "api-request-shape" => self.note_shape_record(r.value),
            "api-request" => self.note_api_request(r.value),
            "attachment" => self.note_attachment(r.value),
            "system" => {
                let sub = r.value.get("subtype").and_then(Value::as_str).unwrap_or("");
                self.mid_edit_since_reply |= sub.contains("rewind") || sub.contains("microcompact");
            }
            _ => {}
        }
    }

    fn note_attachment(&mut self, v: &Value) {
        let kind = v
            .pointer("/attachment/type")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "deferred_tools_delta" | "mcp_tools_delta" | "tools_delta" => {
                self.tool_load_since_reply = true;
            }
            "mcp_instructions_delta" => self.system_change_since_reply = true,
            "prompt_snapshot" => self.note_prompt_snapshot(v),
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
        let read_mult = ctx.read_mult;
        if ctx.in_window {
            self.add_total(&ctx, read_mult);
            self.add_ttl_roi(&ctx, read_mult);
            if !ctx.fresh && ctx.rebuilt > 0 {
                self.record_rebuild(&ctx, read_mult);
            }
        }
        self.record_warm_read(&ctx);
        self.pending_seen_uuids.append(&mut self.prev_reply_uuids);
        if let Some(uuid) = ctx.uuid {
            self.prev_reply_uuids.push(uuid);
        }
        self.tool_load_since_reply = ctx.has_tool_load;
        self.system_change_since_reply = false;
        self.mid_edit_since_reply = false;
    }

    fn record_rebuild(&mut self, ctx: &ReplyCtx<'_>, read_mult: f64) {
        let baseline =
            (!self.session_warm_reads.is_empty()).then(|| median(&self.session_warm_reads));
        let reason = self.classify_miss(ctx);
        self.reasons.entry((ctx.scope, reason)).or_default().add(
            ctx.rebuilt,
            ctx.read,
            baseline,
            ctx.write_mult,
            read_mult,
            ctx.price,
        );
        if ctx.gap.is_some_and(|g| {
            g >= SignedDuration::ZERO && g < SignedDuration::from_secs(SUB_TTL_SECS)
        }) {
            let cause = self.classify(ctx);
            self.busts.entry((ctx.scope, cause)).or_default().add(
                ctx.rebuilt,
                ctx.write_mult,
                read_mult,
                ctx.price,
            );
        }
    }

    fn record_warm_read(&mut self, ctx: &ReplyCtx<'_>) {
        if !ctx.fresh && ctx.prev_model.is_some() && ctx.read > 0 && ctx.rebuilt == 0 {
            self.session_warm_reads.push(ctx.read);
            if ctx.in_window {
                self.window_baseline_reads.push(ctx.read);
            }
        }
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
        let mut out = vec![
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
        ];
        out.extend(self.reason_summary());
        out
    }

    fn reason_summary(&self) -> Vec<(String, Value)> {
        let sum_if = |pred: fn(MissReason) -> bool| -> u64 {
            self.reasons
                .iter()
                .filter(|((_, r), _)| pred(*r))
                .map(|(_, row)| row.bust.count)
                .sum()
        };
        let abnormal: u64 = self.reasons.values().map(|r| r.abnormal).sum();
        let baseline =
            (!self.window_baseline_reads.is_empty()).then(|| median(&self.window_baseline_reads));
        vec![
            ("median_prior_cache_read_tokens".to_owned(), json!(baseline)),
            ("abnormal_rebuilds".to_owned(), json!(abnormal)),
            (
                "api_driven_rebuilds".to_owned(),
                json!(sum_if(MissReason::is_api_driven)),
            ),
            (
                "ttl_5m_expiry_rebuilds".to_owned(),
                json!(sum_if(|r| r == MissReason::Ttl5mExpiry)),
            ),
            (
                "ttl_1h_expiry_rebuilds".to_owned(),
                json!(sum_if(|r| r == MissReason::Ttl1hExpiry)),
            ),
            (
                "unknown_rebuilds".to_owned(),
                json!(sum_if(MissReason::is_unknown)),
            ),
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

    pub(super) fn reasons_table(&self, opts: &Opts) -> Table {
        let mut rows: Vec<_> = self
            .reasons
            .iter()
            .map(|(&key, r)| format_reason_row(key, r, opts.usd_per_mtok))
            .collect();
        rows.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut table = Table::new("Cache rebuild reasons", REASON_COLUMNS.to_vec());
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

    fn note_shape_record(&mut self, v: &Value) {
        self.note_shape(v.get("shapeHash").and_then(Value::as_str));
        if let Some(shape) = v.get("shape").filter(|s| !s.is_null()) {
            let digest = json_sha256(shape);
            if self.last_shape_digest.is_some_and(|prev| prev != digest) {
                self.tool_load_since_reply = true;
            }
            self.last_shape_digest = Some(digest);
        }
    }

    fn note_shape(&mut self, id: Option<&str>) {
        let Some(id) = id else {
            return;
        };
        if self.last_shape.as_deref().is_some_and(|prev| prev != id) {
            self.tool_load_since_reply = true;
            self.last_shape_digest = None;
        }
        self.last_shape = Some(id.to_owned());
    }

    fn note_prompt_snapshot(&mut self, v: &Value) {
        let Some(prompt) = v
            .pointer("/attachment/systemPrompt")
            .filter(|p| !p.is_null())
        else {
            return;
        };
        let digest = json_sha256(prompt);
        if self.last_prompt_snapshot.is_some_and(|prev| prev != digest) {
            self.system_change_since_reply = true;
        }
        self.last_prompt_snapshot = Some(digest);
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

    fn classify_miss(&mut self, ctx: &ReplyCtx<'_>) -> MissReason {
        if ctx.prev_model.is_some_and(|pm| pm != ctx.model) {
            return MissReason::ModelChange;
        }
        if self.tool_load_since_reply || self.system_change_since_reply {
            return MissReason::SystemOrToolsChange;
        }
        if self.mid_edit_since_reply || self.has_seen_parent(ctx.parent_uuid.as_ref()) {
            return MissReason::MidHistoryEdit;
        }
        let Some(gap) = ctx.gap.filter(|&g| g >= SignedDuration::ZERO) else {
            return MissReason::Unknown;
        };
        if gap <= SignedDuration::from_secs(SUB_TTL_SECS) {
            MissReason::UnknownWithinTtl
        } else if gap <= SignedDuration::from_secs(ONE_HOUR_SECS) {
            if ctx.one_hour_session {
                MissReason::UnknownWithinTtl
            } else if ctx.ttl_known {
                MissReason::Ttl5mExpiry
            } else {
                MissReason::Unknown
            }
        } else {
            MissReason::Ttl1hExpiry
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
        if ctx.one_hour_session || ctx.one_hour_write || read_mult >= 1.0 {
            return;
        }
        let in_ttl_band = ctx.gap.is_some_and(|g| {
            g > SignedDuration::from_secs(SUB_TTL_SECS)
                && g < SignedDuration::from_secs(ONE_HOUR_SECS)
        });
        let non_ttl_bust = self.tool_load_since_reply
            || self.system_change_since_reply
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

fn format_reason_row(
    key: (&'static str, MissReason),
    r: &ReasonRow,
    rate: Option<f64>,
) -> (f64, u64, (&'static str, MissReason), Vec<Value>) {
    let write_usd = r.bust.write_usd(rate);
    let penalty_usd = r.bust.penalty_usd(rate);
    let baseline = (!r.baselines.is_empty()).then(|| median(&r.baselines));
    let row = vec![
        json!(key.0),
        json!(key.1.label()),
        json!(r.bust.count),
        json!(r.abnormal),
        json!(r.bust.rebuilt),
        json!(baseline),
        round_cents(write_usd),
        round_cents(penalty_usd),
        json!(r.bust.unpriced_for(rate)),
    ];
    (penalty_usd.unwrap_or(-1.0), r.bust.rebuilt, key, row)
}

fn json_sha256(v: &Value) -> [u8; 32] {
    Sha256::digest(v.to_string().as_bytes()).into()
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

/// Note explaining sub-TTL cache busts, rebuild reasons, baselines and token-vs-dollar divergence.
pub(super) const BUST_NOTE: &str = "Sub-TTL cache busts (< 5 min) flag replies that rebuilt cached tokens less than 5 minutes after the previous reply, before the shortest cache lifetime can expire, classified from transcript metadata into model swap, tool load / schema change (changed request shape, deferred tool delta, ToolSearch or plan-mode switch), mid-history edit / rewind (reduced api-request keep, rewind/microcompact system record or earlier parentUuid) or proxy or prefix change. Cache rebuild reasons classify every in-window rebuild into API/input-driven causes (model change, system / prompt / tools change including changed api-request-shape, prompt_snapshot or tool/instruction deltas, or mid-history edit / rewind), 5m ttl expiry (> 5m to 60m on confirmed 5-minute cache sessions), ttl expiry (> 60m, past the 1-hour extended lifetime), unknown (within ttl) when timing rules out expiry but recorded fields do not prove the cause, or unknown when timing or cache-lifetime splits cannot prove expiry. Median prior cache read tokens (by nearest rank) measures warm cache reads across in-window replies; abnormal rebuilds count rebuilds where rebuilt tokens reach at least half of, or cache reads drop to at most half of, the session's median prior cache-read baseline (warm replies since session start or last compaction). Penalty usd est subtracts what warm cache reads would have cost at each model's cache read multiplier from write usd est; bust token share vs bust usd share and usd to token ratio show how cache-weighted dollars diverge from raw token share. The 1-hour TTL ROI lines (ttl 1h avoidable rebuilds, saved usd est, extra write usd est, net usd est) estimate whether moving 5-minute cache sessions to 1-hour TTL would save more on 5-to-60-minute idle rebuilds than the extra 0.75x write premium costs; positive net favours 1-hour TTL.";

/// Extra transcript lines needed for cache-bust and miss-reason attribution.
pub(super) fn wants_meta(line: &str) -> bool {
    line.contains("\"api-request\"")
        || line.contains("\"api-request-shape\"")
        || line.contains("\"deferred_tools_delta\"")
        || line.contains("\"mcp_tools_delta\"")
        || line.contains("\"tools_delta\"")
        || line.contains("\"mcp_instructions_delta\"")
        || line.contains("\"prompt_snapshot\"")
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
            read_mult: 0.1,
            price: Some(3.0),
            fresh: false,
            one_hour_session: one_hour,
            one_hour_write: one_hour,
            ttl_known: true,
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
        // Exclude the first 1h write and a later 5m write in that session too.
        t.on_reply(ReplyCtx {
            one_hour_session: false,
            ..reply(Some(600), 1_000_000, 1_000_000, true)
        });
        t.on_reply(ReplyCtx {
            one_hour_session: true,
            ..reply(Some(600), 1_000_000, 1_000_000, false)
        });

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

    fn meta(v: &Value) -> Record<'_> {
        Record {
            value: v,
            in_window: true,
        }
    }

    #[test]
    fn miss_reason_distinguishes_api_ttl_tiers_and_explicit_unknowns() {
        let mut t = Tracker::default();
        // API/input: model swap beats long gap; system/prompt/tools and mid-history edit also win.
        let mut swapped = reply(Some(7200), 100_000, 100_000, false);
        swapped.prev_model = Some("claude-opus-4-6");
        t.on_reply(swapped);
        t.observe_meta(&meta(
            &json!({"type": "attachment", "attachment": {"type": "mcp_instructions_delta"}}),
        ));
        t.on_reply(reply(Some(600), 100_000, 100_000, false));
        t.mid_edit_since_reply = true;
        t.on_reply(reply(Some(600), 100_000, 100_000, false));
        // Within 5m TTL (including exact 300s) and within 1h TTL (including exact 3600s) -> unknown (within ttl).
        t.on_reply(reply(Some(300), 100_000, 100_000, false));
        t.on_reply(reply(Some(3600), 100_000, 100_000, true));
        // Confirmed 5m TTL in (300s, 3600s] -> 5m ttl expiry; > 3600s -> ttl expiry (> 60m).
        t.on_reply(reply(Some(301), 100_000, 100_000, false));
        t.on_reply(reply(Some(3600), 100_000, 100_000, false));
        t.on_reply(reply(Some(3601), 100_000, 100_000, true));
        // Unprovable cases: missing gap, negative clock skew and 5m-60m gap without TTL split.
        t.on_reply(reply(None, 100_000, 100_000, false));
        t.on_reply(reply(Some(-1), 100_000, 100_000, false));
        let mut unsplit = reply(Some(600), 100_000, 100_000, false);
        unsplit.ttl_known = false;
        t.on_reply(unsplit);

        let summary: BTreeMap<String, Value> = t.summary(&Opts::default()).into_iter().collect();
        assert_eq!(summary["api_driven_rebuilds"], json!(3));
        assert_eq!(summary["ttl_5m_expiry_rebuilds"], json!(2));
        assert_eq!(summary["ttl_1h_expiry_rebuilds"], json!(1));
        assert_eq!(summary["unknown_rebuilds"], json!(5));
        assert_eq!(summary["median_prior_cache_read_tokens"], Value::Null);
        assert_eq!(summary["abnormal_rebuilds"], json!(0));
        let table = t.reasons_table(&Opts {
            limit: 20,
            ..Opts::default()
        });
        assert_eq!(table.rows.len(), 7);
    }

    #[test]
    fn baseline_median_measures_abnormal_drops_and_resets_on_compaction() {
        let mut t = Tracker::default();
        // Pre-window warm read feeds session baseline without entering report window baseline.
        let mut pre = reply(Some(10), 1_000, 0, false);
        pre.in_window = false;
        pre.read = 100_000;
        t.on_reply(pre);
        for r in [120_000, 140_000] {
            let mut warm = reply(Some(10), 1_000, 0, false);
            warm.read = r;
            t.on_reply(warm);
        }
        // Session baseline = median([100k, 120k, 140k]) = 120k.
        // Minor rebuild (rebuilt 20k < 60k, read 100k > 60k): NOT abnormal.
        let mut minor = reply(Some(10), 20_000, 20_000, false);
        minor.read = 100_000;
        t.on_reply(minor);
        // Abnormal by rebuilt >= 50% baseline (rebuilt 60k, read 80k).
        let mut big_rebuild = reply(Some(600), 60_000, 60_000, false);
        big_rebuild.read = 80_000;
        t.on_reply(big_rebuild);
        // Abnormal by read <= 50% baseline (rebuilt 10k, read 50k).
        let mut low_read = reply(Some(3601), 10_000, 10_000, false);
        low_read.read = 50_000;
        t.on_reply(low_read);
        // Compaction clears session baseline, so next rebuild without warm read has null baseline.
        t.on_compaction();
        t.on_reply(reply(Some(3601), 50_000, 50_000, false));

        let opts = Opts {
            limit: 20,
            ..Opts::default()
        };
        let summary: BTreeMap<String, Value> = t.summary(&opts).into_iter().collect();
        // In-window warm reads = [120k, 140k] -> nearest-rank median = 120k.
        assert_eq!(summary["median_prior_cache_read_tokens"], json!(120_000));
        assert_eq!(summary["abnormal_rebuilds"], json!(2));
        let rows = t.reasons_table(&opts).rows;
        assert_eq!(rows.len(), 3);
        // UnknownWithinTtl had 1 minor rebuild at baseline 120k (abnormal = 0).
        let minor_row = rows
            .iter()
            .find(|r| r[1] == json!("unknown (within ttl)"))
            .expect("minor row");
        assert_eq!(minor_row[3], json!(0));
        assert_eq!(minor_row[5], json!(120_000));
    }

    #[test]
    fn shape_digest_and_prompt_snapshot_detect_only_real_changes() {
        let mut t = Tracker::default();
        // Missing/null systemPrompt, initial prompt_snapshot and identical repeat do not trigger.
        t.observe_meta(&meta(
            &json!({"type": "attachment", "attachment": {"type": "prompt_snapshot"}}),
        ));
        t.observe_meta(&meta(
            &json!({"type": "attachment", "attachment": {"type": "other_attachment"}}),
        ));
        t.observe_meta(&meta(
            &json!({"type": "attachment", "attachment": {"type": "prompt_snapshot", "systemPrompt": ["v1"]}}),
        ));
        t.observe_meta(&meta(
            &json!({"type": "attachment", "attachment": {"type": "prompt_snapshot", "systemPrompt": ["v1"]}}),
        ));
        assert!(!t.system_change_since_reply);
        // Mutated systemPrompt triggers system_change_since_reply.
        t.observe_meta(&meta(
            &json!({"type": "attachment", "attachment": {"type": "prompt_snapshot", "systemPrompt": ["v2"]}}),
        ));
        assert!(t.system_change_since_reply);
        t.begin();
        assert!(!t.system_change_since_reply);

        // Hashless api-request-shape ignores null and identical repeats, and detects mutation.
        t.observe_meta(&meta(&json!({"type": "api-request-shape", "shape": null})));
        t.observe_meta(&meta(
            &json!({"type": "api-request-shape", "shape": {"system": ["a"], "tools": []}}),
        ));
        t.observe_meta(&meta(
            &json!({"type": "api-request-shape", "shape": {"system": ["a"], "tools": []}}),
        ));
        assert!(!t.tool_load_since_reply);
        t.observe_meta(&meta(
            &json!({"type": "api-request-shape", "shape": {"system": ["b"], "tools": []}}),
        ));
        assert!(t.tool_load_since_reply);
        assert!(wants_meta(r#"{"attachment":{"type":"prompt_snapshot"}}"#));
        assert!(wants_meta(
            r#"{"attachment":{"type":"mcp_instructions_delta"}}"#
        ));
    }

    #[test]
    fn fresh_and_first_reply_reads_do_not_pollute_warm_baseline() {
        let mut t = Tracker::default();
        // First reply with a partial read (prev_model = None) must not seed the warm baseline.
        let mut first = reply(None, 5_000, 0, false);
        first.prev_model = None;
        first.read = 15_000;
        t.on_reply(first);
        // Post-compaction or post-skip fresh reply with a partial read must not seed it either.
        let mut post_skip = reply(Some(30), 0, 0, false);
        post_skip.fresh = true;
        post_skip.read = 20_000;
        t.on_reply(post_skip);
        // Subsequent rebuild still has no prior warm baseline (null, not abnormal).
        t.on_reply(reply(Some(30), 20_000, 20_000, false));

        let opts = Opts {
            limit: 20,
            ..Opts::default()
        };
        let summary: BTreeMap<String, Value> = t.summary(&opts).into_iter().collect();
        assert_eq!(summary["median_prior_cache_read_tokens"], Value::Null);
        assert_eq!(summary["abnormal_rebuilds"], json!(0));
        let row = &t.reasons_table(&opts).rows[0];
        assert_eq!(row[5], Value::Null);
    }
}
