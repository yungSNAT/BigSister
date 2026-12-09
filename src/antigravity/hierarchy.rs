//! Validated Antigravity parent-child hierarchy graph and unique-usage rollups.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::metadata::ConversationMetadata;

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

/// Builds the validated parent graph and computes separate direct and inclusive
/// unique-usage rollups (each observed usage event counted once across the tree).
#[must_use]
pub fn build_hierarchy(
    metadata: &[ConversationMetadata],
    direct_usage: &HashMap<String, UsageCount>,
) -> BTreeMap<String, SessionNode> {
    let by_id: HashMap<&str, &ConversationMetadata> = metadata
        .iter()
        .map(|m| (m.conversation_id.as_str(), m))
        .collect();
    let mut nodes = BTreeMap::new();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();

    for meta in metadata {
        let (status, depth) = classify_node(meta, &by_id);
        let usage = direct_usage
            .get(&meta.conversation_id)
            .copied()
            .unwrap_or_default();
        if status == HierarchyStatus::Subagent
            && let Some(parent) = &meta.parent_conversation_id
        {
            children
                .entry(parent.clone())
                .or_default()
                .push(meta.conversation_id.clone());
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
    by_id: &HashMap<&str, &ConversationMetadata>,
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
            None => return (HierarchyStatus::Subagent, depth),
        }
    }
}

fn rollup_inclusive(
    nodes: &mut BTreeMap<String, SessionNode>,
    children: &HashMap<String, Vec<String>>,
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
