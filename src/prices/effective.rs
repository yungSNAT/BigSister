//! Effective-dated price schedule parsing and timestamp-aware schedule selection.
//!
//! Preserves BigSister's exact decimal-to-per-million-token arithmetic and
//! context-threshold tier semantics (`input_cost_per_token_above_<N>k_tokens`),
//! selecting the latest schedule whose inclusive `effective_from` instant is at
//! or before a trustworthy execution timestamp.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use jiff::Timestamp;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::detectors::codex_usage::TimestampProvenance;

use super::{BASE, OUTPUT, Rates, Reader, is_price, parse_rates};

/// One effective-dated price schedule for a model.
#[derive(Debug, PartialEq)]
pub(super) struct EffectiveSchedule {
    pub(super) effective_from: Timestamp,
    pub(super) usd_per_mtok: f64,
    pub(super) above: Vec<(u64, f64)>,
    pub(super) output: Rates,
}

impl EffectiveSchedule {
    pub(super) fn rate_for(&self, prompt_tokens: impl FnOnce() -> Option<u64>) -> Option<f64> {
        rate_with_tiers(self.usd_per_mtok, &self.above, prompt_tokens)
    }

    pub(super) fn output_rate_for(&self, prompt: Option<u64>) -> Option<f64> {
        rate_with_tiers(self.output.base?, &self.output.above, || prompt)
    }
}

/// Applies context-tier lookup (`tokens > threshold`) on a sorted `above` slice.
pub(super) fn rate_with_tiers(
    base_usd: f64,
    above: &[(u64, f64)],
    prompt_tokens: impl FnOnce() -> Option<u64>,
) -> Option<f64> {
    if above.is_empty() {
        return Some(base_usd);
    }
    let tokens = prompt_tokens()?;
    let below = above.partition_point(|&(most, _)| tokens > most);
    Some(above[..below].last().map_or(base_usd, |&(_, usd)| usd))
}

fn select_schedule(
    schedules: &[EffectiveSchedule],
    ts: Option<Timestamp>,
    provenance: TimestampProvenance,
) -> Option<&EffectiveSchedule> {
    let trusted = matches!(
        provenance,
        TimestampProvenance::Event
            | TimestampProvenance::StreamPrevious
            | TimestampProvenance::SessionStart
    );
    let instant = if trusted { ts? } else { return None };
    let idx = schedules.partition_point(|s| s.effective_from <= instant);
    if idx == 0 {
        return None;
    }
    Some(&schedules[idx - 1])
}

/// Selects the applicable input rate from sorted `schedules` at `(ts, provenance)`.
///
/// Returns `None` when the timestamp is absent or inferred (`FileMtime` / `Unknown`)
/// so historical usage is never silently priced at contemporary rates, or when `ts`
/// precedes the earliest known `effective_from` instant.
pub(super) fn select_effective_rate(
    schedules: &[EffectiveSchedule],
    ts: Option<Timestamp>,
    provenance: TimestampProvenance,
    prompt_tokens: impl FnOnce() -> Option<u64>,
) -> Option<f64> {
    select_schedule(schedules, ts, provenance)?.rate_for(prompt_tokens)
}

/// Selects the applicable output rate from sorted `schedules` at `(ts, provenance)`.
pub(super) fn select_effective_output_rate(
    schedules: &[EffectiveSchedule],
    ts: Option<Timestamp>,
    provenance: TimestampProvenance,
    prompt: Option<u64>,
) -> Option<f64> {
    select_schedule(schedules, ts, provenance)?.output_rate_for(prompt)
}

#[derive(Default)]
struct RawSchedule<'a> {
    repeated: Option<String>,
    effective_from: Option<&'a RawValue>,
    prices: BTreeMap<String, &'a RawValue>,
}

struct ScheduleList;

impl<'de> Visitor<'de> for ScheduleList {
    type Value = Vec<RawSchedule<'de>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON array of effective-dated price schedules")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while let Some(item) = seq.next_element_seed(ScheduleObj)? {
            out.push(item);
        }
        Ok(out)
    }
}

struct ScheduleObj;

impl<'de> DeserializeSeed<'de> for ScheduleObj {
    type Value = RawSchedule<'de>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ScheduleObj {
    type Value = RawSchedule<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object for an effective schedule")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut out = RawSchedule::default();
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) && out.repeated.is_none() {
                out.repeated = Some(format!("{key} appears twice in one object"));
            }
            if key == "effective_from" {
                out.effective_from = Some(map.next_value()?);
            } else if is_price(&key) {
                out.prices.insert(key, map.next_value()?);
            } else {
                let inner = map.next_value_seed(Reader(false))?;
                out.repeated = out.repeated.or(inner.repeated);
            }
        }
        Ok(out)
    }
}

fn is_strict_rfc3339(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
        || ![0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .into_iter()
            .all(|i| b[i].is_ascii_digit())
    {
        return false;
    }
    let mut rest = &b[19..];
    if rest.first() == Some(&b'.') {
        let frac_len = rest[1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if frac_len == 0 {
            return false;
        }
        rest = &rest[1 + frac_len..];
    }
    matches!(rest, [b'Z' | b'z'])
        || (rest.len() == 6
            && matches!(rest[0], b'+' | b'-')
            && rest[3] == b':'
            && [1, 2, 4, 5].into_iter().all(|i| rest[i].is_ascii_digit()))
}

fn parse_one_schedule(
    model: &str,
    idx: usize,
    item: &RawSchedule<'_>,
    seen_instants: &mut HashSet<Timestamp>,
) -> Result<EffectiveSchedule, String> {
    let label = format!("{model}: effective_schedules[{idx}]");
    if let Some(rep) = &item.repeated {
        return Err(format!("{label}: {rep}"));
    }
    let raw_ts = item
        .effective_from
        .ok_or_else(|| format!("{label}: missing effective_from"))?;
    let ts_str: String = serde_json::from_str(raw_ts.get())
        .map_err(|_| format!("{label}: effective_from must be an RFC 3339 string"))?;
    if !is_strict_rfc3339(&ts_str) {
        return Err(format!(
            "{label}: invalid RFC 3339 effective_from '{ts_str}'"
        ));
    }
    let effective_from: Timestamp = ts_str
        .parse()
        .map_err(|_| format!("{label}: invalid RFC 3339 effective_from '{ts_str}'"))?;
    if !seen_instants.insert(effective_from) {
        return Err(format!(
            "{label}: duplicate effective_from instant '{ts_str}'"
        ));
    }
    let Rates { base, above } = parse_rates(&label, &item.prices, BASE)?;
    let usd_per_mtok = base.ok_or_else(|| format!("{label}: missing {BASE}"))?;
    let output = parse_rates(&label, &item.prices, OUTPUT)?;
    Ok(EffectiveSchedule {
        effective_from,
        usd_per_mtok,
        above,
        output,
    })
}

/// Parses and validates a model's `effective_schedules` array, sorting ascending
/// by `effective_from` instant and rejecting malformed or duplicate instants.
pub(super) fn parse_schedules(
    model: &str,
    raw: &RawValue,
) -> Result<Vec<EffectiveSchedule>, String> {
    let mut de = serde_json::Deserializer::from_str(raw.get());
    let items = de::Deserializer::deserialize_seq(&mut de, ScheduleList)
        .and_then(|v| de.end().map(|()| v))
        .map_err(|_| format!("{model}: effective_schedules: must be a JSON array"))?;
    if items.is_empty() {
        return Err(format!(
            "{model}: effective_schedules: must contain at least one schedule"
        ));
    }
    let mut schedules = Vec::with_capacity(items.len());
    let mut seen_instants = HashSet::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        schedules.push(parse_one_schedule(model, idx, item, &mut seen_instants)?);
    }
    schedules.sort_by_key(|s| s.effective_from);
    Ok(schedules)
}

#[cfg(test)]
#[path = "effective_tests.rs"]
mod tests;
