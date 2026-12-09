//! Validated Antigravity parent-child hierarchy graph and unique-usage rollups.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::metadata::{ConversationMetadata, MetadataSource};

/// Observed token usage for a single conversation or rolled up across descendants.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UsageCount {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
}

impl UsageCount {
    /// Total observed tokens across input, cache read and output.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.output_tokens)
    }

    pub fn add_assign(&mut self, other: Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
    }
}

/// Classification of an Antigravity conversation in the validated parent graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyStatus {
    Main,
    Subagent,
    OrphanedSubagent,
    MalformedCycle,
}

impl HierarchyStatus {
    /// Only validated root sessions count as main; attached, orphaned and cyclic
    /// subagents stay in subagent scope rather than silently promoting to main.
    #[must_use]
    pub const fn is_subagent(self) -> bool {
        !matches!(self, Self::Main)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Subagent => "subagent",
            Self::OrphanedSubagent => "orphaned_subagent",
            Self::MalformedCycle => "malformed_cycle",
        }
    }
}

/// Validated node in an Antigravity conversation hierarchy with direct and inclusive rollups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNode {
    pub conversation_id: String,
    pub parent_id: Option<String>,
    pub status: HierarchyStatus,
    pub depth: u32,
    pub subagent_type: Option<String>,
    pub subagent_role: Option<String>,
    pub direct_usage: UsageCount,
    pub inclusive_usage: UsageCount,
    pub descendants: usize,
    pub conflict: Option<String>,
}

const fn source_rank(source: MetadataSource) -> u8 {
    match source {
        MetadataSource::Protobuf => 2,
        MetadataSource::JsonFallback => 1,
        MetadataSource::None => 0,
    }
}

fn deduplicate_metadata(
    metadata: &[ConversationMetadata],
) -> BTreeMap<String, ConversationMetadata> {
    let mut dedup: BTreeMap<String, ConversationMetadata> = BTreeMap::new();
    for item in metadata {
        if let Some(existing) = dedup.get_mut(&item.conversation_id) {
            let parent_differs = existing.parent_conversation_id != item.parent_conversation_id;
            let conflict_note = parent_differs.then(|| {
                format!(
                    "duplicate metadata parent mismatch: {:?} vs {:?}",
                    existing.parent_conversation_id, item.parent_conversation_id
                )
            });
            let prev_conflict = existing.conflict.take();
            let incoming_conflict = item.conflict.clone();
            if source_rank(item.source) > source_rank(existing.source) {
                *existing = item.clone();
                existing.conflict = None;
            }
            let mut merged = prev_conflict;
            for next in [incoming_conflict, conflict_note].into_iter().flatten() {
                merged = Some(match merged {
                    Some(prev) if prev == next => prev,
                    Some(prev) => format!("{prev}; {next}"),
                    None => next,
                });
            }
            existing.conflict = merged;
        } else {
            dedup.insert(item.conversation_id.clone(), item.clone());
        }
    }
    dedup
}

/// Builds the validated parent graph and computes separate direct and inclusive
/// unique-usage rollups (each observed usage event counted once across the tree).
#[must_use]
pub fn build_hierarchy(
    metadata: &[ConversationMetadata],
    direct_usage: &HashMap<String, UsageCount>,
) -> BTreeMap<String, SessionNode> {
    let dedup = deduplicate_metadata(metadata);
    let mut nodes = BTreeMap::new();
    let mut children: HashMap<String, BTreeSet<String>> = HashMap::new();

    for meta in dedup.values() {
        let (status, depth) = classify_node(meta, &dedup);
        let usage = direct_usage
            .get(&meta.conversation_id)
            .copied()
            .unwrap_or_default();
        if status != HierarchyStatus::MalformedCycle
            && let Some(parent) = &meta.parent_conversation_id
            && dedup.contains_key(parent)
        {
            children
                .entry(parent.clone())
                .or_default()
                .insert(meta.conversation_id.clone());
        }
        nodes.insert(
            meta.conversation_id.clone(),
            SessionNode {
                conversation_id: meta.conversation_id.clone(),
                parent_id: meta.parent_conversation_id.clone(),
                status,
                depth,
                subagent_type: meta.subagent_type.clone(),
                subagent_role: meta.subagent_role.clone(),
                direct_usage: usage,
                inclusive_usage: usage,
                descendants: 0,
                conflict: meta.conflict.clone(),
            },
        );
    }

    rollup_inclusive(&mut nodes, &children);
    nodes
}

fn classify_node(
    meta: &ConversationMetadata,
    by_id: &BTreeMap<String, ConversationMetadata>,
) -> (HierarchyStatus, u32) {
    let Some(mut cur_parent) = meta.parent_conversation_id.as_deref() else {
        return if meta.is_subagent_hint() {
            (HierarchyStatus::OrphanedSubagent, 1)
        } else {
            (HierarchyStatus::Main, 0)
        };
    };
    let mut visited = HashSet::new();
    visited.insert(meta.conversation_id.as_str());
    let mut depth = 0u32;
    loop {
        if !visited.insert(cur_parent) {
            return (HierarchyStatus::MalformedCycle, depth.max(1));
        }
        depth = depth.saturating_add(1);
        let Some(parent_meta) = by_id.get(cur_parent) else {
            return (HierarchyStatus::OrphanedSubagent, depth);
        };
        match parent_meta.parent_conversation_id.as_deref() {
            Some(next) => cur_parent = next,
            None if parent_meta.is_subagent_hint() => {
                // Hint-only orphan parent sits at depth 1; its descendants remain orphaned below it.
                return (HierarchyStatus::OrphanedSubagent, depth.saturating_add(1));
            }
            None => return (HierarchyStatus::Subagent, depth),
        }
    }
}

fn rollup_inclusive(
    nodes: &mut BTreeMap<String, SessionNode>,
    children: &HashMap<String, BTreeSet<String>>,
) {
    let mut order: Vec<(u32, String)> = nodes.iter().map(|(id, n)| (n.depth, id.clone())).collect();
    // Process deepest nodes first so each parent aggregates validated descendants once.
    order.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, id) in order {
        let Some(kids) = children.get(&id) else {
            continue;
        };
        let mut total_usage = nodes[&id].direct_usage;
        let mut total_descendants = 0usize;
        for kid in kids {
            if let Some(child_node) = nodes.get(kid) {
                total_usage.add_assign(child_node.inclusive_usage);
                total_descendants = total_descendants
                    .saturating_add(1)
                    .saturating_add(child_node.descendants);
            }
        }
        if let Some(node) = nodes.get_mut(&id) {
            node.inclusive_usage = total_usage;
            node.descendants = total_descendants;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_labels_and_duplicate_metadata_precedence_and_conflicts() {
        assert_eq!(HierarchyStatus::Main.as_str(), "main");
        assert_eq!(HierarchyStatus::Subagent.as_str(), "subagent");
        assert_eq!(
            HierarchyStatus::OrphanedSubagent.as_str(),
            "orphaned_subagent"
        );
        assert_eq!(HierarchyStatus::MalformedCycle.as_str(), "malformed_cycle");

        let mk = |parent: &str, source: MetadataSource| ConversationMetadata {
            conversation_id: "c1".into(),
            parent_conversation_id: Some(parent.into()),
            root_conversation_id: None,
            subagent_type: None,
            subagent_role: None,
            advisory_nesting_depth: None,
            source,
            conflict: None,
        };
        let nodes = build_hierarchy(
            &[
                mk("p0", MetadataSource::None),
                mk("p1", MetadataSource::JsonFallback),
                mk("p2", MetadataSource::Protobuf),
            ],
            &HashMap::new(),
        );
        let c1 = &nodes["c1"];
        assert_eq!(c1.parent_id.as_deref(), Some("p2"));
        let conflict = c1.conflict.as_deref().expect("conflict recorded");
        assert!(conflict.contains("p0") && conflict.contains("p1") && conflict.contains("p2"));
    }

    #[test]
    fn duplicate_metadata_preserves_conflicts_regardless_of_insertion_order() {
        let mk = |source: MetadataSource, conflict: Option<&str>| ConversationMetadata {
            conversation_id: "c1".into(),
            parent_conversation_id: Some("p1".into()),
            root_conversation_id: None,
            subagent_type: None,
            subagent_role: None,
            advisory_nesting_depth: None,
            source,
            conflict: conflict.map(str::to_owned),
        };
        let pb = mk(MetadataSource::Protobuf, None);
        let json_c = mk(MetadataSource::JsonFallback, Some("json-conflict"));
        let pb_first = build_hierarchy(&[pb.clone(), json_c.clone()], &HashMap::new());
        let json_first = build_hierarchy(&[json_c, pb], &HashMap::new());
        assert_eq!(pb_first["c1"].conflict.as_deref(), Some("json-conflict"));
        assert_eq!(json_first["c1"].conflict.as_deref(), Some("json-conflict"));
        let dup = mk(MetadataSource::Protobuf, Some("same"));
        let same_both = build_hierarchy(&[dup.clone(), dup], &HashMap::new());
        assert_eq!(same_both["c1"].conflict.as_deref(), Some("same"));
    }
}
