//! Content-free saved aggregate baseline persistence for `bigsister baseline save` and `diff`.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::scan::{Agent, RootStats};

use super::table::Snapshot;

pub(super) const BASELINE_SCHEMA_VERSION: u32 = 1;
const MAX_BASELINE_BYTES: usize = 64 * 1024;

/// Content-free persisted aggregate snapshot so comparisons survive transcript pruning.
#[derive(Debug, Clone)]
pub(super) struct SavedBaseline {
    pub schema_version: u32,
    pub saved_at: String,
    pub label: String,
    pub basis: String,
    pub files_with_records: u64,
    pub snapshot: Snapshot,
}

impl SavedBaseline {
    pub(super) fn to_json(&self) -> Value {
        let s = &self.snapshot;
        json!({
            "schema_version": self.schema_version,
            "saved_at": self.saved_at,
            "label": self.label,
            "basis": self.basis,
            "files_with_records": self.files_with_records,
            "snapshot": {
                "turns": s.turns,
                "input_total": s.input_total,
                "output_total": s.output_total,
                "cache_read": s.cache_read,
                "cache_write": s.cache_write,
                "cache_hit_pct": s.cache_hit_pct,
                "sub_ttl_busts": s.sub_ttl_busts,
                "sub_ttl_bust_usd": s.sub_ttl_bust_usd,
                "input_usd": s.input_usd,
                "unpriced_replies": s.unpriced_replies,
                "skipped_replies": s.skipped_replies,
                "compactions": s.compactions,
                "extreme_compactions": s.extreme_compactions,
                "compaction_thrashing": s.compaction_thrashing,
                "reread_est": s.reread_est,
                "poll_est": s.poll_est,
                "truncation_reruns": s.truncation_reruns,
                "idle_schema_est": s.idle_schema_est,
                "waste_est": s.waste_est,
                "waste_usd": s.waste_usd,
            }
        })
    }

    pub(super) fn from_json(v: &Value, label: &str) -> Result<Self, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| format!("baseline {label} must be a JSON object"))?;
        check_keys(
            obj,
            &[
                "schema_version",
                "saved_at",
                "label",
                "basis",
                "files_with_records",
                "snapshot",
            ],
            label,
        )?;
        let schema_version = u32::try_from(req_u64(obj, "schema_version", label)?)
            .map_err(|_| format!("invalid schema_version in {label}"))?;
        if schema_version != BASELINE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported baseline schema_version {schema_version} in {label} (expected {BASELINE_SCHEMA_VERSION})"
            ));
        }
        let snap_obj = obj
            .get("snapshot")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("missing snapshot object in {label}"))?;
        let snapshot = snapshot_from_obj(snap_obj, label)?;
        Ok(Self {
            schema_version,
            saved_at: req_str(obj, "saved_at", label)?,
            label: req_str(obj, "label", label)?,
            basis: req_str(obj, "basis", label)?,
            files_with_records: req_u64(obj, "files_with_records", label)?,
            snapshot,
        })
    }

    pub(super) fn root_stats(&self) -> RootStats {
        RootStats {
            agent: Agent::Claude,
            root: PathBuf::from(&self.label),
            files: self.files_with_records,
            unreadable: 0,
            bad_lines: 0,
            compressed: 0,
            files_with_records: self.files_with_records,
            unreadable_reasons: BTreeMap::new(),
            antigravity_hierarchy: None,
        }
    }
}

fn check_keys(obj: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<(), String> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("unknown field '{k}' in baseline {label}"));
        }
    }
    Ok(())
}

fn req_str(obj: &Map<String, Value>, key: &str, label: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("missing string '{key}' in baseline {label}"))
}

fn req_u64(obj: &Map<String, Value>, key: &str, label: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing integer '{key}' in baseline {label}"))
}

fn req_f64(obj: &Map<String, Value>, key: &str, label: &str) -> Result<f64, String> {
    obj.get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("missing finite number '{key}' in baseline {label}"))
}

fn opt_f64(obj: &Map<String, Value>, key: &str, label: &str) -> Result<Option<f64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("invalid number '{key}' in baseline {label}")),
    }
}

fn snapshot_from_obj(obj: &Map<String, Value>, label: &str) -> Result<Snapshot, String> {
    check_keys(
        obj,
        &[
            "turns",
            "input_total",
            "output_total",
            "cache_read",
            "cache_write",
            "cache_hit_pct",
            "sub_ttl_busts",
            "sub_ttl_bust_usd",
            "input_usd",
            "unpriced_replies",
            "skipped_replies",
            "compactions",
            "extreme_compactions",
            "compaction_thrashing",
            "reread_est",
            "poll_est",
            "truncation_reruns",
            "idle_schema_est",
            "waste_est",
            "waste_usd",
        ],
        label,
    )?;
    Ok(Snapshot {
        turns: req_u64(obj, "turns", label)?,
        input_total: req_u64(obj, "input_total", label)?,
        output_total: req_u64(obj, "output_total", label)?,
        cache_read: req_u64(obj, "cache_read", label)?,
        cache_write: req_u64(obj, "cache_write", label)?,
        cache_hit_pct: opt_f64(obj, "cache_hit_pct", label)?,
        sub_ttl_busts: req_u64(obj, "sub_ttl_busts", label)?,
        sub_ttl_bust_usd: opt_f64(obj, "sub_ttl_bust_usd", label)?,
        input_usd: req_f64(obj, "input_usd", label)?,
        unpriced_replies: req_u64(obj, "unpriced_replies", label)?,
        skipped_replies: req_u64(obj, "skipped_replies", label)?,
        compactions: req_u64(obj, "compactions", label)?,
        extreme_compactions: req_u64(obj, "extreme_compactions", label)?,
        compaction_thrashing: req_u64(obj, "compaction_thrashing", label)?,
        reread_est: req_u64(obj, "reread_est", label)?,
        poll_est: req_u64(obj, "poll_est", label)?,
        truncation_reruns: req_u64(obj, "truncation_reruns", label)?,
        idle_schema_est: req_u64(obj, "idle_schema_est", label)?,
        waste_est: req_u64(obj, "waste_est", label)?,
        waste_usd: req_f64(obj, "waste_usd", label)?,
    })
}

pub(super) fn load_baseline(path: &Path, label: &str) -> Result<SavedBaseline, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot stat baseline {label}: {e}"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!("baseline {label} must be a regular file"));
    }
    let file =
        std::fs::File::open(path).map_err(|e| format!("cannot open baseline {label}: {e}"))?;
    let mut buf = Vec::new();
    file.take(MAX_BASELINE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read baseline {label}: {e}"))?;
    if buf.len() > MAX_BASELINE_BYTES {
        return Err(format!(
            "baseline {label} exceeds {MAX_BASELINE_BYTES} bytes"
        ));
    }
    let val: Value = serde_json::from_slice(&buf)
        .map_err(|e| format!("invalid baseline JSON in {label}: {e}"))?;
    SavedBaseline::from_json(&val, label)
}

pub(super) fn write_baseline(out: &Path, baseline: &SavedBaseline) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(out)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to write baseline through symlink: {}",
            out.display()
        ));
    }
    let json = serde_json::to_string_pretty(&baseline.to_json())
        .map_err(|e| format!("cannot serialise baseline: {e}"))?;
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create baseline folder {}: {e}", parent.display()))?;
    }
    std::fs::write(out, format!("{json}\n"))
        .map_err(|e| format!("cannot write baseline {}: {e}", out.display()))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::Cli;

    #[test]
    fn baseline_save_diff_and_fail_on_delta_round_trip() {
        let dir = std::env::temp_dir().join(format!("bs-baseline-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pre-prune.json");
        let cli_save = Cli::parse_from([
            "bigsister",
            "baseline",
            "save",
            file.to_str().unwrap(),
            "--sample",
            "--label",
            "pre-prune",
        ]);
        let (msg, code, failures) = crate::run(&cli_save).unwrap();
        assert_eq!(code, 0);
        assert!(failures.is_empty());
        assert!(msg.contains("saved baseline 'pre-prune'"), "{msg}");

        let cli_same = Cli::parse_from([
            "bigsister",
            "diff",
            file.to_str().unwrap(),
            file.to_str().unwrap(),
            "--fail-on-delta",
            "input_tokens=0",
        ]);
        assert_eq!(crate::run(&cli_same).unwrap().1, 0);

        let mut higher = load_baseline(&file, "pre-prune").unwrap();
        higher.snapshot.input_total = higher.snapshot.input_total.saturating_mul(2).max(100);
        let file2 = dir.join("post-prune.json");
        write_baseline(&file2, &higher).unwrap();
        let cli_breach = Cli::parse_from([
            "bigsister",
            "diff",
            file.to_str().unwrap(),
            file2.to_str().unwrap(),
            "--fail-on-delta",
            "input_tokens=10",
        ]);
        let (_out, code, failures) = crate::run(&cli_breach).unwrap();
        assert_eq!(code, 3);
        assert!(failures.iter().any(|f| f.contains("input_tokens")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn baseline_rejects_unknown_metric_and_bad_schema() {
        let dir = std::env::temp_dir().join(format!("bs-baseline-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ok.json");
        let cli_save = Cli::parse_from([
            "bigsister",
            "baseline",
            "save",
            file.to_str().unwrap(),
            "--sample",
        ]);
        crate::run(&cli_save).unwrap();
        let cli_bad = Cli::parse_from([
            "bigsister",
            "diff",
            file.to_str().unwrap(),
            file.to_str().unwrap(),
            "--fail-on-delta",
            "nope=10",
        ]);
        assert!(crate::run(&cli_bad).is_err());

        let loaded = load_baseline(&file, "ok").unwrap();
        let bad_ver = dir.join("bad-ver.json");
        let mut raw = loaded.to_json();
        raw["schema_version"] = json!(99);
        std::fs::write(&bad_ver, raw.to_string()).unwrap();
        assert!(load_baseline(&bad_ver, "bad-ver").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
