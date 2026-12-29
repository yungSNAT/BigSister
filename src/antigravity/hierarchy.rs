//! Validated Antigravity parent-child hierarchy graph and unique-usage rollups.

use std::collections::{BTreeMap, BTreeSet, HashMap};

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

    let mut memo = HashMap::with_capacity(dedup.len());
    let mut path = Vec::new();
    let mut in_path = HashMap::new();

    for meta in dedup.values() {
        let (status, depth) = resolve_node(meta, &dedup, &mut memo, &mut path, &mut in_path);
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

#[derive(Clone, Copy)]
enum Resolved {
    Main,
    Subagent(u32),
    Orphaned(u32),
    Cycle(u32),
}

impl Resolved {
    fn into_pair(self) -> (HierarchyStatus, u32) {
        match self {
            Self::Main => (HierarchyStatus::Main, 0),
            Self::Subagent(d) => (HierarchyStatus::Subagent, d),
            Self::Orphaned(d) => (HierarchyStatus::OrphanedSubagent, d),
            Self::Cycle(offset) => (HierarchyStatus::MalformedCycle, offset.max(1)),
        }
    }

    fn parent_step(self) -> Self {
        match self {
            Self::Main => Self::Subagent(1),
            Self::Subagent(d) => Self::Subagent(d.saturating_add(1)),
            Self::Orphaned(d) => Self::Orphaned(d.saturating_add(1)),
            Self::Cycle(offset) => Self::Cycle(offset.saturating_add(1)),
        }
    }
}

fn resolve_node<'a>(
    start: &'a ConversationMetadata,
    by_id: &'a BTreeMap<String, ConversationMetadata>,
    memo: &mut HashMap<&'a str, Resolved>,
    path: &mut Vec<&'a str>,
    in_path: &mut HashMap<&'a str, usize>,
) -> (HierarchyStatus, u32) {
    path.clear();
    in_path.clear();
    let mut cur = start;
    let mut tail = loop {
        let id = cur.conversation_id.as_str();
        if let Some(&res) = memo.get(id) {
            break res;
        }
        if let Some(&cycle_start) = in_path.get(id) {
            let cycle_len = u32::try_from(path.len() - cycle_start).unwrap_or(u32::MAX);
            let cycle_res = Resolved::Cycle(cycle_len.saturating_sub(1));
            for cyc_id in path.drain(cycle_start..) {
                memo.insert(cyc_id, cycle_res);
            }
            break cycle_res;
        }
        in_path.insert(id, path.len());
        path.push(id);
        let Some(parent_id) = cur.parent_conversation_id.as_deref() else {
            let base = if cur.is_subagent_hint() {
                Resolved::Orphaned(1)
            } else {
                Resolved::Main
            };
            memo.insert(id, base);
            path.pop();
            break base;
        };
        let Some(parent_meta) = by_id.get(parent_id) else {
            let base = Resolved::Orphaned(1);
            memo.insert(id, base);
            path.pop();
            break base;
        };
        cur = parent_meta;
    };
    for &id in path.iter().rev() {
        tail = tail.parent_step();
        memo.insert(id, tail);
    }
    tail.into_pair()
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

    fn meta(id: &str, parent: Option<&str>, role: Option<&str>) -> ConversationMetadata {
        ConversationMetadata {
            conversation_id: id.into(),
            parent_conversation_id: parent.map(str::to_owned),
            root_conversation_id: None,
            subagent_type: None,
            subagent_role: role.map(str::to_owned),
            advisory_nesting_depth: None,
            source: MetadataSource::Protobuf,
            conflict: None,
        }
    }

    fn naive_classify(
        start: &ConversationMetadata,
        by_id: &BTreeMap<String, ConversationMetadata>,
    ) -> (HierarchyStatus, u32) {
        let Some(mut cur_parent) = start.parent_conversation_id.as_deref() else {
            return if start.is_subagent_hint() {
                (HierarchyStatus::OrphanedSubagent, 1)
            } else {
                (HierarchyStatus::Main, 0)
            };
        };
        let mut visited = std::collections::HashSet::new();
        visited.insert(start.conversation_id.as_str());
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
                    return (HierarchyStatus::OrphanedSubagent, depth.saturating_add(1));
                }
                None => return (HierarchyStatus::Subagent, depth),
            }
        }
    }

    fn assert_matches_naive(metas: &[ConversationMetadata]) {
        let dedup = deduplicate_metadata(metas);
        let nodes = build_hierarchy(metas, &HashMap::new());
        for (id, item) in &dedup {
            let expected = naive_classify(item, &dedup);
            let node = &nodes[id];
            assert_eq!(
                (node.status, node.depth),
                expected,
                "mismatch for node {id}"
            );
        }
    }

    #[test]
    fn classify_handles_cycles_lassos_orphans_hints_and_shared_ancestors() {
        let metas = vec![
            // Main tree with shared ancestor
            meta("root", None, None),
            meta("a", Some("root"), None),
            meta("b1", Some("a"), None),
            meta("b2", Some("a"), None),
            meta("c", Some("b1"), None),
            // Missing-parent orphan chain
            meta("o1", Some("missing"), None),
            meta("o2", Some("o1"), None),
            meta("o3", Some("o2"), None),
            // Hint-only orphan chain
            meta("h1", None, Some("worker")),
            meta("h2", Some("h1"), None),
            meta("h3", Some("h2"), None),
            // Self-loop and lasso-into-lasso feeding self-loop
            meta("self", Some("self"), None),
            meta("sl1", Some("self"), None),
            meta("sl2", Some("sl1"), None),
            meta("sl3", Some("sl2"), None),
            // 2-cycle with lasso
            meta("c2a", Some("c2b"), None),
            meta("c2b", Some("c2a"), None),
            meta("l2", Some("c2a"), None),
            // 3-cycle with 2-node lasso (names ordered so lasso resolves first)
            meta("a_l3a", Some("a_l3b"), None),
            meta("a_l3b", Some("z_c3a"), None),
            meta("z_c3a", Some("z_c3b"), None),
            meta("z_c3b", Some("z_c3c"), None),
            meta("z_c3c", Some("z_c3a"), None),
        ];
        assert_matches_naive(&metas);
        let nodes = build_hierarchy(&metas, &HashMap::new());
        let expected = [
            ("self", HierarchyStatus::MalformedCycle, 1),
            ("sl1", HierarchyStatus::MalformedCycle, 1),
            ("sl2", HierarchyStatus::MalformedCycle, 2),
            ("sl3", HierarchyStatus::MalformedCycle, 3),
            ("c2a", HierarchyStatus::MalformedCycle, 1),
            ("l2", HierarchyStatus::MalformedCycle, 2),
            ("z_c3a", HierarchyStatus::MalformedCycle, 2),
            ("a_l3b", HierarchyStatus::MalformedCycle, 3),
            ("a_l3a", HierarchyStatus::MalformedCycle, 4),
            ("o3", HierarchyStatus::OrphanedSubagent, 3),
            ("h3", HierarchyStatus::OrphanedSubagent, 3),
            ("c", HierarchyStatus::Subagent, 3),
        ];
        for (id, status, depth) in expected {
            assert_eq!((nodes[id].status, nodes[id].depth), (status, depth), "{id}");
        }
        assert_eq!(nodes["root"].descendants, 4);
    }

    #[test]
    fn classify_deep_chain() {
        let mut chain = Vec::with_capacity(2_000);
        let mut usage = HashMap::with_capacity(2_000);
        for i in 0..2_000usize {
            let id = format!("n{i:04}");
            let parent = (i > 0).then(|| format!("n{:04}", i - 1));
            chain.push(meta(&id, parent.as_deref(), None));
            usage.insert(
                id,
                UsageCount {
                    input_tokens: 1,
                    cache_read_tokens: 0,
                    output_tokens: 0,
                },
            );
        }
        let tree = build_hierarchy(&chain, &usage);
        assert_eq!(
            (tree["n0000"].status, tree["n0000"].depth),
            (HierarchyStatus::Main, 0)
        );
        assert_eq!(tree["n0000"].descendants, 1_999);
        assert_eq!(tree["n0000"].inclusive_usage.total(), 2_000);
        assert_eq!(
            (tree["n1999"].status, tree["n1999"].depth),
            (HierarchyStatus::Subagent, 1_999)
        );
    }

    #[test]
    fn classify_differential_parity_random_graphs() {
        let mut state: u64 = 0xd1b5_4a32_d192_ed03;
        let mut next = || -> u64 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..100 {
            let n = usize::try_from(next() % 24).expect("fits usize");
            let metas: Vec<ConversationMetadata> = (0..n)
                .map(|i| {
                    let id = format!("g{i:02}");
                    let choice = next() % (u64::try_from(n).expect("fits u64") + 4);
                    if choice == 0 {
                        meta(&id, None, None)
                    } else if choice == 1 {
                        meta(&id, None, Some("sub"))
                    } else if choice == 2 {
                        meta(&id, Some("missing"), None)
                    } else {
                        let p = format!("g{:02}", choice - 3);
                        meta(&id, Some(&p), None)
                    }
                })
                .collect();
            assert_matches_naive(&metas);
        }
    }
}
