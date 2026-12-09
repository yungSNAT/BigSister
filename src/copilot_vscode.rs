//! Read-only GitHub Copilot VS Code workspace chat-session adapter.
//!
//! Reads VS Code `chatSessions/*.json` (and `.jsonl`) exports without modifying
//! workspace storage. Reconciles repeated cumulative snapshots of the same
//! `(sessionId, requestId)` so snapshots are never summed as independent calls,
//! keeps unknown models as `"unknown"`, omits absent token counters, and never
//! emits prompt text, message bodies, or tool arguments/outputs.

use std::collections::HashMap;
use std::path::Path;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, first_non_empty_str,
};

#[cfg(test)]
#[path = "copilot_vscode_tests.rs"]
mod tests;

/// Maximum single VS Code chat-session JSON file size read into memory (16 MiB).
const MAX_VSCODE_JSON_BYTES: u64 = 16 * 1024 * 1024;

/// A reconciled VS Code Copilot session ready for BigSister's detectors.
pub struct VscodeSession {
    pub lines: Vec<String>,
    pub skipped: u64,
}

/// Reads all Copilot VS Code chat-session JSON files under `root` (recursing
/// into `workspaceStorage/*/chatSessions` or a directly supplied directory),
/// returning reconciled Claude-compatible records per file.
pub fn read_root(root: &Path) -> Vec<Result<VscodeSession, String>> {
    let mut files = Vec::new();
    collect_json_files(root, 0, &mut files);
    files.sort();
    files.into_iter().map(|p| read_file(&p)).collect()
}

fn collect_json_files(dir: &Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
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
            collect_json_files(&path, depth + 1, out);
        } else if meta.is_file() && is_session_json(&path) {
            out.push(path);
        }
    }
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
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > max_bytes {
        return Err(format!(
            "Copilot VS Code session exceeds {max_bytes}-byte safety cap"
        ));
    }
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    Ok(parse_session_document(&raw))
}

/// Parses a single JSON chat-session document or JSONL stream of snapshots.
pub fn parse_session_document(raw: &str) -> VscodeSession {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return VscodeSession {
            lines: Vec::new(),
            skipped: 0,
        };
    }
    if let Ok(Value::Object(root)) = serde_json::from_str::<Value>(trimmed) {
        return reconcile_requests(&[Value::Object(root)]);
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
    let mut session = reconcile_requests(&docs);
    session.skipped += skipped;
    session
}

fn reconcile_requests(docs: &[Value]) -> VscodeSession {
    reconcile_requests_capped(docs, MAX_TRACKED_KEYS)
}

fn reconcile_requests_capped(docs: &[Value], max_keys: usize) -> VscodeSession {
    let mut merged: HashMap<(String, String), (usize, MergedRecord)> = HashMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    let mut skipped = 0u64;
    let mut seq = 0usize;

    for doc in docs {
        let session_id = first_non_empty_str(doc, &["sessionId", "session_id", "id"])
            .unwrap_or("vscode")
            .to_owned();
        let fallback_ts = doc_timestamp(doc);
        let Some(reqs) = doc.get("requests").and_then(Value::as_array) else {
            skipped += observe_request(
                &session_id,
                doc,
                &fallback_ts,
                max_keys,
                &mut seq,
                &mut merged,
                &mut order,
            );
            continue;
        };
        for req in reqs {
            skipped += observe_request(
                &session_id,
                req,
                &fallback_ts,
                max_keys,
                &mut seq,
                &mut merged,
                &mut order,
            );
        }
    }

    let mut lines = Vec::new();
    for key in order {
        if let Some((_, rec)) = merged.remove(&key) {
            rec.emit(key.1, &key.0, &mut lines);
        }
    }
    VscodeSession { lines, skipped }
}

fn observe_request(
    session: &str,
    req: &Value,
    fallback_ts: &Value,
    max_keys: usize,
    seq: &mut usize,
    merged: &mut HashMap<(String, String), (usize, MergedRecord)>,
    order: &mut Vec<(String, String)>,
) -> u64 {
    let n = *seq;
    *seq += 1;
    if !req.is_object() {
        return 1;
    }
    let req_id = first_non_empty_str(req, &["requestId", "request_id", "responseId", "id"])
        .map(str::to_owned)
        .unwrap_or_else(|| format!("line:{n}"));
    let key = (session.to_owned(), req_id);
    if !merged.contains_key(&key) {
        if merged.len() >= max_keys {
            return 1;
        }
        order.push(key.clone());
        merged.insert(key.clone(), (n, MergedRecord::default()));
    }
    let model = extract_vscode_model(req);
    let ts = extract_vscode_timestamp(req, fallback_ts);
    let usage = extract_vscode_usage(req);
    let tools = extract_vscode_tools(req, n);
    let entry = merged.get_mut(&key).expect("inserted");
    entry.1.update(n, model, ts, usage, tools);
    0
}

fn doc_timestamp(doc: &Value) -> Value {
    let ts = extract_timestamp(doc);
    if !ts.is_null() {
        return ts;
    }
    for key in ["creationDate", "lastMessageDate"] {
        if let Some(ms) = doc.get(key).and_then(Value::as_i64)
            && let Ok(t) = Timestamp::from_millisecond(ms)
        {
            return json!(t.to_string());
        }
    }
    Value::Null
}

fn extract_vscode_timestamp(req: &Value, fallback: &Value) -> Value {
    let ts = extract_timestamp(req);
    if !ts.is_null() {
        return ts;
    }
    fallback.clone()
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
    let meta = req
        .get("result")
        .and_then(|r| r.get("metadata"))
        .and_then(Value::as_object);
    if let Some(m) = meta {
        if let Some(u) = m.get("usage").and_then(Value::as_object)
            && let Some(c) = extract_counts_from_obj(u)
        {
            return Some(c);
        }
        if let Some(c) = extract_counts_from_obj(m) {
            return Some(c);
        }
    }
    req.get("usage")
        .and_then(Value::as_object)
        .and_then(extract_counts_from_obj)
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
                .unwrap_or_else(|| format!("vscode:{n}:{r_idx}:{c_idx}"));
            let mut blk = Map::new();
            blk.insert("type".to_owned(), json!("tool_use"));
            blk.insert("id".to_owned(), json!(id));
            blk.insert("name".to_owned(), json!(name));
            out.push(Value::Object(blk));
        }
    }
    out
}
