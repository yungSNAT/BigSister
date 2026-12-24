//! Content-free saved aggregate baseline persistence for `bigsister baseline save` and `diff`.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::scan::{Agent, RootStats};

use super::table::Snapshot;

pub(super) const BASELINE_SCHEMA_VERSION: u32 = 1;
const MAX_BASELINE_BYTES: usize = 64 * 1024;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const VALID_AGENTS: &[&str] = &[
    "all",
    "claude",
    "codex",
    "pi",
    "opencode",
    "gemini",
    "qwen",
    "antigravity",
    "antigravitydesktop",
    "antigravitycli",
    "cline",
    "cursor",
    "copilotcli",
    "copilotvscode",
    "copilotapp",
    "hermes",
    "openclaw",
    "otlp",
];

const VALID_BASES: &[&str] = &["bundled", "usd_per_mtok", "prices_file", "prices_update"];

/// Content-free persisted aggregate snapshot so comparisons survive transcript pruning.
#[derive(Debug, Clone)]
pub(super) struct SavedBaseline {
    pub schema_version: u32,
    pub saved_at: String,
    pub label: String,
    pub agent: String,
    pub basis: String,
    pub usd_per_mtok: Option<f64>,
    pub pricing_fingerprint: Option<String>,
    pub files_with_records: u64,
    pub files_by_agent: BTreeMap<String, u64>,
    pub snapshot: Snapshot,
}

impl SavedBaseline {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.schema_version != BASELINE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported baseline schema_version {} (expected {BASELINE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if crate::time::parse_ts(&self.saved_at).is_none() {
            return Err("baseline saved_at must be an RFC 3339 timestamp".to_owned());
        }
        if !VALID_AGENTS.contains(&self.agent.as_str()) {
            return Err(format!(
                "unknown baseline agent '{}'",
                crate::printable(&self.agent)
            ));
        }
        if !VALID_BASES.contains(&self.basis.as_str()) {
            return Err(format!(
                "unknown baseline basis '{}'",
                crate::printable(&self.basis)
            ));
        }
        validate_files_by_agent(&self.agent, &self.files_by_agent, self.files_with_records)?;
        if let Some(rate) = self.usd_per_mtok {
            if !rate.is_finite() || rate <= 0.0 || rate > 1000.0 {
                return Err("baseline usd_per_mtok must be finite in (0, 1000]".to_owned());
            }
            if self.pricing_fingerprint.is_some() {
                return Err("baseline with usd_per_mtok must omit pricing_fingerprint".to_owned());
            }
        } else {
            let valid_fp = self.pricing_fingerprint.as_deref().is_some_and(|fp| {
                fp.len() == 64 && fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
            if !valid_fp {
                return Err(
                    "baseline without usd_per_mtok must include a 64-hex pricing_fingerprint"
                        .to_owned(),
                );
            }
        }
        validate_snapshot(&self.snapshot)
    }

    pub(super) fn to_json(&self) -> Result<Value, String> {
        self.validate()?;
        let s = &self.snapshot;
        Ok(json!({
            "schema_version": self.schema_version,
            "saved_at": self.saved_at,
            "label": self.label,
            "agent": self.agent,
            "basis": self.basis,
            "usd_per_mtok": self.usd_per_mtok,
            "pricing_fingerprint": self.pricing_fingerprint,
            "files_with_records": self.files_with_records,
            "files_by_agent": self.files_by_agent,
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
        }))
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
                "agent",
                "basis",
                "usd_per_mtok",
                "pricing_fingerprint",
                "files_with_records",
                "files_by_agent",
                "snapshot",
            ],
            label,
        )?;
        let schema_version = u32::try_from(req_u64(obj, "schema_version", label)?)
            .map_err(|_| format!("invalid schema_version in {label}"))?;
        let snap_obj = obj
            .get("snapshot")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("missing snapshot object in {label}"))?;
        let out = Self {
            schema_version,
            saved_at: req_str(obj, "saved_at", label)?,
            label: req_str(obj, "label", label)?,
            agent: req_str(obj, "agent", label)?,
            basis: req_str(obj, "basis", label)?,
            usd_per_mtok: opt_f64(obj, "usd_per_mtok", label)?,
            pricing_fingerprint: opt_str(obj, "pricing_fingerprint", label)?,
            files_with_records: req_u64(obj, "files_with_records", label)?,
            files_by_agent: req_agent_counts(obj, label)?,
            snapshot: snapshot_from_obj(snap_obj, label)?,
        };
        out.validate()?;
        Ok(out)
    }

    pub(super) fn root_stats(&self) -> Vec<RootStats> {
        self.files_by_agent
            .iter()
            .filter_map(|(name, &files)| {
                let agent = agent_from_name(name)?;
                Some(RootStats {
                    agent,
                    root: PathBuf::from(crate::printable(&self.label)),
                    files,
                    unreadable: 0,
                    bad_lines: 0,
                    compressed: 0,
                    files_with_records: files,
                    unreadable_reasons: BTreeMap::new(),
                    antigravity_hierarchy: None,
                })
            })
            .collect()
    }
}

pub(super) fn agent_from_name(name: &str) -> Option<Agent> {
    match name {
        "claude" => Some(Agent::Claude),
        "codex" => Some(Agent::Codex),
        "pi" => Some(Agent::Pi),
        "opencode" => Some(Agent::OpenCode),
        "gemini" => Some(Agent::Gemini),
        "qwen" => Some(Agent::Qwen),
        "antigravity-desktop" => Some(Agent::Antigravity),
        "antigravity-cli" => Some(Agent::AntigravityCli),
        "cline" => Some(Agent::Cline),
        "cursor" => Some(Agent::Cursor),
        "copilot-cli" => Some(Agent::CopilotCli),
        "copilot-vscode" => Some(Agent::CopilotVscode),
        "copilot-app" => Some(Agent::CopilotApp),
        "hermes" => Some(Agent::Hermes),
        "openclaw" => Some(Agent::OpenClaw),
        "otlp" => Some(Agent::Otlp),
        _ => None,
    }
}

fn req_agent_counts(
    obj: &Map<String, Value>,
    label: &str,
) -> Result<BTreeMap<String, u64>, String> {
    let map = obj
        .get("files_by_agent")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("missing object 'files_by_agent' in baseline {label}"))?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let count = v.as_u64().ok_or_else(|| {
            format!(
                "invalid integer for files_by_agent['{}'] in {label}",
                crate::printable(k)
            )
        })?;
        out.insert(k.clone(), count);
    }
    Ok(out)
}

fn agent_matches_scope(scope: &str, name: &str) -> bool {
    match scope {
        "all" => true,
        "antigravity" => matches!(name, "antigravity-desktop" | "antigravity-cli"),
        "antigravitydesktop" => name == "antigravity-desktop",
        "antigravitycli" => name == "antigravity-cli",
        "copilotcli" => name == "copilot-cli",
        "copilotvscode" => name == "copilot-vscode",
        "copilotapp" => name == "copilot-app",
        other => other == name,
    }
}

fn validate_files_by_agent(
    scope: &str,
    files_by_agent: &BTreeMap<String, u64>,
    files_with_records: u64,
) -> Result<(), String> {
    let mut sum = 0u64;
    for (name, &count) in files_by_agent {
        if agent_from_name(name).is_none() {
            return Err(format!(
                "unknown agent '{}' in files_by_agent",
                crate::printable(name)
            ));
        }
        if !agent_matches_scope(scope, name) {
            return Err(format!(
                "baseline files_by_agent contains '{}' outside agent scope '{scope}'",
                crate::printable(name)
            ));
        }
        sum = sum
            .checked_add(count)
            .ok_or_else(|| "files_by_agent sum overflow".to_owned())?;
    }
    if sum != files_with_records {
        return Err(format!(
            "baseline files_by_agent sum ({sum}) does not match files_with_records ({files_with_records})"
        ));
    }
    Ok(())
}

fn validate_snapshot(s: &Snapshot) -> Result<(), String> {
    for (name, val) in [("input_usd", s.input_usd), ("waste_usd", s.waste_usd)] {
        if !val.is_finite() || val < 0.0 {
            return Err(format!("baseline {name} must be finite and non-negative"));
        }
    }
    if let Some(v) = s.sub_ttl_bust_usd
        && (!v.is_finite() || v < 0.0)
    {
        return Err("baseline sub_ttl_bust_usd must be finite and non-negative".to_owned());
    }
    if let Some(pct) = s.cache_hit_pct
        && (!pct.is_finite() || !(0.0..=100.0).contains(&pct))
    {
        return Err("baseline cache_hit_pct must be finite in [0, 100]".to_owned());
    }
    Ok(())
}

fn check_keys(obj: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<(), String> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "unknown field '{}' in baseline {label}",
                crate::printable(k)
            ));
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

fn opt_str(obj: &Map<String, Value>, key: &str, label: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| format!("invalid string '{key}' in baseline {label}")),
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
    let file = open_regular_nofollow(path, label)?;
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

fn open_regular_nofollow(path: &Path, label: &str) -> Result<std::fs::File, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open baseline {label}: {e}"))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("cannot inspect baseline {label}: {e}"))?;
    let is_reparse = {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            (fmeta.file_attributes() & 0x0400) != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    if is_reparse || !fmeta.file_type().is_file() {
        return Err(format!("baseline {label} must be a regular file"));
    }
    Ok(file)
}

struct TempCleanup<'a>(Option<&'a Path>);

impl Drop for TempCleanup<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn write_atomic_file(parent: &Path, out: &Path, payload: &[u8]) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".bigsister-baseline-{}-{seq}.tmp",
        std::process::id()
    ));
    let mut tmp = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| format!("cannot create temp baseline {}: {e}", tmp_path.display()))?;
    let mut cleanup = TempCleanup(Some(&tmp_path));
    tmp.write_all(payload)
        .and_then(|()| tmp.sync_all())
        .map_err(|err| format!("cannot write temp baseline: {err}"))?;
    drop(tmp);
    std::fs::rename(&tmp_path, out)
        .map_err(|err| format!("cannot publish baseline {}: {err}", out.display()))?;
    cleanup.0 = None;
    Ok(())
}

pub(super) fn write_baseline(out: &Path, baseline: &SavedBaseline) -> Result<(), String> {
    let val = baseline.to_json()?;
    let payload = format!(
        "{}\n",
        serde_json::to_string_pretty(&val)
            .map_err(|e| format!("cannot serialise baseline: {e}"))?
    );
    if payload.len() > MAX_BASELINE_BYTES {
        return Err(format!(
            "serialised baseline exceeds {MAX_BASELINE_BYTES} bytes ({} bytes)",
            payload.len()
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(out)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(format!(
            "refusing to write baseline to symlink or non-regular file: {}",
            out.display()
        ));
    }
    let parent = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => {
            std::fs::create_dir_all(p)
                .map_err(|e| format!("cannot create baseline folder {}: {e}", p.display()))?;
            p
        }
        _ => Path::new("."),
    };
    write_atomic_file(parent, out, payload.as_bytes())
}

#[cfg(test)]
mod tests;
