//! Compact identifiers, single-pass Claude line scanning, and slim prepared record types.

use std::sync::LazyLock;

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
use jiff::Timestamp;

use super::LineHints;
use super::json_scan::{scan_slim_assistant, scan_slim_user};

/// A string identifier stored inline with zero heap allocations for strings up to 39 bytes
/// (covering all 36-byte UUIDs, 32-byte synthetic IDs, Claude message IDs and model names),
/// falling back to `Box<str>` otherwise.
///
/// The two variants partition `&str` by byte length (`<= 39` vs `> 39`) and `Inline`
/// zero-pads unused bytes, so derived `PartialEq`, `Eq` and `Hash` match string equality
/// exactly, including case.
#[derive(Clone, Debug)]
pub(crate) enum CompactId {
    Inline { len: u8, buf: [u8; 39] },
    Heap(Box<str>),
}

impl PartialEq for CompactId {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for CompactId {}

impl PartialEq<&str> for CompactId {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialOrd for CompactId {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CompactId {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl std::hash::Hash for CompactId {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl CompactId {
    #[must_use]
    pub(crate) fn from_str(s: &str) -> Self {
        let bytes = s.as_bytes();
        if bytes.len() <= 39 {
            let mut buf = [0u8; 39];
            buf[..bytes.len()].copy_from_slice(bytes);
            #[expect(clippy::cast_possible_truncation, reason = "len <= 39 fits in u8")]
            return Self::Inline {
                len: bytes.len() as u8,
                buf,
            };
        }
        Self::Heap(s.into())
    }

    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => {
                std::str::from_utf8(&buf[..usize::from(*len)]).unwrap_or("")
            }
            Self::Heap(s) => s,
        }
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }

    #[must_use]
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Inline { .. } => 0,
            Self::Heap(s) => s.len(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) enum OptU64 {
    #[default]
    Missing,
    Null,
    Num(u64),
    Other,
}

impl OptU64 {
    #[must_use]
    pub(crate) fn as_u64(self) -> Option<u64> {
        match self {
            Self::Num(n) => Some(n),
            Self::Missing | Self::Null | Self::Other => None,
        }
    }

    #[must_use]
    pub(crate) fn as_nullable_u64(self) -> Option<u64> {
        match self {
            Self::Missing | Self::Null => Some(0),
            Self::Num(n) => Some(n),
            Self::Other => None,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) enum SlimCacheCreation {
    #[default]
    Missing,
    Invalid,
    Present {
        five: OptU64,
        hour: OptU64,
    },
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SlimUsage {
    pub(crate) input: OptU64,
    pub(crate) output: OptU64,
    pub(crate) cache_read: OptU64,
    pub(crate) cache_write: OptU64,
    pub(crate) cache_creation: SlimCacheCreation,
}

impl SlimUsage {
    #[must_use]
    pub(crate) fn input_tokens(&self) -> Option<u64> {
        self.input
            .as_u64()?
            .checked_add(self.cache_write.as_nullable_u64()?)?
            .checked_add(self.cache_read.as_nullable_u64()?)
    }
}

#[derive(Clone, Default)]
pub(crate) enum OptLabel {
    #[default]
    Missing,
    Str(CompactId),
    Invalid,
}

impl OptLabel {
    #[must_use]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Str(id) => id.heap_bytes(),
            Self::Missing | Self::Invalid => 0,
        }
    }
}

/// Metadata extracted from a plain Claude `assistant` line with zero `serde_json::Value`
/// allocations.
#[derive(Clone, Default)]
pub(crate) struct SlimAssistant {
    pub(crate) is_assistant: bool,
    pub(crate) uuid: Option<CompactId>,
    pub(crate) parent_uuid: Option<CompactId>,
    pub(crate) timestamp: Option<Timestamp>,
    pub(crate) session_id: Option<CompactId>,
    pub(crate) effort: OptLabel,
    pub(crate) attribution_agent: OptLabel,
    pub(crate) git_branch: Option<CompactId>,
    pub(crate) entrypoint: Option<CompactId>,
    pub(crate) cwd: OptLabel,
    pub(crate) message_is_object: bool,
    pub(crate) msg_id: Option<CompactId>,
    pub(crate) model: Option<CompactId>,
    pub(crate) usage: Option<SlimUsage>,
}

impl SlimAssistant {
    #[must_use]
    pub(crate) fn heap_bytes(&self) -> usize {
        let opt = |id: &Option<CompactId>| id.as_ref().map_or(0, CompactId::heap_bytes);
        opt(&self.uuid)
            + opt(&self.parent_uuid)
            + opt(&self.session_id)
            + self.effort.heap_bytes()
            + self.attribution_agent.heap_bytes()
            + opt(&self.git_branch)
            + opt(&self.entrypoint)
            + self.cwd.heap_bytes()
            + opt(&self.msg_id)
            + opt(&self.model)
    }
}

/// Outcome of scanning a plain Claude `assistant` line without building a `serde_json::Value`.
pub(super) enum SlimParse<T> {
    Parsed(T),
    Fallback,
    Invalid,
}

/// A slim prepared Claude assistant record and whether its time falls in the scan window.
#[doc(hidden)]
pub struct SlimRecord<'a> {
    pub(crate) data: &'a SlimAssistant,
    pub(crate) in_window: bool,
}

/// Metadata extracted from a plain Claude `user` line when only `Context` matched.
pub(crate) struct SlimUser {
    pub(crate) uuid: Option<CompactId>,
    pub(crate) timestamp: Option<Timestamp>,
}

impl SlimUser {
    #[must_use]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.uuid.as_ref().map_or(0, CompactId::heap_bytes)
    }
}

/// Bit constants for single-pass [`claude_scan`] matching over Claude JSONL lines.
pub(crate) mod bits {
    pub const TYPE_ASSISTANT: u64 = 1 << 0;
    pub const TYPE_USER: u64 = 1 << 1;
    pub const ASSISTANT_Q: u64 = 1 << 2;
    pub const TOOL_USE_Q: u64 = 1 << 3;
    pub const TOOL_RESULT_Q: u64 = 1 << 4;
    pub const COMPACT_Q: u64 = 1 << 5;
    pub const ATTACHMENT_TYPE: u64 = 1 << 6;
    pub const API_SHAPE_TYPE: u64 = 1 << 7;
    pub const HOOK_TYPE: u64 = 1 << 8;
    pub const SKILL_LISTING_TYPE: u64 = 1 << 9;
    pub const SLASH: u64 = 1 << 10;
    pub const API_REQUEST_Q: u64 = 1 << 11;
    pub const API_SHAPE_Q: u64 = 1 << 12;
    pub const DEFERRED_TOOLS_Q: u64 = 1 << 13;
    pub const MCP_TOOLS_Q: u64 = 1 << 14;
    pub const TOOLS_DELTA_Q: u64 = 1 << 15;
    pub const REWIND_Q: u64 = 1 << 16;
    pub const MICROCOMPACT_Q: u64 = 1 << 17;
    pub const RAW_API_REQUEST: u64 = 1 << 18;
    pub const RAW_TOOL_USE: u64 = 1 << 19;
    pub const RAW_TOOL_RESULT: u64 = 1 << 20;
    pub const RAW_COMPACT: u64 = 1 << 21;
    pub const RAW_ATTACHMENT: u64 = 1 << 22;
    pub const RAW_DEFERRED: u64 = 1 << 23;
    pub const RAW_MCP_TOOLS: u64 = 1 << 24;
    pub const RAW_TOOLS_DELTA: u64 = 1 << 25;
    pub const RAW_REWIND: u64 = 1 << 26;
    pub const RAW_MICROCOMPACT: u64 = 1 << 27;
    pub const RAW_SKILL_LISTING: u64 = 1 << 28;
    pub const RAW_HOOK: u64 = 1 << 29;
    pub const UNICODE_ESC: u64 = 1 << 30;
    pub const TYPE_API_REQUEST_PREFIX: u64 = 1 << 32;
    pub const CWD_Q: u64 = 1 << 33;
    pub const MCP_INSTRUCTIONS_Q: u64 = 1 << 34;
    pub const PROMPT_SNAPSHOT_Q: u64 = 1 << 35;

    pub const CACHE_META: u64 = API_REQUEST_Q
        | API_SHAPE_Q
        | DEFERRED_TOOLS_Q
        | MCP_TOOLS_Q
        | TOOLS_DELTA_Q
        | MCP_INSTRUCTIONS_Q
        | PROMPT_SNAPSHOT_Q
        | REWIND_Q
        | MICROCOMPACT_Q;

    pub const TOOL_OR_COMPACT: u64 = RAW_TOOL_USE | RAW_TOOL_RESULT | RAW_COMPACT;

    pub const NON_PRUNABLE: u64 = RAW_API_REQUEST
        | RAW_TOOL_USE
        | RAW_TOOL_RESULT
        | RAW_COMPACT
        | RAW_ATTACHMENT
        | RAW_DEFERRED
        | RAW_MCP_TOOLS
        | RAW_TOOLS_DELTA
        | MCP_INSTRUCTIONS_Q
        | PROMPT_SNAPSHOT_Q
        | RAW_REWIND
        | RAW_MICROCOMPACT
        | RAW_SKILL_LISTING
        | SLASH
        | RAW_HOOK
        | UNICODE_ESC;
}

const CLAUDE_PATTERNS: [&str; 36] = [
    "\"type\":\"assistant\"",
    "\"type\":\"user\"",
    "\"assistant\"",
    "\"tool_use\"",
    "\"tool_result\"",
    "\"compact_boundary\"",
    "\"type\":\"attachment\"",
    "\"type\":\"api-request-shape\"",
    "\"type\":\"hook_",
    "\"type\":\"skill_listing\"",
    "<command-name>",
    "\"api-request\"",
    "\"api-request-shape\"",
    "\"deferred_tools_delta\"",
    "\"mcp_tools_delta\"",
    "\"tools_delta\"",
    "\"rewind",
    "\"microcompact",
    "api-request",
    "tool_use",
    "tool_result",
    "compact_boundary",
    "attachment",
    "deferred_tools_delta",
    "mcp_tools_delta",
    "tools_delta",
    "rewind",
    "microcompact",
    "skill_listing",
    "hook_",
    "\\u",
    "\"message\":{\"model\":\"",
    "\"type\":\"api-request",
    "\"cwd\"",
    "\"mcp_instructions_delta\"",
    "\"prompt_snapshot\"",
];

static CLAUDE_AC: LazyLock<AhoCorasick> = LazyLock::new(|| {
    AhoCorasick::builder()
        .kind(Some(AhoCorasickKind::DFA))
        .match_kind(MatchKind::Standard)
        .build(CLAUDE_PATTERNS)
        .expect("static Claude prefilter patterns compile")
});

/// Result of a single-pass Aho-Corasick scan over one Claude JSONL line.
#[derive(Clone, Copy)]
pub(super) struct ClaudeLineScan {
    pub(super) mask: u64,
    pub(super) model_end: Option<usize>,
}

impl ClaudeLineScan {
    pub(super) fn scan(line: &str) -> Self {
        let mut mask = 0u64;
        let mut model_end = None;
        for m in CLAUDE_AC.find_overlapping_iter(line) {
            let idx = m.pattern().as_usize();
            mask |= 1u64 << idx;
            if idx == 31 && model_end.is_none() {
                model_end = Some(m.end());
            }
        }
        Self { mask, model_end }
    }

    pub(super) fn model_name(self, line: &str) -> Option<&str> {
        let end = self.model_end?;
        let model = line[end..].split('"').next().unwrap_or("");
        (model != "<synthetic>").then_some(model)
    }

    pub(super) fn hints(self) -> LineHints {
        let mut h = 0u8;
        if self.mask & bits::ASSISTANT_Q != 0 {
            h |= LineHints::ASSISTANT;
        }
        if self.mask & bits::TOOL_USE_Q != 0 {
            h |= LineHints::TOOL_USE;
        }
        if self.mask & bits::TOOL_RESULT_Q != 0 {
            h |= LineHints::TOOL_RESULT;
        }
        if self.mask & bits::COMPACT_Q != 0 {
            h |= LineHints::COMPACT_BOUNDARY;
        }
        if self.mask & bits::ATTACHMENT_TYPE != 0 {
            h |= LineHints::ATTACHMENT;
        }
        if self.mask & bits::API_SHAPE_TYPE != 0 {
            h |= LineHints::API_REQUEST_SHAPE;
        }
        LineHints::from_bits(h)
    }

    pub(super) fn can_prune(self) -> bool {
        self.mask & bits::NON_PRUNABLE == 0
    }

    pub(super) fn has_tool_or_compact(self) -> bool {
        self.mask & bits::TOOL_OR_COMPACT != 0
    }
}

/// Strictly validates `line` as JSON and extracts only `(is_api_request, uuid, timestamp)`.
pub(super) fn parse_slim_user(line: &str) -> Option<SlimUser> {
    scan_slim_user(line)
}

/// Strictly validates `line` as JSON and extracts only the metadata fields read by
/// `Feed`, `Models`, `Cache` and `Startup`, or requests fallback for reserved serde keys.
pub(super) fn parse_slim_assistant(line: &str) -> SlimParse<SlimAssistant> {
    scan_slim_assistant(line)
}
