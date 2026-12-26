// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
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

// Dates compare as text, so require the zero-padded form genai-prices uses.
fn iso_date(text: &str) -> Result<String, String> {
    let shaped = text.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    if text.len() == 10 && shaped {
        Ok(text.to_owned())
    } else {
        Err("expected YYYY-MM-DD".to_owned())
    }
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

#[cfg(test)]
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
) -> Result<BTreeMap<String, PriceFields>, String> {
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
        .and_then(prices)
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

fn prices(
    catalogue: BTreeMap<String, &RawValue>,
) -> serde_json::Result<BTreeMap<String, PriceFields>> {
    let primary = "input_cost_per_token";
    let mut priced = BTreeMap::new();
    for (model, entry) in catalogue {
        if !entry.get().starts_with('{') {
            continue;
        }
        let fields = serde_json::from_str::<BTreeMap<FieldName, &RawValue>>(entry.get())?;
        let fields: PriceFields = fields
            .into_iter()
            .filter_map(|(FieldName(bytes), value)| {
                let key = String::from_utf8(bytes).ok()?;
                let tier = key.ends_with("_tokens")
                    && (key.starts_with("input_cost_per_token_above_")
                        || key.starts_with("output_cost_per_token_above_"));
                if key != primary && key != "output_cost_per_token" && !tier {
                    return None;
                }
                let amount = value.get().parse::<f64>().ok()?;
                (amount >= 0.0).then_some((key, amount))
            })
            .collect();
        if fields.contains_key(primary) {
            priced.insert(model, fields);
        }
    }
    Ok(priced)
}

fn start_date(entry: &Value) -> Option<&str> {
    entry["constraint"]["start_date"].as_str()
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

// For each bundled model with `constraint.start_date` schedules in offline
// `pydantic/genai-prices` provider files, a schedule in effect on `--as-of`
// that differs from the bundled rates is drift. The next later schedule that
// differs is listed as upcoming and does not fail the check.
fn check_schedules(
    args: &Args,
    bundled: &BTreeMap<String, PriceFields>,
) -> Result<(Flagged, Flagged), String> {
    let as_of = args.as_of.as_deref().unwrap_or_default();
    let (mut dated, mut upcoming) = (BTreeMap::new(), BTreeMap::new());
    for path in &args.genai_prices {
        let input = format!("genai-prices file ({})", path.display());
        let text = read_text(path, &args.root, &input)?;
        let provider: Value = serde_saphyr::from_str(&text)
            .map_err(|err| format!("failed to parse {input}: {err}"))?;
        for model in provider["models"].as_array().into_iter().flatten() {
            let Some((id, fields)) = model["id"]
                .as_str()
                .and_then(|id| bundled.get_key_value(id))
            else {
                continue;
            };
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
            let next = entries
                .iter()
                .filter(|entry| start_date(entry).is_some_and(|date| date > as_of))
                .min_by_key(|&entry| start_date(entry));
            for (entry, found) in [(current, &mut dated), (next, &mut upcoming)] {
                let Some(entry) = entry else {
                    continue;
                };
                let rates = genai_rates(&entry["prices"]);
                if rates.iter().any(|(key, usd)| {
                    fields
                        .get(key)
                        .is_none_or(|own| (own - usd).abs() * 1e6 > 1e-9)
                }) {
                    found.insert(
                        id.clone(),
                        json!({"start_date": start_date(entry), "bundled": fields, "genai_prices": rates}),
                    );
                }
            }
        }
    }
    Ok((dated, upcoming))
}

fn compare(args: &Args) -> Result<(bool, Value), String> {
    let bundled = read_catalogue(&args.bundled, &args.root, "bundled catalogue")?;
    // Without a reference snapshot, only the genai-prices schedules are checked.
    let reference = match &args.reference {
        Some(path) => read_catalogue(path, &args.root, "reference snapshot")?,
        None => bundled.clone(),
    };
    let (mut removed, mut changed, mut unchanged) = (Vec::new(), BTreeMap::new(), 0);
    for (model, fields) in &bundled {
        match reference.get(model) {
            None => removed.push(model),
            Some(other) if other == fields => unchanged += 1,
            Some(other) => {
                changed.insert(model, json!({"bundled": fields, "reference": other}));
            }
        }
    }
    let added: Vec<_> = reference
        .keys()
        .filter(|key| !bundled.contains_key(*key))
        .collect();
    let (dated, upcoming) = check_schedules(args, &bundled)?;
    let drift = !(added.is_empty() && removed.is_empty() && changed.is_empty() && dated.is_empty());
    let status = if drift { "drift" } else { "ok" };
    let report = if args.json {
        json!({"status": status, "unchanged": unchanged, "added": added, "removed": removed, "changed": changed, "dated": dated, "upcoming": upcoming})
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
