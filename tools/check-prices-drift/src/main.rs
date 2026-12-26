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
    #[arg(long)]
    reference: PathBuf,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, num_args = 1..)]
    genai_prices: Vec<PathBuf>,
    #[arg(long)]
    json: bool,
}

type PriceFields = BTreeMap<String, f64>;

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

// Checks each bundled model's latest `constraint.start_date` schedule in offline
// `pydantic/genai-prices` provider files, so a dated rate change stays flagged
// until the bundled rates match it.
fn check_schedules(
    args: &Args,
    bundled: &BTreeMap<String, PriceFields>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut flagged = BTreeMap::new();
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
            let latest = model["prices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    Some((
                        entry["constraint"]["start_date"].as_str()?,
                        &entry["prices"],
                    ))
                })
                .max_by_key(|&(date, _)| date);
            let Some((start_date, prices)) = latest else {
                continue;
            };
            let scheduled: PriceFields = [
                ("input_cost_per_token", "input_mtok"),
                ("output_cost_per_token", "output_mtok"),
            ]
            .into_iter()
            .filter_map(|(key, mtok)| {
                let rate = &prices[mtok];
                let usd = rate.as_f64().or_else(|| rate["base"].as_f64())?;
                Some((key.to_owned(), usd / 1e6))
            })
            .collect();
            if scheduled.iter().any(|(key, usd)| {
                fields
                    .get(key)
                    .is_none_or(|own| (own - usd).abs() * 1e6 > 1e-9)
            }) {
                flagged.insert(
                    id.clone(),
                    json!({"start_date": start_date, "bundled": fields, "scheduled": scheduled}),
                );
            }
        }
    }
    Ok(flagged)
}

fn compare(args: &Args) -> Result<(bool, Value), String> {
    let bundled = read_catalogue(&args.bundled, &args.root, "bundled catalogue")?;
    let reference = read_catalogue(&args.reference, &args.root, "reference snapshot")?;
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
    let scheduled = check_schedules(args, &bundled)?;
    let drift =
        !(added.is_empty() && removed.is_empty() && changed.is_empty() && scheduled.is_empty());
    let status = if drift { "drift" } else { "ok" };
    let report = if args.json {
        json!({"status": status, "unchanged": unchanged, "added": added, "removed": removed, "changed": changed, "scheduled": scheduled})
    } else {
        Value::String(format!(
            "status={status} unchanged={unchanged} added={} removed={} changed={} scheduled={}",
            added.len(),
            removed.len(),
            changed.len(),
            scheduled.len()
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
