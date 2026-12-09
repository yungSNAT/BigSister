//! Bounded Protobuf metadata decoder (`CortexTrajectoryMetadata`) and JSON fallback
//! for Antigravity desktop and CLI conversations.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, MAIN_DB};
use serde_json::Value;

/// Maximum Protobuf metadata blob size (1 MiB).
pub const MAX_PROTO_BYTES: usize = 1 << 20;
/// Maximum SQLite database snapshot size (64 MiB).
const MAX_DB_BYTES: u64 = 64 << 20;
/// Maximum JSON subagent descriptor file size (64 KiB).
const MAX_JSON_BYTES: u64 = 64 << 10;

/// Where resolved conversation hierarchy metadata came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataSource {
    Protobuf,
    JsonFallback,
    None,
}

/// Decoded `exa.cortex_pb.CortexTrajectoryMetadata` fields used for hierarchy.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProtobufMetadata {
    pub parent_conversation_id: Option<String>,
    pub root_conversation_id: Option<String>,
    pub subagent_type: Option<String>,
    pub subagent_role: Option<String>,
    pub advisory_nesting_depth: Option<u32>,
}

/// Fallback metadata read from `brain/<parent>/.system_generated/subagents/<child>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonSubagentMeta {
    pub parent_conversation_id: String,
    pub subagent_type: Option<String>,
    pub subagent_role: Option<String>,
    pub conflict: Option<String>,
}

/// Resolved hierarchy metadata for one Antigravity conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationMetadata {
    pub conversation_id: String,
    pub parent_conversation_id: Option<String>,
    pub root_conversation_id: Option<String>,
    pub subagent_type: Option<String>,
    pub subagent_role: Option<String>,
    pub advisory_nesting_depth: Option<u32>,
    pub source: MetadataSource,
    pub conflict: Option<String>,
}

impl ConversationMetadata {
    /// Whether metadata marks this conversation as a subagent (even if its parent is absent).
    #[must_use]
    pub fn is_subagent_hint(&self) -> bool {
        self.parent_conversation_id.is_some()
            || self.subagent_type.is_some()
            || self.subagent_role.is_some()
            || self.advisory_nesting_depth.is_some_and(|d| d > 0)
    }
}

/// Accepts only single-segment ASCII identifiers (`[A-Za-z0-9_-]`, 1..=128 bytes).
/// Rejects path traversal (`..`, `/`, `\`) and NUL/control characters.
#[must_use]
pub fn is_safe_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Decodes `exa.cortex_pb.CortexTrajectoryMetadata` wire bytes with strict bounds.
///
/// # Errors
/// Returns a diagnostic message on oversized input, truncated fields, invalid wire types,
/// invalid UTF-8 in string fields, or unsafe conversation identifiers.
pub fn decode_cortex_metadata_protobuf(bytes: &[u8]) -> Result<ProtobufMetadata, String> {
    if bytes.len() > MAX_PROTO_BYTES {
        return Err(format!("protobuf metadata exceeds {MAX_PROTO_BYTES} bytes"));
    }
    let mut out = ProtobufMetadata::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field, wire) = read_tag(bytes, &mut pos)?;
        match (field, wire) {
            (5, 2) => out.parent_conversation_id = Some(read_safe_id(bytes, &mut pos, "parent")?),
            (6, 2) => out.root_conversation_id = Some(read_safe_id(bytes, &mut pos, "root")?),
            (8, 2) => {
                let sub = read_len_slice(bytes, &mut pos)?;
                let (t, r) = decode_subagent_spec(sub)?;
                out.subagent_type = t;
                out.subagent_role = r;
            }
            (17, 0) => {
                let raw = read_varint(bytes, &mut pos)?;
                let val = i32::try_from(raw)
                    .ok()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| "invalid nesting_depth varint".to_owned())?;
                out.advisory_nesting_depth = Some(val);
            }
            _ => skip_wire_value(bytes, &mut pos, wire)?,
        }
    }
    Ok(out)
}

fn decode_subagent_spec(bytes: &[u8]) -> Result<(Option<String>, Option<String>), String> {
    let (mut type_name, mut role) = (None, None);
    let mut pos = 0;
    while pos < bytes.len() {
        let (field, wire) = read_tag(bytes, &mut pos)?;
        match (field, wire) {
            (1, 2) => type_name = Some(read_utf8_string(bytes, &mut pos, 256)?),
            (2, 2) => role = Some(read_utf8_string(bytes, &mut pos, 256)?),
            // Field 3 is initial_prompt: intentionally skipped, never exported.
            _ => skip_wire_value(bytes, &mut pos, wire)?,
        }
    }
    Ok((type_name, role))
}

fn read_tag(bytes: &[u8], pos: &mut usize) -> Result<(u32, u8), String> {
    let tag = read_varint(bytes, pos)?;
    let field = u32::try_from(tag >> 3).map_err(|_| "protobuf field number overflow")?;
    if field == 0 {
        return Err("protobuf field number 0 is invalid".to_owned());
    }
    Ok((field, (tag & 0x07) as u8))
}

fn read_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*pos).ok_or("truncated protobuf varint")?;
        *pos += 1;
        if shift == 63 && byte > 1 {
            return Err("protobuf varint overflow".to_owned());
        }
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
    }
}

fn read_len_slice<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = usize::try_from(read_varint(bytes, pos)?).map_err(|_| "protobuf length overflow")?;
    let end = pos.checked_add(len).ok_or("protobuf length overflow")?;
    let slice = bytes.get(*pos..end).ok_or("truncated protobuf field")?;
    *pos = end;
    Ok(slice)
}

fn read_utf8_string(bytes: &[u8], pos: &mut usize, cap: usize) -> Result<String, String> {
    let slice = read_len_slice(bytes, pos)?;
    if slice.len() > cap {
        return Err(format!("protobuf string exceeds {cap} bytes"));
    }
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| "invalid UTF-8 in protobuf string".to_owned())
}

fn read_safe_id(bytes: &[u8], pos: &mut usize, label: &str) -> Result<String, String> {
    let id = read_utf8_string(bytes, pos, 128)?;
    if !is_safe_conversation_id(&id) {
        return Err(format!("unsafe {label} conversation id"));
    }
    Ok(id)
}

fn skip_wire_value(bytes: &[u8], pos: &mut usize, wire: u8) -> Result<(), String> {
    match wire {
        0 => {
            let _ = read_varint(bytes, pos)?;
            Ok(())
        }
        1 => advance(bytes, pos, 8),
        2 => {
            let _ = read_len_slice(bytes, pos)?;
            Ok(())
        }
        5 => advance(bytes, pos, 4),
        _ => Err(format!("unsupported protobuf wire type {wire}")),
    }
}

fn advance(bytes: &[u8], pos: &mut usize, count: usize) -> Result<(), String> {
    let end = pos.checked_add(count).ok_or("protobuf offset overflow")?;
    if end > bytes.len() {
        return Err("truncated fixed protobuf field".to_owned());
    }
    *pos = end;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DbStamp {
    len: u64,
    modified: SystemTime,
    wal: Option<u64>,
    journal: Option<u64>,
    shm: bool,
}

impl DbStamp {
    fn of(db: &Path) -> Option<Self> {
        let meta = std::fs::symlink_metadata(db).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        let beside = |suffix: &str| {
            let mut name = db.as_os_str().to_owned();
            name.push(suffix);
            std::fs::metadata(Path::new(&name))
        };
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            wal: beside("-wal").ok().map(|w| w.len()),
            journal: beside("-journal").ok().map(|j| j.len()),
            shm: beside("-shm").is_ok(),
        })
    }
}

/// Reads `trajectory_metadata_blob.data` from `conversations/<id>.db` via a read-only
/// in-memory snapshot with an SQLite authoriser restricting reads to that table only.
///
/// # Errors
/// Returns a safe diagnostic without table contents if the DB is active, oversized,
/// inconsistent, or fails decoding.
pub fn read_sqlite_metadata(db: &Path) -> Result<Option<ProtobufMetadata>, String> {
    read_sqlite_metadata_with(db, MAX_DB_BYTES, || {})
}

fn read_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("file exceeds {max_bytes} byte cap"));
    }
    Ok(buf)
}

fn read_sqlite_metadata_with(
    db: &Path,
    max_bytes: u64,
    during: impl FnOnce(),
) -> Result<Option<ProtobufMetadata>, String> {
    let Some(stamp) = DbStamp::of(db) else {
        return Ok(None);
    };
    if stamp.len > max_bytes {
        return Err("antigravity conversation db exceeds size cap".to_owned());
    }
    if stamp.wal.is_some_and(|l| l > 0) || stamp.journal.is_some_and(|l| l > 0) {
        return Err("antigravity conversation db has active WAL or journal".to_owned());
    }
    let copy = read_bounded(db, max_bytes)?;
    during();
    let second = read_bounded(db, max_bytes)?;
    if copy != second || DbStamp::of(db) != Some(stamp) {
        return Err("antigravity conversation db changed during copy".to_owned());
    }
    let conn = open_readonly_snapshot(copy)?;
    query_trajectory_blob(&conn)
}

fn open_readonly_snapshot(mut copy: Vec<u8>) -> Result<Connection, String> {
    if let Some(versions) = copy.get_mut(18..20) {
        versions.fill(1);
    }
    let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
    let len = copy.len();
    conn.deserialize_read_exact(MAIN_DB, copy.as_slice(), len, true)
        .map_err(|e| e.to_string())?;
    let check: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    verify_quick_check(&check)?;
    conn.authorizer(Some(authorize_metadata_read))
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

fn verify_quick_check(check: &str) -> Result<(), String> {
    if check == "ok" {
        Ok(())
    } else {
        Err("antigravity conversation db failed quick_check".to_owned())
    }
}

fn authorize_metadata_read(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Select | AuthAction::Function { .. } => Authorization::Allow,
        AuthAction::Read {
            table_name: "trajectory_metadata_blob",
            ..
        } => Authorization::Allow,
        _ => Authorization::Deny,
    }
}

fn query_trajectory_blob(conn: &Connection) -> Result<Option<ProtobufMetadata>, String> {
    let mut stmt = match conn.prepare("SELECT data FROM trajectory_metadata_blob LIMIT 1") {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    let blob: Option<Vec<u8>> = match stmt.query_row([], |r| r.get(0)) {
        Ok(b) => Some(b),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(_) => return Err("failed to read trajectory_metadata_blob".to_owned()),
    };
    match blob {
        Some(bytes) => decode_cortex_metadata_protobuf(&bytes).map(Some),
        None => Ok(None),
    }
}

/// Scans `brain/<parent>/.system_generated/subagents/<child>.json` in deterministic
/// lexicographical order as fallback metadata, recording conflicting parent claims.
#[must_use]
pub fn read_subagent_json_fallback(brain_root: &Path) -> HashMap<String, JsonSubagentMeta> {
    let mut out = HashMap::new();
    let Ok(entries) = std::fs::read_dir(brain_root) else {
        return out;
    };
    let mut parents: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            is_safe_conversation_id(&id).then(|| (id, e.path()))
        })
        .collect();
    parents.sort_by(|a, b| a.0.cmp(&b.0));
    for (parent_id, dir_path) in parents {
        let sub_dir = dir_path.join(".system_generated").join("subagents");
        collect_subagent_dir(&sub_dir, &parent_id, &mut out);
    }
    out
}

fn collect_subagent_dir(
    sub_dir: &Path,
    parent_id: &str,
    out: &mut HashMap<String, JsonSubagentMeta>,
) {
    let Ok(files) = std::fs::read_dir(sub_dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = files.flatten().map(|f| f.path()).collect();
    paths.sort();
    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if !std::fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() <= MAX_JSON_BYTES)
        {
            continue;
        }
        if let Some((child_id, item)) = parse_subagent_json(&path, parent_id) {
            record_json_meta(out, child_id, item);
        }
    }
}

fn record_json_meta(
    out: &mut HashMap<String, JsonSubagentMeta>,
    child_id: String,
    item: JsonSubagentMeta,
) {
    if let Some(existing) = out.get_mut(&child_id) {
        if existing.parent_conversation_id != item.parent_conversation_id {
            let note = format!(
                "conflicting json parents: {} vs {}",
                existing.parent_conversation_id, item.parent_conversation_id
            );
            existing.conflict = Some(match existing.conflict.take() {
                Some(prev) => format!("{prev}; {note}"),
                None => note,
            });
        }
    } else {
        out.insert(child_id, item);
    }
}

fn parse_subagent_json(path: &Path, parent_id: &str) -> Option<(String, JsonSubagentMeta)> {
    let bytes = read_bounded(path, MAX_JSON_BYTES).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let val: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let stem = path.file_stem()?.to_str()?;
    let child_id = val
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or(stem);
    if !is_safe_conversation_id(child_id) {
        return None;
    }
    let desc = val.get("subagentDescriptor");
    let subagent_type = desc
        .and_then(|d| d.get("typeName"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let subagent_role = desc
        .and_then(|d| d.get("role"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some((
        child_id.to_owned(),
        JsonSubagentMeta {
            parent_conversation_id: parent_id.to_owned(),
            subagent_type,
            subagent_role,
            conflict: None,
        },
    ))
}

/// Resolves metadata for `conv_id` with deterministic precedence:
/// Protobuf (`conversations/<id>.db`) > JSON fallback (`brain/<parent>/.../subagents/<id>.json`).
#[must_use]
pub fn resolve_metadata(
    brain_root: &Path,
    conv_id: &str,
    json_map: &HashMap<String, JsonSubagentMeta>,
) -> ConversationMetadata {
    let proto = if is_safe_conversation_id(conv_id) {
        brain_root
            .parent()
            .map(|p| p.join("conversations").join(format!("{conv_id}.db")))
            .and_then(|db| read_sqlite_metadata(&db).ok().flatten())
    } else {
        None
    };
    let json_meta = json_map.get(conv_id);
    merge_metadata(conv_id, proto, json_meta)
}

fn proto_conflicts(pb: &ProtobufMetadata, json_meta: Option<&JsonSubagentMeta>) -> Option<String> {
    let jm = json_meta?;
    let mut conflicts = Vec::new();
    if pb.parent_conversation_id.as_deref() != Some(jm.parent_conversation_id.as_str()) {
        conflicts.push(format!(
            "parent mismatch: protobuf={:?} vs json={}",
            pb.parent_conversation_id, jm.parent_conversation_id
        ));
    }
    if let Some(jc) = &jm.conflict {
        conflicts.push(jc.clone());
    }
    (!conflicts.is_empty()).then(|| conflicts.join("; "))
}

fn merge_metadata(
    conv_id: &str,
    proto: Option<ProtobufMetadata>,
    json_meta: Option<&JsonSubagentMeta>,
) -> ConversationMetadata {
    if let Some(pb) = proto {
        let conflict = proto_conflicts(&pb, json_meta);
        return ConversationMetadata {
            conversation_id: conv_id.to_owned(),
            parent_conversation_id: pb.parent_conversation_id,
            root_conversation_id: pb.root_conversation_id,
            subagent_type: pb
                .subagent_type
                .or_else(|| json_meta.and_then(|j| j.subagent_type.clone())),
            subagent_role: pb
                .subagent_role
                .or_else(|| json_meta.and_then(|j| j.subagent_role.clone())),
            advisory_nesting_depth: pb.advisory_nesting_depth,
            source: MetadataSource::Protobuf,
            conflict,
        };
    }
    if let Some(jm) = json_meta {
        return ConversationMetadata {
            conversation_id: conv_id.to_owned(),
            parent_conversation_id: Some(jm.parent_conversation_id.clone()),
            root_conversation_id: None,
            subagent_type: jm.subagent_type.clone(),
            subagent_role: jm.subagent_role.clone(),
            advisory_nesting_depth: None,
            source: MetadataSource::JsonFallback,
            conflict: jm.conflict.clone(),
        };
    }
    ConversationMetadata {
        conversation_id: conv_id.to_owned(),
        parent_conversation_id: None,
        root_conversation_id: None,
        subagent_type: None,
        subagent_role: None,
        advisory_nesting_depth: None,
        source: MetadataSource::None,
        conflict: None,
    }
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
