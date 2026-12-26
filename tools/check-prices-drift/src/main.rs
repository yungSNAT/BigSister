// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use serde::{Deserialize, Deserializer, de::Visitor};
use serde_json::{Value, json, value::RawValue};

#[derive(Parser)]
#[command(
    about = "Compare BigSister prices against offline reference snapshots.",
    args_override_self = true
)]
struct Args {
    #[arg(long)]
    bundled: PathBuf,
    #[arg(long, required_unless_present = "genai_prices")]
    reference: Option<PathBuf>,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, num_args = 1.., requires = "as_of")]
    genai_prices: Vec<PathBuf>,
    #[arg(long, value_parser = iso_date)]
    as_of: Option<String>,
    #[arg(long)]
    json: bool,
}

type PriceFields = BTreeMap<String, f64>;
type Flagged = BTreeMap<String, Value>;

struct EffectiveSchedule {
    effective_from: i64,
    fields: PriceFields,
}

struct BundledModel {
    flat: PriceFields,
    schedules: Vec<EffectiveSchedule>,
}

impl BundledModel {
    fn rates_on(&self, utc_secs: i64) -> Option<&PriceFields> {
        if self.schedules.is_empty() {
            return Some(&self.flat);
        }
        self.schedules
            .iter()
            .filter(|s| s.effective_from <= utc_secs)
            .max_by_key(|s| s.effective_from)
            .map(|s| &s.fields)
    }
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_ascii_u32(slice: &str) -> Option<u32> {
    if slice.bytes().all(|b| b.is_ascii_digit()) {
        slice.parse().ok()
    } else {
        None
    }
}

fn civil_days(year: u32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_date_secs(text: &str) -> Option<i64> {
    if text.len() != 10 || text.as_bytes()[4] != b'-' || text.as_bytes()[7] != b'-' {
        return None;
    }
    let year = parse_ascii_u32(&text[..4])?;
    let month = parse_ascii_u32(&text[5..7])?;
    let day = parse_ascii_u32(&text[8..10])?;
    if year >= 1 && (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day) {
        Some(civil_days(year, month, day) * 86_400)
    } else {
        None
    }
}

// Dates compare as text, so require a valid zero-padded calendar YYYY-MM-DD.
fn iso_date(text: &str) -> Result<String, String> {
    if parse_date_secs(text).is_some() {
        Ok(text.to_owned())
    } else {
        Err("expected YYYY-MM-DD".to_owned())
    }
}

fn parse_rfc3339_offset(tail: &str) -> Option<i64> {
    if tail == "Z" || tail == "z" {
        return Some(0);
    }
    let sign = match tail.as_bytes().first() {
        Some(b'+') => 1_i64,
        Some(b'-') => -1_i64,
        _ => return None,
    };
    if tail.len() != 6 || tail.as_bytes()[3] != b':' {
        return None;
    }
    let oh = parse_ascii_u32(&tail[1..3])?;
    let om = parse_ascii_u32(&tail[4..6])?;
    if oh <= 23 && om <= 59 {
        Some(sign * (i64::from(oh) * 3600 + i64::from(om) * 60))
    } else {
        None
    }
}

fn parse_rfc3339_utc_secs(text: &str) -> Option<i64> {
    let day_secs = parse_date_secs(text.get(..10)?)?;
    let sep = *text.as_bytes().get(10)?;
    if !matches!(sep, b'T' | b't' | b' ') {
        return None;
    }
    let time = text.get(11..19)?;
    if time.as_bytes()[2] != b':' || time.as_bytes()[5] != b':' {
        return None;
    }
    let hour = parse_ascii_u32(&time[..2])?;
    let min = parse_ascii_u32(&time[3..5])?;
    let sec = parse_ascii_u32(&time[6..8])?;
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let offset = parse_rfc3339_offset(rest)?;
    Some(day_secs + i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec) - offset)
}

// Price keys are ASCII. A metadata key with an escaped lone surrogate should
// not discard the valid prices around it.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct FieldName(Vec<u8>);

impl<'de> Deserialize<'de> for FieldName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NameVisitor;

        impl Visitor<'_> for NameVisitor {
            type Value = FieldName;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON field name")
            }

            fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E> {
                Ok(FieldName(value.to_vec()))
            }
        }

        deserializer.deserialize_bytes(NameVisitor)
    }
}

fn read_text(path: &Path, root: &Path, input: &str) -> Result<String, String> {
    let containment_error =
        |err| format!("{input} must exist inside root ({}): {err}", root.display());
    let canonical_root = root.canonicalize().map_err(containment_error)?;
    let canonical_path = path.canonicalize().map_err(containment_error)?;
    if !canonical_path.starts_with(canonical_root) {
        return Err(format!(
            "{input} must exist inside root ({})",
            root.display()
        ));
    }
    if !canonical_path.is_file() {
        return Err(format!("{input} is not a regular file"));
    }
    let mut text = fs::read_to_string(canonical_path)
        .map_err(|err| format!("failed to read {input}: {err}"))?;
    if text.starts_with('\u{feff}') {
        text.replace_range(..'\u{feff}'.len_utf8(), "");
    }
    Ok(text)
}

fn read_catalogue(
    path: &Path,
    root: &Path,
    label: &str,
    read_schedules: bool,
) -> Result<BTreeMap<String, BundledModel>, String> {
    let input = format!("{label} ({})", path.display());
    let text = read_text(path, root, &input)?;
    let parse_error = |err| format!("failed to parse {input}: {err}");
    let value: &RawValue = serde_json::from_str(&text).map_err(parse_error)?;
    if !finite_numbers(value.get()) {
        return Err(format!(
            "failed to parse {input}: a JSON number overflows f64"
        ));
    }
    if !value.get().starts_with('{') {
        return Err(format!("{input} must be a JSON object"));
    }
    serde_json::from_str(value.get())
        .and_then(|cat| prices(cat, read_schedules))
        .map_err(parse_error)
}

// RawValue validates JSON without materialising nested metadata or checking
// the range of numbers. Preserve the previous loader's finite-number check.
fn finite_numbers(json: &str) -> bool {
    let mut chars = json.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch == '"' {
            while let Some((_, next)) = chars.next() {
                if next == '\\' {
                    chars.next();
                } else if next == '"' {
                    break;
                }
            }
        } else if ch == '-' || ch.is_ascii_digit() {
            while chars.peek().is_some_and(|&(_, next)| {
                next.is_ascii_digit() || matches!(next, '+' | '-' | '.' | 'e' | 'E')
            }) {
                chars.next();
            }
            let end = chars.peek().map_or(json.len(), |&(index, _)| index);
            if !json[start..end].parse::<f64>().is_ok_and(f64::is_finite) {
                return false;
            }
        }
    }
    true
}

fn extract_fields(fields: &BTreeMap<FieldName, &RawValue>, include_output: bool) -> PriceFields {
    let primary = "input_cost_per_token";
    fields
        .iter()
        .filter_map(|(FieldName(bytes), value)| {
            let key = String::from_utf8(bytes.clone()).ok()?;
            let input_tier =
                key.ends_with("_tokens") && key.starts_with("input_cost_per_token_above_");
            let output_tier = include_output
                && key.ends_with("_tokens")
                && key.starts_with("output_cost_per_token_above_");
            let is_output = include_output && key == "output_cost_per_token";
            if key != primary && !is_output && !input_tier && !output_tier {
                return None;
            }
            let amount = value.get().parse::<f64>().ok()?;
            (amount >= 0.0).then_some((key, amount))
        })
        .collect()
}

// Mirrors BigSister's runtime parser (`src/prices/effective.rs`): dated schedules
// carry input rates and input prompt-size tiers only.
fn parse_effective_schedules(raw: &RawValue) -> Vec<EffectiveSchedule> {
    let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(raw.get()) else {
        return Vec::new();
    };
    let mut schedules = Vec::new();
    for item in items {
        let Ok(map) = serde_json::from_str::<BTreeMap<FieldName, &RawValue>>(item.get()) else {
            continue;
        };
        let Some(from_raw) = map.get(&FieldName(b"effective_from".to_vec())) else {
            continue;
        };
        let Ok(from_str) = serde_json::from_str::<String>(from_raw.get()) else {
            continue;
        };
        if let Some(effective_from) = parse_rfc3339_utc_secs(&from_str) {
            let fields = extract_fields(&map, false);
            if fields.contains_key("input_cost_per_token") {
                schedules.push(EffectiveSchedule {
                    effective_from,
                    fields,
                });
            }
        }
    }
    schedules
}

fn prices(
    catalogue: BTreeMap<String, &RawValue>,
    read_schedules: bool,
) -> serde_json::Result<BTreeMap<String, BundledModel>> {
    let primary = "input_cost_per_token";
    let mut priced = BTreeMap::new();
    for (model, entry) in catalogue {
        if !entry.get().starts_with('{') {
            continue;
        }
        let map = serde_json::from_str::<BTreeMap<FieldName, &RawValue>>(entry.get())?;
        let flat = extract_fields(&map, true);
        let schedules = if read_schedules {
            map.get(&FieldName(b"effective_schedules".to_vec()))
                .map_or_else(Vec::new, |raw| parse_effective_schedules(raw))
        } else {
            Vec::new()
        };
        if flat.contains_key(primary) || !schedules.is_empty() {
            priced.insert(model, BundledModel { flat, schedules });
        }
    }
    Ok(priced)
}

fn start_date(entry: &Value) -> Option<&str> {
    entry["constraint"]["start_date"].as_str()
}

fn matches_rule(rule: &Value, id: &str) -> bool {
    let Some(map) = rule.as_object() else {
        return false;
    };
    if let Some(v) = map.get("equals").and_then(Value::as_str) {
        return id == v;
    }
    if let Some(v) = map.get("starts_with").and_then(Value::as_str) {
        return id.starts_with(v);
    }
    if let Some(v) = map.get("ends_with").and_then(Value::as_str) {
        return id.ends_with(v);
    }
    if let Some(v) = map.get("contains").and_then(Value::as_str) {
        return id.contains(v);
    }
    if let Some(items) = map.get("or").and_then(Value::as_array) {
        return items.iter().any(|sub| matches_rule(sub, id));
    }
    if let Some(items) = map.get("and").and_then(Value::as_array) {
        return !items.is_empty() && items.iter().all(|sub| matches_rule(sub, id));
    }
    false
}

fn model_matches(model: &Value, id: &str) -> bool {
    let rule = &model["match"];
    if rule.is_object() {
        matches_rule(rule, id)
    } else {
        model["id"].as_str() == Some(id)
    }
}

// Converts a genai-prices schedule's rates per million tokens, including
// prompt-size tiers, to BigSister's per-token price fields.
fn genai_rates(prices: &Value) -> PriceFields {
    [
        ("input_cost_per_token", "input_mtok"),
        ("output_cost_per_token", "output_mtok"),
    ]
    .into_iter()
    .flat_map(|(key, mtok)| {
        let rate = &prices[mtok];
        let tiers = rate["tiers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(move |tier| {
                let start = tier["start"].as_u64().filter(|n| n.is_multiple_of(1000))?;
                Some((
                    format!("{key}_above_{}k_tokens", start / 1000),
                    tier["price"].as_f64()?,
                ))
            });
        rate.as_f64()
            .or_else(|| rate["base"].as_f64())
            .map(|usd| (key.to_owned(), usd))
            .into_iter()
            .chain(tiers)
    })
    .map(|(key, usd)| (key, usd / 1e6))
    .collect()
}

fn record_schedule_diff(
    id: &str,
    model: &BundledModel,
    entry: &Value,
    check_secs: i64,
    found: &mut Flagged,
) -> bool {
    let empty = PriceFields::new();
    let own = model.rates_on(check_secs).unwrap_or(&empty);
    let rates = genai_rates(&entry["prices"]);
    let differs = rates.iter().any(|(key, usd)| {
        own.get(key)
            .is_none_or(|bundled_usd| (bundled_usd - usd).abs() * 1e6 > 1e-9)
    });
    if differs {
        found.insert(
            id.to_owned(),
            json!({"start_date": start_date(entry), "bundled": own, "genai_prices": rates}),
        );
    }
    differs
}

fn check_provider_schedules<'a>(
    provider: &Value,
    as_of: &str,
    as_of_secs: i64,
    bundled: &'a BTreeMap<String, BundledModel>,
    claimed: &mut BTreeSet<&'a str>,
    dated: &mut Flagged,
    upcoming: &mut Flagged,
) {
    for model in provider["models"].as_array().into_iter().flatten() {
        let matched: Vec<(&str, &BundledModel)> = bundled
            .iter()
            .filter(|(id, _)| !claimed.contains(id.as_str()) && model_matches(model, id))
            .map(|(id, m)| (id.as_str(), m))
            .collect();
        for &(id, _) in &matched {
            claimed.insert(id);
        }
        let entries = model["prices"].as_array().map_or(&[][..], Vec::as_slice);
        if !entries.iter().any(|entry| start_date(entry).is_some()) {
            continue;
        }
        let current = entries
            .iter()
            .filter(|entry| start_date(entry).is_some_and(|date| date <= as_of))
            .max_by_key(|&entry| start_date(entry))
            .or_else(|| {
                entries
                    .iter()
                    .find(|entry| entry.get("constraint").is_none())
            });
        let mut later: Vec<(&str, i64, &Value)> = entries
            .iter()
            .filter_map(|entry| {
                let date = start_date(entry).filter(|&d| d > as_of)?;
                Some((date, parse_date_secs(date)?, entry))
            })
            .collect();
        later.sort_by_key(|&(date, _, _)| date);
        for (id, own) in matched {
            if let Some(entry) = current {
                record_schedule_diff(id, own, entry, as_of_secs, dated);
            }
            for &(_, date_secs, entry) in &later {
                if record_schedule_diff(id, own, entry, date_secs, upcoming) {
                    break;
                }
            }
        }
    }
}

// For each bundled model with `constraint.start_date` schedules in offline
// `pydantic/genai-prices` provider files, a schedule in effect on `--as-of`
// that differs from the bundled rates is drift. The next later schedule that
// differs is listed as upcoming and does not fail the check.
fn check_schedules(
    args: &Args,
    bundled: &BTreeMap<String, BundledModel>,
) -> Result<(Flagged, Flagged), String> {
    let as_of = args.as_of.as_deref().unwrap_or_default();
    let as_of_secs = parse_date_secs(as_of).unwrap_or(0);
    let (mut dated, mut upcoming) = (BTreeMap::new(), BTreeMap::new());
    let mut claimed = BTreeSet::new();
    for path in &args.genai_prices {
        let input = format!("genai-prices file ({})", path.display());
        let text = read_text(path, &args.root, &input)?;
        let provider: Value = serde_saphyr::from_str(&text)
            .map_err(|err| format!("failed to parse {input}: {err}"))?;
        check_provider_schedules(
            &provider,
            as_of,
            as_of_secs,
            bundled,
            &mut claimed,
            &mut dated,
            &mut upcoming,
        );
    }
    Ok((dated, upcoming))
}

fn compare(args: &Args) -> Result<(bool, Value), String> {
    let bundled = read_catalogue(&args.bundled, &args.root, "bundled catalogue", true)?;
    let reference = match &args.reference {
        Some(path) => Some(read_catalogue(
            path,
            &args.root,
            "reference snapshot",
            false,
        )?),
        None => None,
    };
    let (mut removed, mut changed, mut unchanged) = (Vec::new(), BTreeMap::new(), 0);
    let mut added = Vec::new();
    if let Some(reference) = &reference {
        for (model, own) in &bundled {
            match reference.get(model) {
                None => removed.push(model),
                Some(other) if other.flat == own.flat => unchanged += 1,
                Some(other) => {
                    changed.insert(model, json!({"bundled": own.flat, "reference": other.flat}));
                }
            }
        }
        added.extend(reference.keys().filter(|key| !bundled.contains_key(*key)));
    } else {
        unchanged = bundled.len();
    }
    let (dated, upcoming) = check_schedules(args, &bundled)?;
    let drift = !(added.is_empty() && removed.is_empty() && changed.is_empty() && dated.is_empty());
    let status = if drift { "drift" } else { "ok" };
    let report = if args.json {
        json!({
            "status": status, "unchanged": unchanged, "added": added,
            "removed": removed, "changed": changed, "dated": dated, "upcoming": upcoming
        })
    } else {
        Value::String(format!(
            "status={status} unchanged={unchanged} added={} removed={} changed={} dated={} upcoming={}",
            added.len(),
            removed.len(),
            changed.len(),
            dated.len(),
            upcoming.len()
        ))
    };
    Ok((drift, report))
}

fn main() -> ExitCode {
    let args = Args::parse();
    match compare(&args) {
        Ok((drift, report)) => {
            if let Value::String(line) = report {
                println!("{line}");
            } else {
                println!("{report:#}");
            }
            ExitCode::from(if drift { 2 } else { 0 })
        }
        Err(error) => {
            if args.json {
                println!(
                    "{:#}",
                    json!({"status": "retrieval_or_parse_error", "error": error})
                );
            } else {
                eprintln!("error: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn field_name_requires_a_json_string() {
        assert!(
            serde_json::from_str::<FieldName>("2")
                .err()
                .expect("a numeric key is invalid")
                .to_string()
                .contains("a JSON field name")
        );
    }

    #[test]
    fn iso_date_and_rfc3339_validate_calendar_and_offsets() {
        for good in ["2024-02-29", "2000-02-29", "2026-04-30", "2026-12-31"] {
            assert_eq!(iso_date(good).as_deref(), Ok(good));
        }
        for bad in [
            "2026-02-29",
            "1900-02-29",
            "2026-00-01",
            "2026-13-01",
            "2026-04-31",
            "0000-01-01",
            "+026-+1-+1",
            "2026-1-1",
            "2026/01/01",
        ] {
            assert_eq!(iso_date(bad), Err("expected YYYY-MM-DD".to_owned()));
        }
        assert_eq!(days_in_month(2026, 99), 0);
        assert_eq!(
            parse_rfc3339_utc_secs("2027-01-01T00:00:00Z"),
            parse_date_secs("2027-01-01")
        );
        assert_eq!(
            parse_rfc3339_utc_secs("2027-01-01T11:00:00.500+11:00"),
            parse_date_secs("2027-01-01")
        );
        assert_eq!(
            parse_rfc3339_utc_secs("2026-12-31T19:00:00-05:00"),
            parse_date_secs("2027-01-01")
        );
        for bad_ts in [
            "2027-01-01garbage",
            "2027-01-01T24:00:00Z",
            "2027-01-01T00:00:00.",
            "2027-01-01T00:00:00+25:00",
            "2027-01-01T00:00:00+1100",
            "2027-01-01T00:00:00X",
            "2027-01-01T00-00-00Z",
            "short",
        ] {
            assert_eq!(parse_rfc3339_utc_secs(bad_ts), None, "{bad_ts}");
        }
    }

    #[test]
    fn match_rules_cover_all_genai_prices_combinators() {
        assert!(matches_rule(&json!({"equals": "a"}), "a"));
        assert!(!matches_rule(&json!({"equals": "a"}), "b"));
        assert!(matches_rule(&json!({"starts_with": "claude-"}), "claude-4"));
        assert!(matches_rule(
            &json!({"ends_with": "-flash"}),
            "gemini-flash"
        ));
        assert!(matches_rule(
            &json!({"contains": "opus"}),
            "claude-opus-4-5"
        ));
        assert!(matches_rule(
            &json!({"or": [{"equals": "x"}, {"starts_with": "grok-"}]}),
            "grok-4.7"
        ));
        assert!(matches_rule(
            &json!({"and": [{"starts_with": "gemini-"}, {"contains": "flash"}]}),
            "gemini-3.6-flash"
        ));
        assert!(!matches_rule(&json!({"and": []}), "anything"));
        assert!(!matches_rule(&json!(42), "a"));
        assert!(!matches_rule(&json!({"unknown": "a"}), "a"));
    }
}
