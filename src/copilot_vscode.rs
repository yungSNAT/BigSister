//! Read-only GitHub Copilot VS Code workspace chat-session adapter.
//!
//! Reads VS Code `chatSessions/*.json` (and `.jsonl`) exports without modifying
//! workspace storage. Reconciles repeated cumulative snapshots of the same
//! `(sessionId, requestId)` incrementally per file into bounded shared state so
//! snapshots are never summed as independent calls, keeps unknown models as
//! `"unknown"`, omits absent token counters, and never emits prompt text,
//! message bodies, or tool arguments.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, first_non_empty_str, normalize_epoch_i64,
};
use crate::sqlite_snapshot::open_regular_readonly;

#[cfg(test)]
#[path = "copilot_vscode_tests.rs"]
mod tests;

/// Maximum single VS Code chat-session JSON file size read into memory (16 MiB).
const MAX_VSCODE_JSON_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum byte length retained for a single session or request identifier.
const MAX_ID_BYTES: usize = 256;
/// Aggregate retained key/state memory budget across reconciled VS Code sessions (4 MiB).
const MAX_RETAINED_BYTES: usize = 4 * 1024 * 1024;

/// A reconciled VS Code Copilot session ready for BigSister's detectors.
pub struct VscodeSession {
    pub lines: Vec<String>,
    pub skipped: u64,
}

#[derive(Default)]
struct VscodeState {
    merged: HashMap<(String, String), (usize, MergedRecord)>,
    order: Vec<(String, String)>,
    retained_bytes: usize,
    skipped: u64,
    seq: usize,
}

impl VscodeState {
    fn fold_docs(
        &mut self,
        docs: &[Value],
        default_session: &str,
        max_keys: usize,
        max_retained: usize,
    ) {
        for doc in docs {
            if !is_copilot_session_doc(doc) {
                self.skipped += 1;
                continue;
            }
            let raw_session = first_non_empty_str(doc, &["sessionId", "session_id", "id"])
                .unwrap_or(default_session);
            if raw_session.len() > MAX_ID_BYTES {
                let count = doc
                    .get("requests")
                    .and_then(Value::as_array)
                    .map_or(1, |r| r.len().max(1) as u64);
                self.skipped += count;
                continue;
            }
            let fallback_ts = doc_timestamp(doc);
            let Some(reqs) = doc.get("requests").and_then(Value::as_array) else {
                self.skipped +=
                    self.observe_request(raw_session, doc, &fallback_ts, max_keys, max_retained);
                continue;
            };
            for req in reqs {
                self.skipped +=
                    self.observe_request(raw_session, req, &fallback_ts, max_keys, max_retained);
            }
        }
    }

    fn observe_request(
        &mut self,
        session: &str,
        req: &Value,
        fallback_ts: &Value,
        max_keys: usize,
        max_retained: usize,
    ) -> u64 {
        let n = self.seq;
        self.seq += 1;
        if !req.is_object() {
            return 1;
        }
        let model = extract_vscode_model(req);
        let own_ts = extract_timestamp(req);
        let ts = if own_ts.is_null() {
            fallback_ts.clone()
        } else {
            own_ts.clone()
        };
        let req_id = stable_request_id(req, &own_ts, model, n);
        if req_id.len() > MAX_ID_BYTES {
            return 1;
        }
        let usage = extract_vscode_usage(req);
        let tools = extract_vscode_tools(req, n);
        let incoming = incoming_value_bytes(model, &ts, &tools);
        let key = (session.to_owned(), req_id);
        if !self.merged.contains_key(&key) {
            return self.insert_new_record(
                key,
                (n, model, ts, usage, tools),
                incoming,
                max_keys,
                max_retained,
            );
        }
        if self.retained_bytes.saturating_add(incoming) > max_retained {
            return 1;
        }
        let entry = self.merged.get_mut(&key).expect("existing");
        let before = record_bytes(&entry.1);
        entry.1.update(n, model, ts, usage, tools);
        let after = record_bytes(&entry.1);
        self.retained_bytes = self
            .retained_bytes
            .saturating_add(after.saturating_sub(before));
        0
    }

    fn insert_new_record(
        &mut self,
        key: (String, String),
        fields: (usize, &str, Value, Option<TokenCounts>, Vec<Value>),
        incoming: usize,
        max_keys: usize,
        max_retained: usize,
    ) -> u64 {
        let key_cost = (key.0.len() + key.1.len())
            .saturating_mul(2)
            .saturating_add(128);
        if self.merged.len() >= max_keys
            || self
                .retained_bytes
                .saturating_add(key_cost.saturating_add(incoming))
                > max_retained
        {
            return 1;
        }
        let (n, model, ts, usage, tools) = fields;
        let mut rec = MergedRecord::default();
        rec.update(n, model, ts, usage, tools);
        let actual = key_cost.saturating_add(record_bytes(&rec));
        self.retained_bytes = self.retained_bytes.saturating_add(actual);
        self.order.push(key.clone());
        self.merged.insert(key, (n, rec));
        0
    }

    fn finish(mut self) -> VscodeSession {
        let mut lines = Vec::new();
        for key in self.order {
            if let Some((_, rec)) = self.merged.remove(&key) {
                rec.emit(key.1, &key.0, &mut lines);
            }
        }
        VscodeSession {
            lines,
            skipped: self.skipped,
        }
    }
}

/// Reads all Copilot VS Code chat-session JSON/JSONL files under `root`,
/// reconciling each file incrementally into bounded shared state.
pub fn read_root(root: &Path) -> Vec<Result<VscodeSession, String>> {
    let mut files = Vec::new();
    let require_chat_dir = is_workspace_storage_root(root);
    collect_json_files(root, 0, !require_chat_dir, &mut files);
    files.sort();
    let mut state = VscodeState::default();
    let mut results = Vec::new();
    let mut any_ok = false;
    for (file_idx, path) in files.into_iter().enumerate() {
        match read_docs_capped(&path, MAX_VSCODE_JSON_BYTES) {
            Ok((file_docs, skipped)) => {
                any_ok = true;
                state.skipped += skipped;
                let default_session = format!("vscode-file-{file_idx}");
                state.fold_docs(
                    &file_docs,
                    &default_session,
                    MAX_TRACKED_KEYS,
                    MAX_RETAINED_BYTES,
                );
            }
            Err(e) => results.push(Err(e)),
        }
    }
    if any_ok {
        results.push(Ok(state.finish()));
    }
    results
}

fn is_workspace_storage_root(root: &Path) -> bool {
    root.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|n| n.eq_ignore_ascii_case("workspaceStorage"))
    }) || root.join("chatSessions").is_dir()
        || root.join("workspace.json").is_file()
}

fn collect_json_files(
    dir: &Path,
    depth: usize,
    in_chat_dir: bool,
    out: &mut Vec<std::path::PathBuf>,
) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(meta) = std::fs::symlink_metadata(&path)
            .ok()
            .filter(|m| !m.file_type().is_symlink())
        else {
            continue;
        };
        if meta.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str());
            let next_in_chat = if name.is_some_and(|n| n.eq_ignore_ascii_case("chatSessions")) {
                true
            } else if name.is_some_and(|n| n.eq_ignore_ascii_case("workspaceStorage")) {
                false
            } else {
                in_chat_dir
            };
            collect_json_files(&path, depth + 1, next_in_chat, out);
        } else if in_chat_dir && meta.is_file() && is_session_json(&path) {
            out.push(path);
        }
    }
}

fn incoming_value_bytes(model: &str, ts: &Value, tools: &[Value]) -> usize {
    let ts_len = ts.as_str().map_or(0, str::len);
    let tools_len: usize = tools.iter().map(|v| v.to_string().len()).sum();
    model.len().saturating_add(ts_len).saturating_add(tools_len)
}

fn record_bytes(rec: &MergedRecord) -> usize {
    incoming_value_bytes(&rec.model, &rec.timestamp, &rec.tool_uses)
}

fn is_copilot_session_doc(doc: &Value) -> bool {
    let Some(obj) = doc.as_object() else {
        return false;
    };
    if obj.get("requests").is_some_and(Value::is_array) {
        return true;
    }
    let has_str_id = ["sessionId", "requestId"].iter().any(|k| {
        obj.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    });
    let has_copilot_field = [
        "responderUsername",
        "requesterUsername",
        "result",
        "response",
        "usage",
        "tokenUsage",
        "modelId",
    ]
    .iter()
    .any(|k| obj.contains_key(*k));
    has_str_id && has_copilot_field
}

fn is_session_json(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("jsonl"))
}

/// Reads and reconciles one VS Code Copilot chat-session JSON or JSONL file.
pub fn read_file(path: &Path) -> Result<VscodeSession, String> {
    read_file_capped(path, MAX_VSCODE_JSON_BYTES)
}

fn read_file_capped(path: &Path, max_bytes: u64) -> Result<VscodeSession, String> {
    let (docs, skipped) = read_docs_capped(path, max_bytes)?;
    let mut session = reconcile_requests_capped(&docs, MAX_TRACKED_KEYS);
    session.skipped += skipped;
    Ok(session)
}

fn read_docs_capped(path: &Path, max_bytes: u64) -> Result<(Vec<Value>, u64), String> {
    let file = open_regular_readonly(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "Copilot VS Code session exceeds {max_bytes}-byte safety cap"
        ));
    }
    let raw = String::from_utf8(buf).map_err(|e| e.to_string())?;
    Ok(parse_docs(&raw))
}

/// Parses a single JSON chat-session document or JSONL stream of snapshots.
pub fn parse_session_document(raw: &str) -> VscodeSession {
    let (docs, skipped) = parse_docs(raw);
    let mut session = reconcile_requests_capped(&docs, MAX_TRACKED_KEYS);
    session.skipped += skipped;
    session
}

fn parse_docs(raw: &str) -> (Vec<Value>, u64) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (Vec::new(), 0);
    }
    if let Ok(Value::Object(root)) = serde_json::from_str::<Value>(trimmed) {
        return (vec![Value::Object(root)], 0);
    }
    let mut docs = Vec::new();
    let mut skipped = 0u64;
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(l) {
            Ok(Value::Object(m)) => docs.push(Value::Object(m)),
            _ => skipped += 1,
        }
    }
    (docs, skipped)
}

fn reconcile_requests_capped(docs: &[Value], max_keys: usize) -> VscodeSession {
    reconcile_requests_bounded(docs, max_keys, MAX_RETAINED_BYTES)
}

fn reconcile_requests_bounded(
    docs: &[Value],
    max_keys: usize,
    max_retained: usize,
) -> VscodeSession {
    let mut state = VscodeState::default();
    state.fold_docs(docs, "vscode", max_keys, max_retained);
    state.finish()
}

fn stable_request_id(req: &Value, own_ts: &Value, model: &str, seq: usize) -> String {
    if let Some(id) = first_non_empty_str(req, &["requestId", "request_id", "responseId", "id"]) {
        return id.to_owned();
    }
    if let Some(ts_str) = own_ts.as_str() {
        return format!("ts:{ts_str}:{model}");
    }
    format!("anon:{seq}")
}

fn doc_timestamp(doc: &Value) -> Value {
    let ts = extract_timestamp(doc);
    if !ts.is_null() {
        return ts;
    }
    for key in ["creationDate", "lastMessageDate"] {
        if let Some(rfc) = doc
            .get(key)
            .and_then(Value::as_i64)
            .and_then(normalize_epoch_i64)
        {
            return Value::String(rfc);
        }
    }
    Value::Null
}

fn extract_vscode_model(req: &Value) -> &str {
    let direct = extract_model(req);
    if !direct.is_empty() && direct != "unknown" {
        return direct;
    }
    for path in [&["modelId"][..], &["result", "metadata", "model"][..]] {
        let mut cur = req;
        for seg in path {
            let Some(next) = cur.get(*seg) else {
                cur = &Value::Null;
                break;
            };
            cur = next;
        }
        if let Some(s) = cur.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return s;
        }
    }
    "unknown"
}

fn extract_vscode_usage(req: &Value) -> Option<TokenCounts> {
    let mut merged = TokenCounts::default();
    if let Some(c) = req
        .get("usage")
        .and_then(Value::as_object)
        .and_then(extract_counts_from_obj)
    {
        merged.merge_latest(c);
    }
    if let Some(m) = req
        .get("result")
        .and_then(|r| r.get("metadata"))
        .and_then(Value::as_object)
    {
        if let Some(c) = extract_counts_from_obj(m) {
            merged.merge_latest(c);
        }
        if let Some(c) = m
            .get("usage")
            .and_then(Value::as_object)
            .and_then(extract_counts_from_obj)
        {
            merged.merge_latest(c);
        }
    }
    (!merged.is_empty()).then_some(merged)
}

fn extract_vscode_tools(req: &Value, n: usize) -> Vec<Value> {
    let mut out = extract_tool_uses(req, n, "vscode");
    let Some(rounds) = req
        .get("result")
        .and_then(|r| r.get("metadata"))
        .and_then(|m| m.get("toolCallRounds"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for (r_idx, round) in rounds.iter().enumerate() {
        let Some(calls) = round.get("toolCalls").and_then(Value::as_array) else {
            continue;
        };
        for (c_idx, call) in calls.iter().enumerate() {
            let Some(name) = first_non_empty_str(call, &["name", "toolName"]) else {
                continue;
            };
            let id = first_non_empty_str(call, &["id", "callId"])
                .map(str::to_owned)
                .unwrap_or_else(|| format!("vscode:{r_idx}:{c_idx}:{name}"));
            let mut blk = Map::new();
            blk.insert("type".to_owned(), json!("tool_use"));
            blk.insert("id".to_owned(), json!(id));
            blk.insert("name".to_owned(), json!(name));
            out.push(Value::Object(blk));
        }
    }
    out
}
