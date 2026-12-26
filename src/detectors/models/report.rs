//! The section's notes, its totals and its tables.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Value, json};

use super::*;
use crate::detectors::cache::input_price;
use crate::prices::Prices;
use crate::report::{Opts, Table, display_path};
use crate::scan::Session;

/// The section's notes.
pub(super) fn notes(opts: &Opts, has_otlp_dropped: bool) -> Vec<String> {
    let price = input_price(opts);
    let mut notes = vec![
        format!("Each reply counts once (the first record of its message.id); synthetic replies are left out, and a reply none of whose records reads whole (a message with an id, a model and a usage whose input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens and, when it has a cache_creation split, ephemeral_5m_input_tokens and ephemeral_1h_input_tokens are integers from 0 to 2^40; a session id; and effort and agent type as text when recorded) counts as skipped (replies skipped) and adds to no total, so with any skipped the totals are a floor. Effort is the reasoning effort the reply records and agent type the subagent type Claude Code records (attributionAgent); {NONE} marks a reply that records neither."),
        format!("Input usd est is an input-side estimate, not spend: uncached input at the input price, cache writes at 1.25 times it (5-minute) or 2 times (1-hour), as the reply records (1.25 times for replies without split, which record none), and cache reads at the model's cache read price, 0.025, 0.05 or 0.1 times the input price as Anthropic's pricing page gave on 22 December 2026, where the input price is {price}. Those multiples are Claude's: another model's cache writes and reads count at its input price, and its replies with either are unpriced unless --prices or --usd-per-mtok gives the price. Output usd est uses each reply's output price and its full prompt size, including cached tokens. Unpriced output tokens are counted separately. --usd-per-mtok changes only the input estimate. Input usd share is each row's part of all rows' input usd est, rounded to 2 places, so shares need not sum to 1. Unpriced replies are those of a model without a price, or of one priced by prompt size whose prompt size is not recorded; dollars and shares leave them out, and replies unpriced and unpriced input tokens (their input, cache write and cache read tokens) count them whatever --limit cuts. An illustration, not a bill."),
        "Each model is ranked at its base input price (its price for the shortest prompt, so a model priced by prompt size ranks the same whatever the prompt), from the bundled prices or the price file's with --prices, whatever --usd-per-mtok gives: a subagent session is on its parent's top model when the cheapest model of its replies in the window costs at least the dearest of its parent session's, so the same model on both sides is on top, and below when cheaper. It is indeterminate when the parent session (the main session whose id its records carry) was not read or had no reply in the window, or it or the subagent had a reply in the window skipped or on a model without a price (a skipped one without a session id, or whose blocks name different sessions, counts against every session its file's records in the window name, and against none, counting only in replies skipped, when no record names one), as such a reply's model may be dearer or cheaper. On top input usd est sums those sessions' input usd est.".to_owned(),
    ];
    if opts.by_branch {
        notes.push(format!("By Git branch (--by-branch) groups the same replies by the gitBranch Claude Code records on each reply, the branch checked out in its working folder when it was written, not the branch its work was later merged to; {NONE} marks a reply that records none, an empty one or one that is not text, and (other) a branch whose name holds characters other than letters, digits and _, -, ., : or / between non-empty parts, or is over 128 characters long. Its dollars are the same estimate as above, rounded to cents in each row, so its total can differ from the first table's by a few cents."));
    }
    if opts.by_folder {
        notes.push("By transcript folder (--by-folder) groups the same replies by the folder each was read from, as the report lists its roots: one row for each folder a --claude-root or --otlp-root gives, or the default folder, so Claude config folders signed in to different accounts can be told apart. bigsister reads no account name, email or id: a folder that 2 accounts used in turn is one row. Its dollars are the same estimate as above, rounded to cents in each row.".to_owned());
    }
    if opts.by_day {
        notes.push(format!("By local day (--by-day) groups the same replies by the day of each reply's recorded time in this machine's time zone (UTC when it cannot be found), latest first, so --limit keeps the latest days; {NONE} marks a reply whose time does not read. Its dollars are the same estimate as above, rounded to cents in each row."));
    }
    if opts.by_block {
        notes.push(format!("By 5-hour block (--by-block) groups the same replies into rolling 5-hour UTC billing windows starting at the UTC hour floor of the first reply after the previous window ended, latest first, so --limit keeps the latest blocks; {NONE} marks replies whose time does not read. Its dollars are the same estimate as above, rounded to cents in each row."));
    }
    if has_otlp_dropped {
        notes.push("OTLP non inference spans counts in-window GenAI spans with a model and token usage whose gen_ai.operation.name is outside chat, generate_content, text_completion and realtime_inference (and not a named execute_tool span), excluding spans without a valid end time; distinct exports sharing non-empty trace and span ids count once. An operation name holding characters other than ASCII letters, digits and _, -, . or :, or over 128 characters, prints as (other).".to_owned());
    }
    notes
}

/// Unrounded aggregate input-side USD and completeness counts for comparison reports.
#[derive(Clone, Copy, Default)]
pub(crate) struct DiffTotals {
    pub input_usd: f64,
    pub unpriced_replies: u64,
    pub skipped_replies: u64,
}

impl Models {
    /// Counts an in-window non-inference OTLP GenAI span by sanitised operation name,
    /// deduplicating across files when both trace and span ids were present.
    pub(super) fn record_otlp_dropped(&mut self, r: &Record<'_>) {
        if !r.in_window {
            return;
        }
        if let Some(id) = r.value.get("id").and_then(Value::as_str)
            && !self.dropped_ids.insert(id.to_owned())
        {
            return;
        }
        let op = printed(
            r.value
                .get("operation")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        *self.otlp_dropped.entry(op).or_default() += 1;
    }

    fn output_usd(&self, ts: Option<Timestamp>, reply: &Reply<'_>, prompt: u64) -> Option<f64> {
        use crate::detectors::codex_usage::TimestampProvenance;
        let prov = ts.map_or(TimestampProvenance::Unknown, |_| TimestampProvenance::Event);
        #[expect(
            clippy::cast_precision_loss,
            reason = "token counts stay far below 2^52"
        )]
        let output = reply.output as f64;
        self.prices
            .output_usd_per_mtok_at(reply.model, ts, prov, reply.one_call.then_some(prompt))
            .map(|rate| output * rate / 1e6)
    }

    /// Counts a unique, in-window reply into its model, branch, day and session totals.
    pub(super) fn record_reply_at(
        &mut self,
        s: &Session,
        ts: Option<Timestamp>,
        reply: &Reply<'_>,
        price: Option<f64>,
    ) {
        let u = &reply.usage;
        let (write_mult, read_mult, price) =
            cache_rates(reply.model, u, price, self.prices.basis() == "prices_file");
        #[expect(
            clippy::cast_precision_loss,
            reason = "token counts stay far below 2^52"
        )]
        let [input, write, read] = [reply.input, u.write, u.read].map(|n| n as f64);
        let inputs = [input, write * write_mult, read * read_mult];
        let prompt = reply.input.saturating_add(u.write).saturating_add(u.read);
        let output_usd = self.output_usd(ts, reply, prompt);
        for (cost, tokens) in self.input_costs.iter_mut().zip(inputs) {
            cost.add(tokens, price);
        }
        let weighted = inputs.iter().sum::<f64>();
        let scope = s.scope();
        let model = printed_str(reply.model);
        let effort = reply.effort.map_or(NONE, printed_str);
        let agent = reply.agent.map_or(NONE, printed_str);
        self.groups
            .entry((
                scope,
                CompactId::from_str(model),
                CompactId::from_str(effort),
                CompactId::from_str(agent),
            ))
            .or_default()
            .add(reply, weighted, price, output_usd);
        self.add_by_branch_and_day(ts, reply, weighted, price, output_usd);
        if let Some((_, _, folder)) = self.folders.last_mut() {
            folder.add(reply, weighted, price, output_usd);
        }
        if price.is_none() {
            self.unpriced_tokens = self.unpriced_tokens.saturating_add(prompt);
        }
        self.without_split += u64::from(!u.split);
        let base = self.prices.base_usd_per_mtok(reply.model);
        self.session(s, reply.session, weighted, price, base);
    }

    pub(super) fn counted_counterpart(&mut self, s: &Session, reply: &Reply<'_>) -> bool {
        if s.agent == Agent::Claude {
            self.overlap
                .note_native(reply.session, reply.model, reply.id, false);
            return false;
        }
        s.agent == Agent::Otlp && self.overlap.skip_export(reply.id, false)
    }

    /// Counts `reply`, of timestamp `ts`, under its Git branch and its local day.
    pub(super) fn add_by_branch_and_day(
        &mut self,
        ts: Option<Timestamp>,
        reply: &Reply<'_>,
        weighted: f64,
        price: Option<f64>,
        output_usd: Option<f64>,
    ) {
        let branch = reply.branch.map_or(NONE, printed_branch_str);
        if let Some(group) = self.branches.get_mut(branch) {
            group.add(reply, weighted, price, output_usd);
        } else {
            self.branches
                .entry(branch.to_owned())
                .or_default()
                .add(reply, weighted, price, output_usd);
        }
        let day = ts.map(|t| self.local_date(t));
        self.days
            .entry(day)
            .or_default()
            .add(reply, weighted, price, output_usd);
        self.hours
            .entry(ts.map(blocks::hour_floor))
            .or_default()
            .add(reply, weighted, price, output_usd);
    }

    pub(super) fn local_date(&mut self, ts: Timestamp) -> Date {
        let sec = ts.as_second();
        if let Some((start, end, date)) = self.day_cache
            && sec >= start
            && sec < end
        {
            return date;
        }
        let zdt = ts.to_zoned_datetime(self.tz.clone());
        let date = zdt.date();
        if let (Ok(s), Ok(e)) = (
            zdt.start_of_day(),
            zdt.tomorrow().and_then(|n| n.start_of_day()),
        ) {
            let mut lo = s.timestamp().as_second();
            let mut hi = e.timestamp().as_second();
            if let Some(prev) = self.tz.preceding(ts).next() {
                lo = lo.max(prev.timestamp().as_second());
            }
            if let Some(next) = self.tz.following(ts).next() {
                hi = hi.min(next.timestamp().as_second());
            }
            self.day_cache = Some((lo, hi, date));
        }
        date
    }

    /// The first table, then optional branch, day, folder and excluded OTLP operation
    /// tables.
    pub(super) fn tables(&self, opts: &Opts) -> Vec<Table> {
        [
            Some(self.table(opts)),
            opts.by_branch.then(|| self.branch_table(opts)),
            opts.by_day.then(|| self.day_table(opts)),
            opts.by_block
                .then(|| blocks::block_table(&self.hours, opts)),
            opts.by_folder.then(|| self.folder_table(opts)),
            (!self.otlp_dropped.is_empty()).then(|| self.otlp_dropped_table(opts)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Unrounded input-side USD total and unpriced/skipped reply counts across all groups.
    pub(crate) fn diff_totals(&self, rate: Option<f64>) -> DiffTotals {
        let input_usd: f64 = self.groups.values().map(|g| g.cost.usd(rate)).sum();
        let unpriced_replies = if rate.is_some() {
            0
        } else {
            self.groups.values().map(|g| g.unpriced).sum()
        };
        DiffTotals {
            input_usd,
            unpriced_replies,
            skipped_replies: self.skipped,
        }
    }

    /// The section, ranking models by their base price in `prices`.
    #[must_use]
    pub fn new(prices: Rc<Prices>) -> Self {
        Self {
            prices,
            tz: TimeZone::system(),
            day_cache: None,
            ids: HashSet::new(),
            overlap: crate::otlp::Overlap::default(),
            price: None,
            sub: None,
            here: HashSet::new(),
            skipped_here: false,
            groups: BTreeMap::new(),
            input_costs: [Cost::default(); 3],
            branches: BTreeMap::new(),
            days: BTreeMap::new(),
            hours: BTreeMap::new(),
            folders: Vec::new(),
            parents: HashMap::new(),
            unsure: HashSet::new(),
            subs: Vec::new(),
            unreadable: None,
            skipped: 0,
            without_split: 0,
            // nosemgrep: codacy.yaml.security.hard-coded-tokens -- a count of model tokens, not a credential
            unpriced_tokens: 0,
            dropped_ids: HashSet::new(),
            otlp_dropped: BTreeMap::new(),
        }
    }

    /// Whether the pending unreadable reply has message id `id`: a later block of it.
    fn pending(&self, id: Option<&CompactId>) -> bool {
        self.unreadable
            .as_ref()
            .is_some_and(|u| u.id.is_some() && u.id.as_ref() == id)
    }

    /// Counts the pending unreadable reply, if any, as skipped when it is in the window,
    /// so that any later block of it is ignored.
    pub(super) fn skip(&mut self) {
        let Some(u) = self.unreadable.take() else {
            return;
        };
        self.ids.extend(u.id);
        if u.in_window {
            self.skipped += 1;
            match u.session {
                Some(session) => {
                    self.unsure.insert(session);
                }
                None => self.skipped_here = true,
            }
        }
    }

    /// Notes a reply with message id `id`, if it has one, that does not read.
    pub(super) fn unreadable(
        &mut self,
        id: Option<CompactId>,
        in_window: bool,
        session: Option<&str>,
    ) {
        // The file's sessions, which a skip with no one session to mark leaves unsure.
        if in_window && let Some(session) = session {
            self.here.insert(session.to_owned());
        }
        if !self.pending(id.as_ref()) {
            self.skip();
            self.unreadable = Some(Unreadable {
                id,
                in_window,
                session: session.map(str::to_owned),
            });
        } else if let Some(u) = &mut self.unreadable
            && u.session.as_deref() != session
        {
            // Blocks of one reply that name different sessions leave the file's unsure.
            u.session = None;
        }
    }

    /// Notes a reply with message id `id` that reads: a pending block of it that did not
    /// read is not skipped, and a pending other reply is.
    pub(super) fn mark_readable(&mut self, id: &CompactId) {
        if self.pending(Some(id)) {
            self.unreadable = None;
        } else {
            self.skip();
        }
    }

    /// Notes a reply's dollars at its `price`, and its model's `base` price for its
    /// session: the lowest of a subagent session, or the highest of a main session.
    pub(super) fn session(
        &mut self,
        s: &Session,
        session: &str,
        weighted: f64,
        price: Option<f64>,
        base: Option<f64>,
    ) {
        if s.subagent {
            let sub = self.sub.get_or_insert_with(Sub::default);
            if sub.parent.is_none() {
                sub.parent = Some(session.to_owned());
            }
            sub.cost.add(weighted, price);
            match base {
                Some(p) => sub.lowest = Some(sub.lowest.map_or(p, |l| l.min(p))),
                None => sub.unsure = true,
            }
        } else {
            if !self.here.contains(session) {
                self.here.insert(session.to_owned());
            }
            match base {
                Some(p) => {
                    if let Some(top) = self.parents.get_mut(session) {
                        *top = top.max(p);
                    } else {
                        self.parents.insert(session.to_owned(), p);
                    }
                }
                // An unpriced model may be dearer than the priced ones.
                None => {
                    if !self.unsure.contains(session) {
                        self.unsure.insert(session.to_owned());
                    }
                }
            }
        }
    }

    pub(super) fn rank(&self, sub: &Sub) -> Rank {
        let top = sub
            .parent
            .as_ref()
            .filter(|p| !self.unsure.contains(*p))
            .and_then(|p| self.parents.get(p));
        match (top, sub.lowest) {
            (Some(&top), Some(low)) if !sub.unsure => {
                if low >= top {
                    Rank::OnTop
                } else {
                    Rank::Below
                }
            }
            _ => Rank::Unknown,
        }
    }

    /// The table by scope, model, effort and agent type, most input dollars first.
    fn table(&self, opts: &Opts) -> Table {
        let groups = self
            .groups
            .iter()
            .map(|((scope, model, effort, agent), g)| {
                (
                    vec![
                        json!(scope),
                        json!(model.as_str()),
                        json!(effort.as_str()),
                        json!(agent.as_str()),
                    ],
                    g,
                )
            });
        group_table(
            "By scope, model, effort and agent type, most input dollars first",
            &["scope", "model", "effort", "agent_type"],
            groups,
            opts,
        )
    }

    /// The table by Git branch, most input dollars first.
    fn branch_table(&self, opts: &Opts) -> Table {
        let groups = self.branches.iter().map(|(b, g)| (vec![json!(b)], g));
        group_table(
            "By Git branch, most input dollars first",
            &["branch"],
            groups,
            opts,
        )
    }

    /// The table by transcript folder, shown as the report shows its roots, most input
    /// dollars first.
    fn folder_table(&self, opts: &Opts) -> Table {
        let groups = self.folders.iter().map(|(agent, root, g)| {
            let shown = display_path(&root.display().to_string(), opts.home.as_deref());
            (vec![json!(agent.name()), json!(shown)], g)
        });
        group_table(
            "By transcript folder, most input dollars first",
            &["agent", "folder"],
            groups,
            opts,
        )
    }

    /// The days, latest first, so that `--limit` keeps the latest.
    pub(super) fn day_table(&self, opts: &Opts) -> Table {
        let groups = self.days.iter().map(|(d, g)| {
            let label = d.map_or_else(|| NONE.to_owned(), |date| date.to_string());
            (vec![json!(label)], g)
        });
        let all = Opts {
            limit: usize::MAX,
            ..opts.clone()
        };
        let mut table = group_table("By local day, latest first", &["day"], groups, &all);
        table.rows.sort_by(|a, b| b[0].as_str().cmp(&a[0].as_str()));
        table.truncate(opts.limit);
        table
    }

    /// OTLP GenAI spans excluded by `gen_ai.operation.name`, most spans first.
    fn otlp_dropped_table(&self, opts: &Opts) -> Table {
        let mut rows: Vec<(&String, &u64)> = self.otlp_dropped.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let mut table = Table::new(
            "OTLP GenAI spans excluded by operation, most first",
            vec!["operation", "spans"],
        );
        table.rows = rows
            .into_iter()
            .map(|(op, n)| vec![json!(op), json!(n)])
            .collect();
        table.truncate(opts.limit);
        table
    }
}

/// A table of `groups`, each with its key cells, under `keys` and the counts' columns,
/// most input dollars first.
pub(super) fn group_table<'a>(
    title: &str,
    keys: &[&'static str],
    groups: impl Iterator<Item = (Vec<Value>, &'a Group)>,
    opts: &Opts,
) -> Table {
    let rate = opts.usd_per_mtok;
    let groups: Vec<_> = groups.collect();
    let total: f64 = groups.iter().map(|(_, g)| g.cost.usd(rate)).sum();
    let mut rows: Vec<(f64, Vec<Value>)> = groups
        .into_iter()
        .map(|(mut row, g)| {
            let usd = g.cost.usd(rate);
            let share = (total > 0.0).then(|| cents(usd / total));
            row.extend([
                json!(g.replies),
                json!(g.input),
                json!(g.write),
                json!(g.read),
                json!(g.output),
                json!(cents(usd)),
                json!(share),
                json!(if rate.is_some() { 0 } else { g.unpriced }),
                json!(output_estimate(g.output_usd)),
                json!(g.unpriced_output),
            ]);
            (usd, row)
        })
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut columns = keys.to_vec();
    columns.extend([
        "replies",
        "input_tokens",
        "cache_write_tokens",
        "cache_read_tokens",
        "output_tokens",
        "input_usd_est",
        "input_usd_share",
        "unpriced_replies",
        "output_usd_est",
        "unpriced_output_tokens",
    ]);
    let mut table = Table::new(title, columns);
    table.rows = rows.into_iter().map(|(_, r)| r).collect();
    table.truncate(opts.limit);
    table
}
