//! Read-only GitHub Copilot VS Code workspace chat-session adapter.
//!
//! Reads VS Code `chatSessions/*.json` (and `.jsonl`) exports without modifying
//! workspace storage. Reconciles repeated cumulative snapshots of the same
//! `(sessionId, requestId)` across all files under a root so snapshots are never
//! summed as independent calls, keeps unknown models as `"unknown"`, omits absent
//! token counters, and never emits prompt text, message bodies, or tool arguments.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::cursor::{
    MAX_TRACKED_KEYS, MergedRecord, TokenCounts, extract_counts_from_obj, extract_model,
    extract_timestamp, extract_tool_uses, first_non_empty_str, normalize_epoch_i64,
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

/// Reads all Copilot VS Code chat-session JSON/JSONL files under `root`,
/// reconciling repeated `(sessionId, requestId)` snapshots across files.
pub fn read_root(root: &Path) -> Vec<Result<VscodeSession, String>> {
    let mut files = Vec::new();
    collect_json_files(root, 0, &mut files);
    files.sort();
    let mut docs = Vec::new();
    let mut parse_skipped = 0u64;
    let mut results = Vec::new();
    let mut any_ok = false;
    for path in files {
        match read_docs_capped(&path, MAX_VSCODE_JSON_BYTES) {
            Ok((mut file_docs, skipped)) => {
                any_ok = true;
                parse_skipped += skipped;
                docs.append(&mut file_docs);
            }
            Err(e) => results.push(Err(e)),
        }
    }
    if any_ok {
        let mut session = reconcile_requests_capped(&docs, MAX_TRACKED_KEYS);
        session.skipped += parse_skipped;
        results.push(Ok(session));
    }
    results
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
    let (docs, skipped) = read_docs_capped(path, max_bytes)?;
    let mut session = reconcile_requests_capped(&docs, MAX_TRACKED_KEYS);
    session.skipped += skipped;
    Ok(session)
}

fn read_docs_capped(path: &Path, max_bytes: u64) -> Result<(Vec<Value>, u64), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() {
        return Err("Copilot VS Code session path is not a regular file".to_owned());
    }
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

fn stable_request_id(req: &Value, ts: &Value, model: &str, seq: usize) -> String {
    if let Some(id) = first_non_empty_str(req, &["requestId", "request_id", "responseId", "id"]) {
        return id.to_owned();
    }
    if let Some(ts_str) = ts.as_str() {
        return format!("ts:{ts_str}:{model}");
    }
    format!("anon:{seq}")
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
    let model = extract_vscode_model(req);
    let ts = extract_vscode_timestamp(req, fallback_ts);
    let req_id = stable_request_id(req, &ts, model, n);
    let key = (session.to_owned(), req_id);
    if !merged.contains_key(&key) {
        if merged.len() >= max_keys {
            return 1;
        }
        order.push(key.clone());
        merged.insert(key.clone(), (n, MergedRecord::default()));
    }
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
