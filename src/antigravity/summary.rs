//! Production root-level Antigravity hierarchy summary & direct-usage aggregation.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::{Value, json};

use super::hierarchy::{HierarchyStatus, SessionNode, UsageCount, build_hierarchy};
use super::metadata::{is_safe_conversation_id, read_subagent_json_fallback, resolve_metadata};

/// Validated Antigravity conversation hierarchy and unique-usage rollups for one scanned root.
#[derive(Debug, Default, Clone)]
pub struct AntigravityRootHierarchy {
    pub nodes: BTreeMap<String, SessionNode>,
    pub main_sessions: usize,
    pub subagents: usize,
    pub orphaned_subagents: usize,
    pub malformed_cycles: usize,
    pub metadata_conflicts: usize,
    pub unique_usage: UsageCount,
}

impl AntigravityRootHierarchy {
    /// Whether `path` under `root` is classified as a subagent in the validated hierarchy.
    #[must_use]
    pub fn is_subagent_path(&self, root: &Path, path: &Path) -> bool {
        extract_conv_id(root, path)
            .and_then(|id| self.nodes.get(id))
            .is_some_and(|n| n.status.is_subagent())
    }

    /// Serialises hierarchy summary and per-session direct/inclusive rollups (no prompt text).
    #[must_use]
    pub fn to_json(&self) -> Value {
        let sessions: Vec<Value> = self
            .nodes
            .values()
            .map(|n| {
                json!({
                    "conversation_id": n.conversation_id,
                    "parent_id": n.parent_id,
                    "status": n.status.as_str(),
                    "depth": n.depth,
                    "subagent_type": n.subagent_type,
                    "subagent_role": n.subagent_role,
                    "descendants": n.descendants,
                    "direct_tokens": n.direct_usage.total(),
                    "inclusive_tokens": n.inclusive_usage.total(),
                    "conflict": n.conflict,
                })
            })
            .collect();
        json!({
            "main_sessions": self.main_sessions,
            "subagents": self.subagents,
            "orphaned_subagents": self.orphaned_subagents,
            "malformed_cycles": self.malformed_cycles,
            "metadata_conflicts": self.metadata_conflicts,
            "unique_input_tokens": self.unique_usage.input_tokens,
            "unique_cache_read_tokens": self.unique_usage.cache_read_tokens,
            "unique_output_tokens": self.unique_usage.output_tokens,
            "unique_total_tokens": self.unique_usage.total(),
            "sessions": sessions,
        })
    }
}

/// Extracts the validated conversation ID (first component under `root`).
#[must_use]
pub fn extract_conv_id<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    let id = path
        .strip_prefix(root)
        .ok()?
        .components()
        .next()?
        .as_os_str()
        .to_str()?;
    is_safe_conversation_id(id).then_some(id)
}

/// Resolves metadata, tallies observed `PLANNER_RESPONSE` usage in `[since, until]`,
/// and builds the validated hierarchy graph once for all files in an Antigravity root.
#[must_use]
pub fn summarize_root(
    root: &Path,
    files: &[PathBuf],
    since: Option<Timestamp>,
    until: Option<Timestamp>,
) -> AntigravityRootHierarchy {
    let json_map = read_subagent_json_fallback(root);
    let mut metas = Vec::new();
    let mut direct_usage: HashMap<String, UsageCount> = HashMap::new();
    for path in files {
        let Some(conv_id) = extract_conv_id(root, path) else {
            continue;
        };
        metas.push(resolve_metadata(root, conv_id, &json_map));
        let usage = tally_log_usage(path, since, until);
        direct_usage
            .entry(conv_id.to_owned())
            .or_default()
            .add_assign(usage);
    }
    let nodes = build_hierarchy(&metas, &direct_usage);
    aggregate_summary(nodes)
}

fn aggregate_summary(nodes: BTreeMap<String, SessionNode>) -> AntigravityRootHierarchy {
    let mut summary = AntigravityRootHierarchy {
        nodes,
        ..AntigravityRootHierarchy::default()
    };
    for node in summary.nodes.values() {
        match node.status {
            HierarchyStatus::Main => summary.main_sessions += 1,
            HierarchyStatus::Subagent => summary.subagents += 1,
            HierarchyStatus::OrphanedSubagent => summary.orphaned_subagents += 1,
            HierarchyStatus::MalformedCycle => summary.malformed_cycles += 1,
        }
        if node.conflict.is_some() {
            summary.metadata_conflicts += 1;
        }
        // Each conversation's direct usage is counted once across the root.
        summary.unique_usage.add_assign(node.direct_usage);
    }
    summary
}

fn tally_log_usage(path: &Path, since: Option<Timestamp>, until: Option<Timestamp>) -> UsageCount {
    let Ok(file) = std::fs::File::open(path) else {
        return UsageCount::default();
    };
    let mut total = UsageCount::default();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
            continue;
        }
        if !in_window(&v, since, until) {
            continue;
        }
        total.add_assign(UsageCount {
            input_tokens: v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            cache_read_tokens: v
                .get("cache_read_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens: v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        });
    }
    total
}

fn in_window(v: &Value, since: Option<Timestamp>, until: Option<Timestamp>) -> bool {
    let ts = v
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Timestamp>().ok());
    let Some(t) = ts else {
        return since.is_none() && until.is_none();
    };
    since.is_none_or(|s| t >= s) && until.is_none_or(|u| t < u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_root_covers_edges_statuses_conflicts_and_window_filtering() {
        let base = std::env::temp_dir().join(format!("bigsister-a1-sum-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("brain");
        let sub_dir = root.join("child").join(".system_generated").join("logs");
        std::fs::create_dir_all(&sub_dir).expect("mkdir");
        let log_path = sub_dir.join("transcript.jsonl");
        let content = "\nnot-json\n\
            {\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:00Z\",\"input_tokens\":5}\n\
            {\"type\":\"PLANNER_RESPONSE\",\"input_tokens\":7}\n";
        std::fs::write(&log_path, content).expect("write");

        let outside = base.join("outside.jsonl");
        let missing = root
            .join("ghost")
            .join(".system_generated")
            .join("logs")
            .join("t.jsonl");
        let since: Timestamp = "2026-06-01T00:00:00Z".parse().expect("ts");
        let filtered = summarize_root(
            &root,
            &[outside.clone(), missing.clone(), log_path.clone()],
            Some(since),
            None,
        );
        assert_eq!(filtered.unique_usage.input_tokens, 0);
        let unfiltered = summarize_root(&root, &[log_path], None, None);
        assert_eq!(unfiltered.unique_usage.input_tokens, 12);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn aggregate_summary_tallies_all_statuses_and_conflicts() {
        let mut nodes = BTreeMap::new();
        for (id, status, conflict) in [
            ("m", HierarchyStatus::Main, None),
            ("s", HierarchyStatus::Subagent, Some("c".into())),
            ("o", HierarchyStatus::OrphanedSubagent, None),
            ("y", HierarchyStatus::MalformedCycle, None),
        ] {
            nodes.insert(
                id.into(),
                SessionNode {
                    conversation_id: id.into(),
                    parent_id: None,
                    status,
                    depth: 0,
                    subagent_type: None,
                    subagent_role: None,
                    direct_usage: UsageCount::default(),
                    inclusive_usage: UsageCount::default(),
                    descendants: 0,
                    conflict,
                },
            );
        }
        let agg = aggregate_summary(nodes);
        assert_eq!(
            (
                agg.main_sessions,
                agg.subagents,
                agg.orphaned_subagents,
                agg.malformed_cycles,
                agg.metadata_conflicts
            ),
            (1, 1, 1, 1, 1)
        );
    }
}
