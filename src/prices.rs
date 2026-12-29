//! Published token prices: a table bundled with the release, a price file
//! the user gives with `--prices`, or prices `--prices-update` fetched and kept (see
//! [`update`]). Only `--prices-update` makes a network call.
//!
//! A price file is a JSON object keyed by the exact model id a transcript records:
//! Claude Code's `message.model`, Codex's `turn_context` `model`. Each value is an object
//! whose `input_cost_per_token` is the price of one uncached input token in US dollars,
//! and whose `input_cost_per_token_above_<N>k_tokens` fields, if any, are the prices for
//! a prompt of more than N thousand tokens. Optional output rates use the same names
//! starting with `output_`. Other fields are ignored, and a model without
//! `input_cost_per_token` is unpriced. These are the names LiteLLM's
//! `model_prices_and_context_window.json` uses, so that file can be given as it is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use jiff::Timestamp;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::error::Category;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::detectors::codex_usage::TimestampProvenance;

mod effective;
pub mod update;

use effective::{
    EffectiveSchedule, parse_schedules, rate_with_tiers, select_effective_output_rate,
    select_effective_rate,
};

/// Date of the full price check and cutoff for saved prices. Later checks of
/// individual models are listed with the sources below.
pub const READ: &str = "22 December 2026";

/// The bundled prices, a price file. Read from
/// <https://platform.claude.com/docs/en/about-claude/pricing>, for each model
/// <https://platform.claude.com/docs/en/about-claude/model-deprecations> lists as active
/// under its API id, <https://developers.openai.com/api/docs/pricing> (standard,
/// short context, and long context above 272,000 input tokens), with
/// <https://developers.openai.com/api/docs/models/gpt-5.3-codex> for `gpt-5.3-codex`,
/// <https://aistudio.google.com/docs/pricing> (Gemini 3 and Gemini 4 standard paid tier),
/// <https://cloud.google.com/model-garden/pricing> (Gemini 4 Argon's introductory
/// and standard global rates, checked on 28 December 2026),
/// and <https://docs.grok.com/developers/models> (Grok 4 standard and long-context tiers).
const BUNDLED: &str = include_str!("prices.json");

/// The note of each section whose estimates are priced at each model's price, from the
/// bundled prices. [`Prices::note`] gives the note for the prices in use.
pub const NOTE: &str = "Dollars (usd est) price the characters of each estimate, divided by 4, once as uncached input at the published price of the model whose reply read them, from prices bundled with this release. Prices were checked on 22 December 2026 (28 December for Gemini 4 Argon). Dollar amounts are estimates, not a bill. Cached re-sends cost less and text kept in context costs again in later turns. Unpriced tokens est are those read by a model without a bundled price, by a model priced by prompt size whose prompt size is not recorded, or by no reply, and add no dollars.";

/// A base rate and its optional prompt-size tiers, in US dollars per million tokens.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Rates {
    pub(super) base: Option<f64>,
    pub(super) above: Vec<(u64, f64)>,
}

/// One model's input and output rates.
#[derive(Debug, PartialEq)]
struct Price {
    /// Undated base price per million tokens, if present.
    usd_per_mtok: Option<f64>,
    /// For a prompt of more than so many tokens, the price instead, fewest tokens first.
    above: Vec<(u64, f64)>,
    /// Optional effective-dated schedules, sorted ascending by `effective_from`.
    effective: Vec<EffectiveSchedule>,
    output: Rates,
}

/// The prices in use: the bundled ones, a price file's or fetched ones.
#[derive(Debug)]
pub struct Prices {
    models: HashMap<String, Price>,
    source: Source,
}

/// Where the prices in use came from.
#[derive(Debug, PartialEq)]
enum Source {
    Bundled,
    /// The price file given with `--prices`, as the report shows it.
    File(String),
    /// Fetched with `--prices-update`, on this day (UTC), as the report shows it.
    Fetched(String),
}

impl Prices {
    /// The published file format uses exclusive `above` fields. Check a
    /// downloaded file against those fields before applying any local rules.
    fn bundled_file() -> HashMap<String, Price> {
        parse(BUNDLED, |_| false).expect("the bundled prices parse")
    }

    /// The prices bundled with this release.
    ///
    /// # Panics
    /// Never: a test parses the bundled file.
    #[must_use]
    pub fn bundled() -> Self {
        let mut models = Self::bundled_file();
        // https://docs.grok.com/developers/pricing bills the entire request
        // at the long rate from 200,000 tokens. The lookup tests `tokens > most`.
        for id in ["grok-4.3", "grok-4.5", "grok-4.6", "grok-4.7"] {
            let price = models.get_mut(id).expect("bundled Grok model");
            for (most, _) in price.above.iter_mut().chain(&mut price.output.above) {
                if *most == 200_000 {
                    *most = 199_999;
                }
            }
        }
        Self {
            models,
            source: Source::Bundled,
        }
    }

    /// The prices of the price file whose text is `text`, shown in the report as `shown`.
    ///
    /// # Errors
    /// Returns a message naming the file and the first entry that is not a price, as
    /// [`parse`] finds it.
    pub fn from_file(text: &str, shown: &str) -> Result<Self, String> {
        let models = parse(text, |_| false).map_err(|e| format!("price file {shown}: {e}"))?;
        Ok(Self {
            models,
            source: Source::File(shown.to_owned()),
        })
    }

    /// The price of `model`'s uncached input, if it has one. `prompt_tokens` gives the
    /// size of the reading request's prompt; it is asked for only by a model whose price
    /// depends on it, which stays unpriced when the size is not known.
    #[must_use]
    pub fn usd_per_mtok(
        &self,
        model: &str,
        prompt_tokens: impl FnOnce() -> Option<u64>,
    ) -> Option<f64> {
        let price = self.models.get(model)?;
        rate_with_tiers(price.usd_per_mtok?, &price.above, prompt_tokens)
    }

    /// The price of `model`'s uncached input effective at `(ts, provenance)`.
    ///
    /// Models without `effective_schedules` use their undated price regardless of
    /// timestamp. Models with `effective_schedules` select the latest schedule whose
    /// inclusive `effective_from` instant is at or before a trustworthy execution
    /// timestamp, returning `None` when the timestamp is missing, inferred
    /// (`FileMtime`/`Unknown`) or precedes the earliest known schedule. Even when a
    /// model also carries an undated `input_cost_per_token` for legacy undated callers
    /// ([`Prices::usd_per_mtok`] / [`Prices::base_usd_per_mtok`]), `usd_per_mtok_at`
    /// never falls back to it so historical usage is never silently priced at
    /// contemporary rates.
    #[must_use]
    pub fn usd_per_mtok_at(
        &self,
        model: &str,
        ts: Option<Timestamp>,
        provenance: TimestampProvenance,
        prompt_tokens: impl FnOnce() -> Option<u64>,
    ) -> Option<f64> {
        let price = self.models.get(model)?;
        if price.effective.is_empty() {
            return rate_with_tiers(price.usd_per_mtok?, &price.above, prompt_tokens);
        }
        select_effective_rate(&price.effective, ts, provenance, prompt_tokens)
    }

    /// The price of `model`'s uncached input for the shortest prompt, if it has one: a
    /// price that does not move with prompt size, to compare models by.
    #[must_use]
    pub fn base_usd_per_mtok(&self, model: &str) -> Option<f64> {
        self.models.get(model).and_then(|p| p.usd_per_mtok)
    }

    /// The output tier follows the full prompt, including cached tokens; a model priced by
    /// it stays unpriced when its size is not known. Undated callers cannot select an
    /// effective schedule, so models with `effective_schedules` return `None` here; use
    /// [`Prices::output_usd_per_mtok_at`] with a trustworthy timestamp.
    #[cfg(test)]
    pub(crate) fn output_usd_per_mtok(&self, model: &str, prompt: Option<u64>) -> Option<f64> {
        self.output_usd_per_mtok_at(model, None, TimestampProvenance::Unknown, prompt)
    }

    /// The price of `model`'s output tokens effective at `(ts, provenance)`.
    ///
    /// Models without `effective_schedules` use their undated output rate regardless of
    /// timestamp. Models with `effective_schedules` select the latest schedule whose
    /// inclusive `effective_from` instant is at or before a trustworthy execution
    /// timestamp and never fall back to an undated output rate.
    pub(crate) fn output_usd_per_mtok_at(
        &self,
        model: &str,
        ts: Option<Timestamp>,
        provenance: TimestampProvenance,
        prompt: Option<u64>,
    ) -> Option<f64> {
        let price = self.models.get(model)?;
        if price.effective.is_empty() {
            let rate = &price.output;
            return rate_with_tiers(rate.base?, &rate.above, || prompt);
        }
        select_effective_output_rate(&price.effective, ts, provenance, prompt)
    }

    /// The prices in use as the report names them, unless they are the bundled ones.
    #[must_use]
    pub fn source(&self) -> Option<String> {
        match &self.source {
            Source::Bundled => None,
            Source::File(file) => Some(format!("the price file {file}, given with --prices")),
            Source::Fetched(day) => Some(format!(
                "prices fetched from {} on {day} (UTC) with --prices-update, or the bundled price of a model they lack",
                update::URL
            )),
        }
    }

    /// The `usd_basis` of a section priced at each model's price.
    #[must_use]
    pub fn basis(&self) -> &'static str {
        match self.source {
            Source::Bundled => "bundled",
            Source::File(_) => "prices_file",
            Source::Fetched(_) => "prices_update",
        }
    }

    /// The note of each section whose estimates are priced at each model's price.
    #[must_use]
    pub fn note(&self) -> String {
        let Some(source) = self.source() else {
            return NOTE.to_owned();
        };
        let lacking = if matches!(self.source, Source::File(_)) {
            "the file gives no price"
        } else {
            "neither those prices nor the bundled ones hold"
        };
        format!(
            "Dollars (usd est) price the characters of each estimate, divided by 4, once as uncached input at the price of the model whose reply read them in {source}: an illustration, not a bill. Cached re-sends cost less and text kept in context costs again in later turns. Unpriced tokens est are those read by a model {lacking}, by a model priced by prompt size whose prompt size is not recorded, or by no reply, and add no dollars."
        )
    }

    /// Canonical SHA-256 hex digest of the input and output rates (including
    /// effective-dated schedules).
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fn hash_rates(h: &mut Sha256, rates: &Rates) {
            match rates.base {
                Some(v) => {
                    h.update([1u8]);
                    h.update(v.to_bits().to_le_bytes());
                }
                None => h.update([0u8]),
            }
            h.update((rates.above.len() as u64).to_le_bytes());
            for &(tier_k, usd) in &rates.above {
                h.update(tier_k.to_le_bytes());
                h.update(usd.to_bits().to_le_bytes());
            }
        }
        let mut h = Sha256::new();
        let ordered: BTreeMap<&str, &Price> =
            self.models.iter().map(|(k, v)| (k.as_str(), v)).collect();
        for (model, price) in ordered {
            h.update((model.len() as u64).to_le_bytes());
            h.update(model.as_bytes());
            match price.usd_per_mtok {
                Some(v) => {
                    h.update([1u8]);
                    h.update(v.to_bits().to_le_bytes());
                }
                None => h.update([0u8]),
            }
            h.update((price.above.len() as u64).to_le_bytes());
            for &(tier_k, usd) in &price.above {
                h.update(tier_k.to_le_bytes());
                h.update(usd.to_bits().to_le_bytes());
            }
            hash_rates(&mut h, &price.output);
            h.update((price.effective.len() as u64).to_le_bytes());
            for eff in &price.effective {
                h.update(eff.effective_from.as_nanosecond().to_le_bytes());
                h.update(eff.usd_per_mtok.to_bits().to_le_bytes());
                h.update((eff.above.len() as u64).to_le_bytes());
                for &(tier_k, usd) in &eff.above {
                    h.update(tier_k.to_le_bytes());
                    h.update(usd.to_bits().to_le_bytes());
                }
                hash_rates(&mut h, &eff.output);
            }
        }
        let mut out = String::with_capacity(64);
        for b in h.finalize() {
            let _ = fmt::Write::write_fmt(&mut out, format_args!("{b:02x}"));
        }
        out
    }
}

/// The field holding the price of one uncached input token.
pub(super) const BASE: &str = "input_cost_per_token";
pub(super) const OUTPUT: &str = "output_cost_per_token";

/// The `<N>k` of a tier field, `input_cost_per_token_above_<N>k_tokens`, if `field` is one.
fn tier(field: &str) -> Option<&str> {
    threshold(field, BASE)
}

fn threshold<'a>(field: &'a str, base: &str) -> Option<&'a str> {
    field
        .strip_prefix(base)?
        .strip_prefix("_above_")?
        .strip_suffix("_tokens")
}

pub(super) fn is_price(field: &str) -> bool {
    field == BASE || field == OUTPUT || tier(field).is_some() || threshold(field, OUTPUT).is_some()
}

/// The models a price file prices.
///
/// # Errors
/// Fails on text that is not a JSON object or has an object with a key twice (which JSON
/// readers settle in different ways), an entry that is not an object, a price that
/// is not a number of at least 0, that is too large to multiply by a million or that is
/// above 0 but too small for an f64 to hold whole (below about 2.2e-308), a tier
/// field not written as `input_cost_per_token_above_<N>k_tokens` with N a whole number
/// without leading zeros
/// and a tier without `input_cost_per_token`, and when no model has a price at all. An
/// entry malformed in one of these ways is left out instead when `skip` holds for its model.
/// The text is read once; a price field's value is only skimmed, so a price too large for
/// an f64 is not a number of at least 0.
fn parse(text: &str, skip: impl Fn(&str) -> bool) -> Result<HashMap<String, Price>, String> {
    let object = text
        .trim_start_matches([' ', '\t', '\n', '\r'])
        .starts_with('{');
    let mut de = serde_json::Deserializer::from_str(text);
    let entries = de::Deserializer::deserialize_map(&mut de, Models)
        .and_then(|entries| de.end().map(|()| entries))
        .map_err(|e| match e.classify() {
            Category::Data if !object => {
                "not a JSON object of model ids and their prices".to_owned()
            }
            // In an object, a model id given twice.
            Category::Data => e.to_string(),
            _ => format!("not valid JSON: {e}"),
        })?;
    let mut models = HashMap::new();
    for (model, entry) in &entries {
        match price(model, entry) {
            Ok(Some(price)) => {
                models.insert(model.clone(), price);
            }
            Err(e) if !skip(model) => return Err(e),
            _ => {}
        }
    }
    if models.is_empty() {
        return Err(format!("no model has an {BASE}"));
    }
    Ok(models)
}

/// The price in `model`'s entry, as the read of the file found it, or `None` when it has
/// no `input_cost_per_token`.
fn price(model: &str, entry: &Entry) -> Result<Option<Price>, String> {
    if !entry.object {
        return Err(format!("{model}: not a JSON object"));
    }
    if let Some(repeated) = &entry.repeated {
        return Err(format!("{model}: {repeated}"));
    }
    let Rates { base, above } = parse_rates(model, &entry.prices, BASE)?;
    let output = parse_rates(model, &entry.prices, OUTPUT)?;
    let effective = match entry.effective_schedules {
        Some(raw) => parse_schedules(model, raw)?,
        None => Vec::new(),
    };
    if base.is_none() && effective.is_empty() {
        return Ok(None);
    }
    Ok(Some(Price {
        usd_per_mtok: base,
        above,
        effective,
        output,
    }))
}

pub(super) fn parse_rates(
    label: &str,
    prices: &BTreeMap<String, &RawValue>,
    key: &str,
) -> Result<Rates, String> {
    let mut out = Rates::default();
    for (field, written) in prices {
        if field == key {
            out.base = Some(parse_usd_mtok(label, field, written.get())?);
        } else if let Some(n) = threshold(field, key) {
            let most = thousands(n).ok_or_else(|| {
                format!(
                    "{label}: {field}: a tier is written {key}_above_<N>k_tokens, N a whole number"
                )
            })?;
            out.above
                .push((most, parse_usd_mtok(label, field, written.get())?));
        }
    }
    if out.base.is_none() && !out.above.is_empty() {
        return Err(format!("{label}: a tier but no {key}"));
    }
    out.above.sort_by_key(|&(most, _)| most);
    Ok(out)
}

pub(super) fn parse_usd_mtok(label: &str, field: &str, written: &str) -> Result<f64, String> {
    // The decimal the file gives, shifted 6 places: `1e-7 * 1e6` would be
    // 0.09999999999999999, a cent short on a 150,000-token estimate.
    let usd = serde_json::from_str::<f64>(written)
        .ok()
        .and_then(|usd| format!("{usd}e6").parse::<f64>().ok())
        .filter(|usd| usd.is_finite() && *usd >= 0.0)
        .ok_or_else(|| format!("{label}: {field}: not a number of at least 0"))?;
    if too_small(written) {
        return Err(format!(
            "{label}: {field}: a price above 0 but too small to tell from 0 or from other such prices"
        ));
    }
    Ok(usd)
}

/// Whether JSON number `written` is above 0 but below the smallest normal f64, which
/// reads as 0 or loses digits, so that 2 such prices could read as one.
fn too_small(written: &str) -> bool {
    let digits = written.split(['e', 'E']).next().unwrap_or("");
    digits.bytes().any(|b| matches!(b, b'1'..=b'9'))
        && written
            .parse::<f64>()
            .is_ok_and(|n| n.abs() < f64::MIN_POSITIVE)
}

/// A price file's entries by model id, in sorted order, refusing a model id given twice.
struct Models;

impl<'de> Visitor<'de> for Models {
    type Value = BTreeMap<String, Entry<'de>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object of model ids and their prices")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = BTreeMap::new();
        while let Some(model) = map.next_key::<String>()? {
            if entries.contains_key(&model) {
                return Err(de::Error::custom(format!(
                    "{model} appears twice in one object"
                )));
            }
            let entry = map.next_value_seed(Reader(true))?;
            entries.insert(model, entry);
        }
        Ok(entries)
    }
}

/// What reading a JSON value found: whether it is an object, the first key repeated in an
/// object within it, and, for an entry, its price fields as the file writes them.
#[derive(Default)]
pub(super) struct Entry<'a> {
    object: bool,
    pub(super) repeated: Option<String>,
    prices: BTreeMap<String, &'a RawValue>,
    effective_schedules: Option<&'a RawValue>,
}

/// Reads a JSON value into an [`Entry`]; with `true`, a model's entry, whose price fields
/// are kept, not read.
pub(super) struct Reader(pub(super) bool);

impl<'de> DeserializeSeed<'de> for Reader {
    type Value = Entry<'de>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Reader {
    type Value = Entry<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entry = Entry {
            object: true,
            ..Entry::default()
        };
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) && entry.repeated.is_none() {
                entry.repeated = Some(format!("{key} appears twice in one object"));
            }
            if self.0 && is_price(&key) {
                entry.prices.insert(key, map.next_value()?);
            } else if self.0 && key == "effective_schedules" {
                entry.effective_schedules = Some(map.next_value()?);
            } else {
                let inner = map.next_value_seed(Reader(false))?;
                entry.repeated = entry.repeated.or(inner.repeated);
            }
        }
        Ok(entry)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut entry = Entry::default();
        while let Some(inner) = seq.next_element_seed(Reader(false))? {
            entry.repeated = entry.repeated.or(inner.repeated);
        }
        Ok(entry)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Entry::default())
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Entry::default())
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Entry::default())
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Entry::default())
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(Entry::default())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Entry::default())
    }
}

/// `N` of a tier's `<N>k`, in tokens.
fn thousands(n: &str) -> Option<u64> {
    let digits = n.strip_suffix('k')?;
    if digits.is_empty()
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(1000)
}

/// The priced part of a row's characters.
#[derive(Default, Clone, Copy, Debug)]
pub struct Priced {
    /// Characters read by a model with a price.
    chars: u64,
    /// Those characters times their model's price per million tokens.
    chars_usd: f64,
}

impl Priced {
    /// Adds `chars` characters read by a model priced at `usd_per_mtok`, if any.
    pub fn add(&mut self, chars: u64, usd_per_mtok: Option<f64>) {
        if let Some(usd) = usd_per_mtok {
            self.chars += chars;
            self.chars_usd += chars as f64 * usd;
        }
    }

    /// The dollars, at 4 characters a token, rounded to cents.
    #[must_use]
    pub fn usd(&self) -> f64 {
        (self.chars_usd / 4.0 / 1e4).round() / 100.0
    }

    /// Unrounded dollars at each reading model's price, or at flat `rate` over `total_chars`.
    #[must_use]
    pub(crate) fn exact_usd(&self, total_chars: u64, rate: Option<f64>) -> f64 {
        match rate {
            Some(r) => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "character counts stay far below 2^52"
                )]
                let tokens = total_chars as f64 / 4.0;
                (tokens / 1e6) * r
            }
            None => (self.chars_usd / 4.0) / 1e6,
        }
    }

    /// The part of `est_tokens(total)` not priced, where `total` holds these characters.
    #[must_use]
    pub fn unpriced_tokens(&self, total: u64) -> u64 {
        crate::detectors::est_tokens(total).saturating_sub(crate::detectors::est_tokens(self.chars))
    }
}

#[cfg(test)]
mod tests;
