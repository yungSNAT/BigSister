//! Cache writes of each Claude reply, split into new context and a rebuild of what the
//! previous reply had cached, with the rebuild's likely cause.

use std::collections::{BTreeMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use super::cache_bust::{self, ReplyCtx};
use crate::report::{Opts, Section, Table, ratio};
use crate::scan::{
    Agent, CompactId, Detector, Record, Session, SlimCacheCreation, SlimRecord, SlimUsage,
};
use crate::time::parse_ts;

/// Why a reply wrote to the cache, in report order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    /// The session's first reply, which has no earlier cache.
    First,
    /// Context the previous reply had not cached: the new turn, or all of a reply's writes
    /// after a compaction or a reply that does not read.
    New,
    /// Rebuilt after a gap longer than the cache's lifetime.
    Idle,
    /// Rebuilt on another model than the previous reply's, which has its own cache.
    Switch,
    /// Rebuilt for any other reason, such as a changed prefix.
    Other,
}

impl Cause {
    fn label(self) -> &'static str {
        match self {
            Cause::First => "first reply",
            Cause::New => "new context",
            Cause::Idle => "rebuilt after idle gap",
            Cause::Switch => "rebuilt after model switch",
            Cause::Other => "rebuilt otherwise",
        }
    }
}

/// Cache writes of one scope and cause.
#[derive(Default, Clone, Copy)]
struct Writes {
    replies: u64,
    tokens: u64,
    /// The tokens, each times its write price multiplier.
    weighted: f64,
    /// The weighted tokens of priced replies, each times its model's input price per
    /// million tokens.
    weighted_usd: f64,
    unpriced: u64,
}

impl Writes {
    fn add(&mut self, tokens: u64, multiplier: f64, usd_per_mtok: Option<f64>) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "token counts stay far below 2^52"
        )]
        let weighted = tokens as f64 * multiplier;
        // shortcut: sums saturate; with each count at most MAX_COUNT, that takes more than
        // 2^24 replies of a row, each claiming over a trillion tokens.
        self.replies += 1;
        self.tokens = self.tokens.saturating_add(tokens);
        self.weighted += weighted;
        match usd_per_mtok {
            Some(usd) => self.weighted_usd += weighted * usd,
            None => self.unpriced = self.unpriced.saturating_add(tokens),
        }
    }
}

/// What the previous reply of the session left cached.
struct Previous {
    /// Tokens it read from and wrote to the cache: the prefix cached after it.
    read: u64,
    write: u64,
    model: String,
    at: Timestamp,
}

/// The cache's lifetimes: 5 minutes by default, an hour once a reply writes at that
/// lifetime.
const FIVE_MINUTES: i64 = 5 * 60;
const ONE_HOUR: i64 = 60 * 60;
/// Write prices as multiples of the uncached input price, by lifetime.
const WRITE_5M: f64 = 1.25;
const WRITE_1H: f64 = 2.0;

/// Cache writes by scope and cause.
#[derive(Default)]
pub struct Cache {
    from_file: bool,
    previous: Option<Previous>,
    /// Whether a reply of the session so far wrote at the 1-hour lifetime.
    one_hour: bool,
    /// Whether the session's active cache lifetime (5m vs 1h) is proven by recorded splits.
    ttl_known: bool,
    /// Whether the next reply's writes are all new context: a compaction came after the
    /// previous reply, or a reply did not read.
    fresh: bool,
    /// A reply that did not read since the previous reply, by its message id
    /// if it has one, and whether it is in the window: unless a later block of the same
    /// reply is readable, the chain breaks and the reply counts as skipped.
    unreadable: Option<(Option<CompactId>, bool)>,
    /// The message ids of the session's replies so far.
    ids: HashSet<CompactId>,
    /// The price the scan gave for the reply about to be recorded.
    price: Option<f64>,
    /// Whether the session had a reply in the window, and one rebuilt after an idle gap.
    counted: bool,
    idle: bool,
    writes: BTreeMap<(&'static str, Cause), Writes>,
    sessions: BTreeMap<&'static str, u64>,
    sessions_idle: u64,
    /// Replies in the window none of whose records reads as a [`Reply`].
    skipped: u64,
    /// Replies counted in the window whose usage records no split by lifetime.
    without_split: u64,
    busts: cache_bust::Tracker,
}

/// A reply's cache usage.
pub(super) struct Usage {
    pub(super) uncached_input: u64,
    pub(super) read: u64,
    pub(super) write: u64,
    /// The write price multiplier, weighted by the tokens written at each lifetime.
    pub(super) multiplier: f64,
    five_minute: bool,
    one_hour: bool,
    /// Whether the reply records its split by lifetime.
    pub(super) split: bool,
}

/// A Claude reply as this section reads it. Every field is required, but for the split
/// by lifetime: a reply whose record lacks one, or holds null or another type, is skipped.
struct Reply<'a> {
    /// `message.id`: Claude Code writes a record for each block of a reply.
    id: &'a str,
    /// `message.model`.
    model: &'a str,
    /// `timestamp`, which measures the gap since the previous reply.
    at: Timestamp,
    /// `message.usage`: `cache_read_input_tokens`, `cache_creation_input_tokens`, and
    /// `cache_creation`'s `ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens`,
    /// each an integer from 0 to [`MAX_COUNT`]. A usage without the `cache_creation` key,
    /// as an API response may lack it, has no split, and its writes are priced at the
    /// 5-minute rate, the lower.
    usage: Usage,
}

/// A record as a section reads it, with replies read as `R`.
pub(super) enum Entry<'a, R> {
    /// A `system` record of subtype `compact_boundary`.
    Compaction,
    Reply(R),
    /// A reply that does not read as an `R`, with its `message.id` if that is a string.
    Skipped(Option<&'a str>),
    /// Any other record, including a synthetic reply.
    Other,
}

/// The largest token count read, 2^40: far more than any context holds, and small
/// enough that token sums stay exact.
const MAX_COUNT: u64 = 1 << 40;

/// Reads a record, a reply with `reply`: with `reply`, the one place a section that uses
/// it reads transcript JSON.
pub(super) fn read<'a, R>(
    r: &Record<'a>,
    reply: impl FnOnce(&'a Value) -> Result<R, &'static str>,
) -> Entry<'a, R> {
    let v = r.value;
    let model = v.pointer("/message/model").and_then(Value::as_str);
    match r.kind() {
        "system" if v.get("subtype").and_then(Value::as_str) == Some("compact_boundary") => {
            Entry::Compaction
        }
        "assistant" if model != Some("<synthetic>") => reply(v).map_or_else(
            |_| Entry::Skipped(v.pointer("/message/id").and_then(Value::as_str)),
            Entry::Reply,
        ),
        _ => Entry::Other,
    }
}

/// `object`'s `key`, which `read` must accept; else the key, naming the field.
pub(super) fn field<'a, T>(
    object: &'a Value,
    key: &'static str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<T, &'static str> {
    object.get(key).and_then(read).ok_or(key)
}

pub(super) fn object(v: &Value) -> Option<&Value> {
    v.is_object().then_some(v)
}

pub(super) fn count(v: &Value) -> Option<u64> {
    v.as_u64().filter(|&n| n <= MAX_COUNT)
}

/// A reply record read as a [`Reply`], or the name of a field that does not read.
fn read_reply(v: &Value) -> Result<Reply<'_>, &'static str> {
    let message = field(v, "message", object)?;
    Ok(Reply {
        id: field(message, "id", Value::as_str)?,
        model: field(message, "model", Value::as_str)?,
        at: field(v, "timestamp", |t| t.as_str().and_then(parse_ts))?,
        usage: read_usage(field(message, "usage", object)?)?,
    })
}

fn decode_slim_reply<'a>(
    d: &'a crate::scan::SlimAssistant,
    model: Option<&'a str>,
) -> Result<Reply<'a>, &'static str> {
    if !d.message_is_object {
        return Err("message");
    }
    let id = d.msg_id.as_ref().ok_or("id")?.as_str();
    let model = model.ok_or("model")?;
    let at = d.timestamp.ok_or("timestamp")?;
    let usage = read_slim_usage(d.usage.as_ref().ok_or("usage")?)?;
    Ok(Reply {
        id,
        model,
        at,
        usage,
    })
}

/// A `message.usage` object's cache counts, as [`Reply`] describes them.
pub(super) fn read_usage(usage: &Value) -> Result<Usage, &'static str> {
    let split = match usage.get("cache_creation") {
        None => None,
        Some(_) => {
            let split = field(usage, "cache_creation", object)?;
            let five = field(split, "ephemeral_5m_input_tokens", count)?;
            Some((five, field(split, "ephemeral_1h_input_tokens", count)?))
        }
    };
    build_usage(
        usage.get("input_tokens").and_then(count).unwrap_or(0),
        field(usage, "cache_read_input_tokens", count)?,
        field(usage, "cache_creation_input_tokens", count)?,
        split,
    )
}

pub(super) fn read_slim_usage(usage: &SlimUsage) -> Result<Usage, &'static str> {
    let bound = |opt: crate::scan::OptU64| opt.as_u64().filter(|&n| n <= MAX_COUNT);
    let split = match usage.cache_creation {
        SlimCacheCreation::Missing => None,
        SlimCacheCreation::Invalid => return Err("cache_creation"),
        SlimCacheCreation::Present { five, hour } => Some((
            bound(five).ok_or("ephemeral_5m_input_tokens")?,
            bound(hour).ok_or("ephemeral_1h_input_tokens")?,
        )),
    };
    build_usage(
        bound(usage.input).unwrap_or(0),
        bound(usage.cache_read).ok_or("cache_read_input_tokens")?,
        bound(usage.cache_write).ok_or("cache_creation_input_tokens")?,
        split,
    )
}

fn build_usage(
    uncached_input: u64,
    read: u64,
    write: u64,
    split: Option<(u64, u64)>,
) -> Result<Usage, &'static str> {
    let (five, hour) = split.unwrap_or((0, 0));
    let both = five + hour;
    #[expect(
        clippy::cast_precision_loss,
        reason = "token counts stay far below 2^52"
    )]
    let multiplier = if both > 0 {
        (five as f64 * WRITE_5M + hour as f64 * WRITE_1H) / both as f64
    } else {
        WRITE_5M
    };
    Ok(Usage {
        uncached_input,
        read,
        write,
        multiplier,
        five_minute: five > 0,
        one_hour: hour > 0,
        split: split.is_some(),
    })
}

fn cache_wants(_s: &Session, line: &str) -> bool {
    line.contains("\"assistant\"")
        || line.contains("\"compact_boundary\"")
        || cache_bust::wants_meta(line)
}

impl Detector for Cache {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Claude]
    }

    fn wants(&self, s: &Session, line: &str) -> bool {
        cache_wants(s, line)
    }

    fn scans_whole_file(&self) -> bool {
        true
    }

    fn prefilter(&self) -> Option<crate::scan::Prefilter> {
        Some(crate::scan::Prefilter::Exact(cache_wants))
    }

    fn allows_claude_pruning(&self) -> bool {
        true
    }

    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        use crate::scan::claude_bits as b;
        Some((b::ASSISTANT_Q | b::COMPACT_Q | b::CACHE_META, 0))
    }

    fn begin(&mut self, _s: &Session) {
        self.previous = None;
        self.one_hour = false;
        self.ttl_known = false;
        self.fresh = false;
        self.unreadable = None;
        self.ids.clear();
        self.price = None;
        self.counted = false;
        self.idle = false;
        self.busts.begin();
    }

    fn end(&mut self, s: &Session) {
        self.skip();
        if self.counted {
            *self.sessions.entry(s.scope()).or_default() += 1;
        }
        if self.idle {
            self.sessions_idle += 1;
        }
    }

    fn read_by(&mut self, _s: &Session, usd_per_mtok: Option<f64>, _in_window: bool) {
        self.price = usd_per_mtok;
    }

    fn record(&mut self, s: &Session, r: &Record<'_>) {
        // The scan gives a reply's price just before the reply, and none for a copy.
        let price = self.price.take();
        let reply = match read(r, read_reply) {
            Entry::Compaction => {
                self.fresh = true;
                self.busts.on_compaction();
                return;
            }
            Entry::Other => {
                self.busts.observe_meta(r);
                return;
            }
            Entry::Skipped(id) => {
                // A later block of a reply already counted or skipped adds nothing.
                let id = id.map(CompactId::from_str);
                if !id.as_ref().is_some_and(|id| self.ids.contains(id)) {
                    self.unreadable(id, r.in_window);
                }
                return;
            }
            Entry::Reply(reply) => reply,
        };
        let reply_id = CompactId::from_str(reply.id);
        if !self.ids.insert(reply_id.clone()) {
            self.busts.observe_extra_block(r);
            return;
        }
        let uuid = r
            .value
            .get("uuid")
            .and_then(Value::as_str)
            .map(CompactId::from_str);
        let parent_uuid = r
            .value
            .get("parentUuid")
            .and_then(Value::as_str)
            .map(CompactId::from_str);
        self.apply_reply(
            s,
            &reply_id,
            &reply,
            AppliedReplyMeta {
                in_window: r.in_window,
                price,
                uuid,
                parent_uuid,
                has_tool_load: cache_bust::has_tool_load_call(r),
            },
        );
    }

    fn record_slim(&mut self, s: &Session, r: &SlimRecord<'_>) {
        let price = self.price.take();
        let d = r.data;
        if !d.is_assistant {
            return;
        }
        let model = d.model.as_ref().map(CompactId::as_str);
        if model == Some("<synthetic>") {
            return;
        }
        let decoded = decode_slim_reply(d, model);
        let reply = match decoded {
            Ok(reply) => reply,
            Err(_) => {
                if !d.msg_id.as_ref().is_some_and(|id| self.ids.contains(id)) {
                    self.unreadable(d.msg_id.clone(), r.in_window);
                }
                return;
            }
        };
        let reply_id = d.msg_id.as_ref().expect("validated above");
        if !self.ids.insert(reply_id.clone()) {
            self.busts.observe_extra_block_id(d.uuid.clone(), false);
            return;
        }
        self.apply_reply(
            s,
            reply_id,
            &reply,
            AppliedReplyMeta {
                in_window: r.in_window,
                price,
                uuid: d.uuid.clone(),
                parent_uuid: d.parent_uuid.clone(),
                has_tool_load: false,
            },
        );
    }

    fn section(&self, opts: &Opts) -> Section {
        let total = self
            .writes
            .values()
            .map(|w| w.tokens)
            .fold(0, u64::saturating_add);
        let idle = || {
            self.writes
                .iter()
                .filter(|((_, c), _)| *c == Cause::Idle)
                .map(|(_, w)| w)
        };
        let idle_tokens = idle().map(|w| w.tokens).fold(0, u64::saturating_add);
        Section {
            name: "cache",
            title: "cache writes: new context, and rebuilds of what the previous reply had cached (Claude)",
            summary: vec![
                (
                    "sessions".to_owned(),
                    json!(self.sessions.values().sum::<u64>()),
                ),
                ("write_tokens".to_owned(), json!(total)),
                (
                    "idle_rebuilds".to_owned(),
                    json!(idle().map(|w| w.replies).sum::<u64>()),
                ),
                (
                    "sessions_with_idle_rebuilds".to_owned(),
                    json!(self.sessions_idle),
                ),
                ("idle_rebuild_share".to_owned(), ratio(idle_tokens, total)),
                ("replies_skipped".to_owned(), json!(self.skipped)),
                (
                    "replies_without_split".to_owned(),
                    json!(self.without_split),
                ),
            ]
            .into_iter()
            .chain(self.busts.summary(opts))
            .collect(),
            tables: vec![
                self.table(opts),
                self.busts.table(opts),
                self.busts.reasons_table(opts),
            ],
            notes: notes(opts),
        }
    }
}

/// The input price dollars are reckoned from: the `--usd-per-mtok` rate, or the reply's
/// model's price in the `--prices` file, fetched prices or the bundled prices.
pub(super) fn input_price(opts: &Opts) -> String {
    match (opts.usd_per_mtok, &opts.prices_source) {
        (Some(rate), _) => {
            format!("US${rate} per million tokens, the rate given with --usd-per-mtok")
        }
        (None, Some(source)) => {
            format!("the uncached input price of the reply's model in {source}")
        }
        (None, None) => format!(
            "the uncached input price of the reply's model, from prices bundled with this release and read on {}",
            crate::prices::READ
        ),
    }
}

/// The section's notes.
fn notes(opts: &Opts) -> Vec<String> {
    let price = input_price(opts);
    vec![
        "Each reply's cache writes (cache_creation_input_tokens) are measured. Rebuilt tokens are an estimate of what was cached again: of the tokens the previous reply in the session left cached (its cache reads and writes), those this reply did not read, up to what it wrote. They assume each reply extends the previous one's prompt, as Claude Code's replies in one file do; the rest of a reply's writes are new context, and a reply after a compaction, or after a reply none of whose records holds every field this section reads, writes new context only. Such replies count as skipped (replies skipped) and add to no total, so with any skipped the totals are a floor.".to_owned(),
        "A rebuild follows an idle gap when the time between the 2 replies exceeds the cache's lifetime: 1 hour once a reply of the session has written 1-hour cache, otherwise 5 minutes. Otherwise it follows a model switch when the model changed, and is rebuilt otherwise when neither holds, as after a rewind or a changed prefix.".to_owned(),
        cache_bust::BUST_NOTE.to_owned(),
        format!("Dollars (write usd est) estimate what the writes cost, not what could have been saved: the tokens at the cache write price, 1.25 times the input price for 5-minute writes and 2 times for 1-hour writes, split as the reply records (1.25 times when its split is 0 at both lifetimes, or when it records no split at all, as replies without split do: their 1-hour writes, if any, are priced as 5-minute ones, so dollars stay a floor; nor do they set the 1-hour lifetime, so in a session of them a gap of 5 to 60 minutes counts as idle even if the cache lived an hour), where the input price is {price}. For Claude, a warm cache would have read rebuilt tokens at a tenth of the input price or less. BigSister applies write premiums and estimates savings from switching to a 1-hour cache only for Claude models. Other models have no cache price unless --prices or --usd-per-mtok supplies one. That rate applies equally to reads and writes. An illustration, not a bill."),
    ]
}

impl Cache {
    pub(crate) fn new(prices: &crate::prices::Prices) -> Self {
        Self {
            from_file: prices.basis() == "prices_file",
            ..Self::default()
        }
    }

    /// Unrounded total sub-TTL cache-bust penalty USD, or `None` if non-finite.
    pub(crate) fn exact_sub_ttl_penalty_usd(&self, rate: Option<f64>) -> Option<f64> {
        self.busts.total_penalty_usd(rate)
    }

    /// Why `reply` wrote to the cache, and how many of its writes rebuilt what the
    /// previous reply had cached.
    fn cause(&self, reply: &Reply<'_>) -> (Cause, u64) {
        if self.fresh {
            return (Cause::New, 0);
        }
        let Some(p) = &self.previous else {
            return (Cause::First, 0);
        };
        let ttl = if self.one_hour {
            ONE_HOUR
        } else {
            FIVE_MINUTES
        };
        let u = &reply.usage;
        let cause = if reply.at.duration_since(p.at) > SignedDuration::from_secs(ttl) {
            Cause::Idle
        } else if p.model != reply.model {
            Cause::Switch
        } else {
            Cause::Other
        };
        // What the previous reply left cached and this one did not read, without overflow.
        let left = if p.read >= u.read {
            (p.read - u.read).saturating_add(p.write)
        } else {
            p.write.saturating_sub(u.read - p.read)
        };
        (cause, u.write.min(left))
    }

    /// Whether the pending unreadable reply has message id `id`: a later block of it.
    fn pending(&self, id: Option<&CompactId>) -> bool {
        self.unreadable
            .as_ref()
            .is_some_and(|(bad, _)| bad.is_some() && bad.as_ref() == id)
    }

    /// Counts the pending unreadable reply, if any, as skipped when it is in the window,
    /// so that any later block of it is ignored, and says whether there was one.
    fn skip(&mut self) -> bool {
        let Some((id, in_window)) = self.unreadable.take() else {
            return false;
        };
        self.ids.extend(id);
        self.skipped += u64::from(in_window);
        self.ttl_known &= self.one_hour;
        true
    }

    /// Notes a reply with message id `id`, if it has one, that does not read. After an
    /// earlier such reply other than this one, the chain is broken whatever follows.
    fn unreadable(&mut self, id: Option<CompactId>, in_window: bool) {
        if self.pending(id.as_ref()) {
            return;
        }
        if self.skip() {
            self.fresh = true;
        }
        self.unreadable = Some((id, in_window));
    }

    /// Notes a reply with message id `id` that reads. After an unreadable reply other than
    /// this one, what the previous reply left cached is unknown, so nothing counts as
    /// rebuilt.
    fn mark_readable(&mut self, id: &CompactId) {
        if self.pending(Some(id)) {
            self.unreadable = None;
        } else if self.skip() {
            self.fresh = true;
        }
    }

    fn apply_reply(
        &mut self,
        s: &Session,
        reply_id: &CompactId,
        reply: &Reply<'_>,
        meta: AppliedReplyMeta,
    ) {
        self.mark_readable(reply_id);
        let (cause, rebuilt) = self.cause(reply);
        let u = &reply.usage;
        let (write_mult, read_mult, price) =
            super::models::cache_rates(reply.model, u, meta.price, self.from_file);
        self.busts.on_reply(ReplyCtx {
            scope: s.scope(),
            in_window: meta.in_window,
            model: reply.model,
            prev_model: self.previous.as_ref().map(|p| p.model.as_str()),
            gap: self
                .previous
                .as_ref()
                .map(|p| reply.at.duration_since(p.at)),
            uncached_input: u.uncached_input,
            read: u.read,
            write: u.write,
            rebuilt,
            write_mult,
            read_mult,
            price,
            fresh: self.fresh,
            one_hour_session: self.one_hour,
            one_hour_write: u.one_hour,
            ttl_known: self.ttl_known,
            uuid: meta.uuid,
            parent_uuid: meta.parent_uuid,
            has_tool_load: meta.has_tool_load,
        });
        if meta.in_window {
            self.counted = true;
            self.without_split += u64::from(!u.split);
            let scope = s.scope();
            if cause == Cause::First {
                self.add(scope, Cause::First, u.write, write_mult, price);
            } else {
                self.add(scope, Cause::New, u.write - rebuilt, write_mult, price);
                self.add(scope, cause, rebuilt, write_mult, price);
                self.idle |= cause == Cause::Idle && rebuilt > 0;
            }
        }
        self.fresh = false;
        self.set_previous(u, reply);
    }

    fn set_previous(&mut self, u: &Usage, reply: &Reply<'_>) {
        if u.one_hour {
            self.one_hour = true;
            self.ttl_known = true;
        } else if u.five_minute {
            self.ttl_known = true;
        } else if u.write > 0 && !self.one_hour {
            self.ttl_known = false;
        }
        if let Some(prev) = self.previous.as_mut() {
            prev.read = u.read;
            prev.write = u.write;
            if prev.model != reply.model {
                prev.model.clear();
                prev.model.push_str(reply.model);
            }
            prev.at = reply.at;
        } else {
            self.previous = Some(Previous {
                read: u.read,
                write: u.write,
                model: reply.model.to_owned(),
                at: reply.at,
            });
        }
    }

    /// The table by scope and cause, with dollars at the bundled prices or the given rate.
    fn table(&self, opts: &Opts) -> Table {
        let mut table = Table::new(
            "By scope and cause",
            vec![
                "scope",
                "cause",
                "replies",
                "write_tokens",
                "write_usd_est",
                "unpriced_tokens",
            ],
        );
        table.rows = self
            .writes
            .iter()
            .map(|((scope, cause), w)| {
                let (usd, unpriced) = match opts.usd_per_mtok {
                    Some(rate) => (w.weighted * rate, 0),
                    None => (w.weighted_usd, w.unpriced),
                };
                vec![
                    json!(scope),
                    json!(cause.label()),
                    json!(w.replies),
                    json!(w.tokens),
                    json!((usd / 1e4).round() / 100.0),
                    json!(unpriced),
                ]
            })
            .collect();
        table.truncate(opts.limit);
        table
    }

    fn add(
        &mut self,
        scope: &'static str,
        cause: Cause,
        tokens: u64,
        write_mult: f64,
        price: Option<f64>,
    ) {
        // A reply with no writes of this cause leaves no row behind.
        if tokens == 0 {
            return;
        }
        self.writes
            .entry((scope, cause))
            .or_default()
            .add(tokens, write_mult, price);
    }
}

struct AppliedReplyMeta {
    in_window: bool,
    price: Option<f64>,
    uuid: Option<CompactId>,
    parent_uuid: Option<CompactId>,
    has_tool_load: bool,
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
