use super::*;
use serde_json::json;

fn claude_edit(ts: &str, path: &str) -> Value {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Edit",
                "input": { "file_path": path }
            }]
        }
    })
}

fn claude_edit_with_cwd(ts: &str, cwd: &str, path: &str) -> Value {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "cwd": cwd,
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Edit",
                "input": { "file_path": path }
            }]
        }
    })
}

fn codex_meta(cwd: &str) -> Value {
    json!({
        "timestamp": "2026-11-01T00:00:00Z",
        "type": "session_meta",
        "payload": { "cwd": cwd }
    })
}

fn codex_patch(ts: &str, path: &str) -> Value {
    let patch = format!("*** Begin Patch\n*** Update File: {path}\n@@\n-a\n+b\n*** End Patch\n");
    json!({
        "timestamp": ts,
        "payload": {
            "type": "function_call",
            "name": "apply_patch",
            "arguments": serde_json::to_string(&json!({ "input": patch })).unwrap()
        }
    })
}

fn feed_session(det: &mut Contested, agent: Agent, records: &[(Value, bool)]) {
    let s = Session {
        agent,
        subagent: false,
    };
    det.begin(&s);
    for (v, in_window) in records {
        det.record(
            &s,
            &Record {
                value: v,
                in_window: *in_window,
            },
        );
    }
    det.end(&s);
}

fn opts() -> Opts {
    Opts {
        limit: 20,
        ..Opts::default()
    }
}

#[test]
fn flags_interleaved_overlapping_writes_across_sessions_with_exact_overlap_secs() {
    let mut det = Contested::default();
    let a = [
        (
            claude_edit("2026-11-08T10:00:00Z", "/proj/src/lib.rs"),
            true,
        ),
        (
            claude_edit("2026-11-08T10:05:00Z", "/proj/src/lib.rs"),
            true,
        ),
    ];
    let b = [
        (
            claude_edit("2026-11-08T10:02:00Z", "/proj/src/lib.rs"),
            true,
        ),
        (
            claude_edit("2026-11-08T10:07:00Z", "/proj/src/lib.rs"),
            true,
        ),
    ];
    feed_session(&mut det, Agent::Claude, &a);
    feed_session(&mut det, Agent::Claude, &b);
    let sec = det.section(&opts());
    assert_eq!(det.gate_findings(), Some(1));
    assert_eq!(sec.summary[0], ("contested_files".to_owned(), json!(1)));
    assert_eq!(sec.summary[1], ("contested_writes".to_owned(), json!(4)));
    assert_eq!(sec.tables.len(), 1);
    assert_eq!(
        sec.tables[0].rows[0],
        vec![json!("claude"), json!(1), json!(4), json!(180)]
    );
    assert_eq!(sec.notes.len(), 2);

    let mut with_paths = opts();
    with_paths.paths = true;
    let psec = det.section(&with_paths);
    assert_eq!(psec.tables.len(), 2);
    assert_eq!(
        psec.tables[1].rows[0],
        vec![
            json!("/proj/src/lib.rs"),
            json!(2),
            json!(4),
            json!(180),
            json!("claude"),
        ]
    );
    assert_eq!(psec.notes.len(), 1);
}

#[test]
fn sequential_non_overlapping_and_single_session_edits_are_not_flagged() {
    let mut det = Contested::default();
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:00:00Z", "/proj/a.rs"), true),
            (claude_edit("2026-11-08T10:05:00Z", "/proj/a.rs"), true),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[(claude_edit("2026-11-08T10:05:01Z", "/proj/a.rs"), true)],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (
                claude_edit("2026-11-08T11:00:00Z", "/proj/only_one.rs"),
                true,
            ),
            (
                claude_edit("2026-11-08T11:01:00Z", "/proj/only_one.rs"),
                true,
            ),
        ],
    );
    let sec = det.section(&opts());
    assert_eq!(sec.summary[0], ("contested_files".to_owned(), json!(0)));
    assert!(sec.tables[0].rows.is_empty());
    assert!(sec.notes.is_empty());
}

#[test]
fn canonicalises_path_aliases_and_detects_cross_agent_simultaneous_writes() {
    assert_eq!(
        resolve_path("/proj//src/sub/../lib.rs", None),
        "/proj/src/lib.rs"
    );
    assert_eq!(
        resolve_path("./src/lib.rs", Some("/proj")),
        "/proj/src/lib.rs"
    );
    assert_eq!(resolve_path("src/lib.rs", Some("/")), "/src/lib.rs");
    assert_eq!(resolve_path("src/lib.rs", Some("c:/")), "c:/src/lib.rs");
    assert_eq!(resolve_path("c:src/lib.rs", Some("c:/proj")), "");
    assert_eq!(resolve_path("c:", Some("c:/proj")), "");
    assert_eq!(resolve_path("../src/lib.rs", None), "");
    assert_eq!(resolve_path("/", None), "");
    assert_eq!(canonical_cwd("/"), Some("/".to_owned()));
    assert_eq!(canonical_cwd(r"C:\"), Some("c:/".to_owned()));
    assert_eq!(canonical_cwd("relative/dir"), None);
    assert_eq!(canonical_cwd("c:relative"), None);
    let mut det = Contested::default();
    feed_session(
        &mut det,
        Agent::Claude,
        &[(
            claude_edit("2026-11-08T10:00:00Z", r"C:\proj\src\lib.rs"),
            true,
        )],
    );
    feed_session(
        &mut det,
        Agent::Codex,
        &[(
            codex_patch("2026-11-08T10:00:00Z", "c:/proj/src/sub/.././lib.rs"),
            true,
        )],
    );
    let mut with_paths = opts();
    with_paths.paths = true;
    let sec = det.section(&with_paths);
    assert_eq!(sec.summary[0], ("contested_files".to_owned(), json!(1)));
    assert_eq!(
        sec.tables[0].rows[0],
        vec![json!("claude, codex"), json!(1), json!(2), json!(0)]
    );
    assert_eq!(sec.tables[1].rows[0][1], json!(2));
    assert_eq!(sec.tables[1].rows[0][2], json!(2));
    assert_eq!(sec.tables[1].rows[0][3], json!(0));
    assert_eq!(sec.tables[1].rows[0][4], json!("claude, codex"));
}

#[test]
fn resolves_relative_paths_against_cwd_and_isolates_different_repositories() {
    let mut det = Contested::default();
    // Different repositories editing the same relative path must NOT collide.
    feed_session(
        &mut det,
        Agent::Claude,
        &[(
            claude_edit_with_cwd("2026-11-08T10:00:00Z", "/repo-a", "src/lib.rs"),
            true,
        )],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[(
            claude_edit_with_cwd("2026-11-08T10:00:00Z", "/repo-b", "src/lib.rs"),
            true,
        )],
    );
    // Relative paths without any cwd are skipped rather than colliding.
    feed_session(
        &mut det,
        Agent::Claude,
        &[(claude_edit("2026-11-08T10:00:00Z", "src/orphan.rs"), true)],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[(claude_edit("2026-11-08T10:00:00Z", "src/orphan.rs"), true)],
    );
    assert_eq!(det.gate_findings(), Some(0));

    // Relative Codex edit with pre-window cwd matches an explicit absolute Claude edit.
    feed_session(
        &mut det,
        Agent::Claude,
        &[(
            claude_edit("2026-11-08T10:10:00Z", "/repo-c/src/abs.rs"),
            true,
        )],
    );
    feed_session(
        &mut det,
        Agent::Codex,
        &[
            (codex_meta("/repo-c"), false),
            (codex_patch("2026-11-08T10:10:00Z", "src/abs.rs"), true),
        ],
    );
    assert_eq!(det.gate_findings(), Some(1));
    let mut with_paths = opts();
    with_paths.paths = true;
    let sec = det.section(&with_paths);
    assert_eq!(sec.tables[1].rows[0][0], json!("/repo-c/src/abs.rs"));
    assert_eq!(sec.tables[1].rows[0][4], json!("claude, codex"));
}

#[test]
fn root_cwd_transitions_and_tool_level_cwd_override_prevent_stale_base() {
    let mut det = Contested::default();
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (
                claude_edit_with_cwd("2026-11-08T10:00:00Z", "/repo", "other.rs"),
                true,
            ),
            (
                claude_edit_with_cwd("2026-11-08T10:00:00Z", "/", "src/lib.rs"),
                true,
            ),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[(
            claude_edit_with_cwd("2026-11-08T10:00:00Z", "/repo", "src/lib.rs"),
            true,
        )],
    );
    let tool_override = json!({
        "type": "assistant",
        "timestamp": "2026-11-08T10:00:00Z",
        "cwd": "/repo",
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Edit",
                "input": { "cwd": "/", "file_path": "src/lib.rs" }
            }]
        }
    });
    feed_session(&mut det, Agent::Claude, &[(tool_override, true)]);
    let mut with_paths = opts();
    with_paths.paths = true;
    let sec = det.section(&with_paths);
    assert_eq!(det.gate_findings(), Some(1));
    assert_eq!(sec.tables[1].rows[0][0], json!("/src/lib.rs"));
}

#[test]
fn explicit_unresolvable_cwd_clears_stale_base_at_session_and_tool_levels() {
    let mut det = Contested::default();
    // Baseline session writing c:/repo/src/lib.rs.
    feed_session(
        &mut det,
        Agent::Claude,
        &[(
            claude_edit_with_cwd("2026-11-08T10:00:00Z", "c:/repo", "src/lib.rs"),
            true,
        )],
    );
    // Session moves to explicit unresolvable drive-relative cwd "c:other" -> must clear stale c:/repo.
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (
                claude_edit_with_cwd("2026-11-08T10:00:00Z", "c:/repo", "other.rs"),
                true,
            ),
            (
                claude_edit_with_cwd("2026-11-08T10:00:00Z", "c:other", "src/lib.rs"),
                true,
            ),
        ],
    );
    // Session has session cwd c:/repo but explicit unresolvable tool input.cwd "c:other" -> must NOT fall back.
    let bad_tool_cwd = json!({
        "type": "assistant",
        "timestamp": "2026-11-08T10:00:00Z",
        "cwd": "c:/repo",
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Edit",
                "input": { "cwd": "c:other", "file_path": "src/lib.rs" }
            }]
        }
    });
    feed_session(&mut det, Agent::Claude, &[(bad_tool_cwd, true)]);
    assert_eq!(det.gate_findings(), Some(0));
}

#[test]
fn sums_fractional_second_overlaps_before_converting_to_whole_seconds() {
    let mut det = Contested::default();
    // First disjoint overlap: [10:00:00.000, 10:00:00.750] = 750ms.
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:00:00.000Z", "/proj/ms.rs"), true),
            (claude_edit("2026-11-08T10:00:00.750Z", "/proj/ms.rs"), true),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:00:00.000Z", "/proj/ms.rs"), true),
            (claude_edit("2026-11-08T10:00:00.750Z", "/proj/ms.rs"), true),
        ],
    );
    // Second disjoint overlap: [10:01:00.000, 10:01:00.750] = 750ms -> total 1500ms = 1s.
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:01:00.000Z", "/proj/ms.rs"), true),
            (claude_edit("2026-11-08T10:01:00.750Z", "/proj/ms.rs"), true),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:01:00.000Z", "/proj/ms.rs"), true),
            (claude_edit("2026-11-08T10:01:00.750Z", "/proj/ms.rs"), true),
        ],
    );
    let sec = det.section(&opts());
    assert_eq!(sec.tables[0].rows[0][3], json!(1));
}

#[test]
fn merges_multiple_overlapping_intervals_and_ignores_invalid_or_out_of_window_records() {
    let mut det = Contested::default();
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:04:00Z", "/proj/f.rs"), true),
            (claude_edit("2026-11-08T10:00:00Z", "/proj/f.rs"), true),
            (claude_edit("2026-11-08T10:00:00Z", ""), true),
            (claude_edit("2026-11-08T10:00:00Z", "/proj/out.rs"), false),
            (
                json!({"type": "assistant", "message": {"content": []}}),
                true,
            ),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:01:00Z", "/proj/f.rs"), true),
            (claude_edit("2026-11-08T10:03:00Z", "/proj/f.rs"), true),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:02:00Z", "/proj/f.rs"), true),
            (claude_edit("2026-11-08T10:05:00Z", "/proj/f.rs"), true),
        ],
    );
    feed_session(
        &mut det,
        Agent::Claude,
        &[(claude_edit("2026-11-08T12:00:00Z", "/proj/f.rs"), true)],
    );
    let mut with_paths = opts();
    with_paths.paths = true;
    let sec = det.section(&with_paths);
    assert_eq!(sec.tables[1].rows.len(), 1);
    assert_eq!(sec.tables[1].rows[0][1], json!(3));
    assert_eq!(sec.tables[1].rows[0][2], json!(6));
    assert_eq!(sec.tables[1].rows[0][3], json!(180));
}

#[test]
fn prefilter_matches_tool_use_and_cwd_lines() {
    let det = Contested::default();
    assert!(det.scans_whole_file());
    assert!(det.prefilter().is_some());
    assert!(det.agents().contains(&Agent::Claude));
    let claude = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let codex = Session {
        agent: Agent::Codex,
        subagent: false,
    };
    assert!(det.wants(&claude, r#"{"type":"tool_use"}"#));
    assert!(det.wants(&claude, r#"{"type":"user","cwd":"/proj"}"#));
    assert!(!det.wants(&claude, r#"{"type":"text"}"#));
    assert!(det.wants(
        &codex,
        r#"{"type":"session_meta","payload":{"cwd":"/proj"}}"#
    ));
    assert!(det.wants(
        &codex,
        r#"{"type":"turn_context","payload":{"cwd":"/proj"}}"#
    ));
    assert!(det.wants(&codex, r#"{"type":"function_call","name":"apply_patch"}"#));
}

#[test]
fn branch_preserves_accumulated_writes_in_same_session() {
    let mut det = Contested::default();
    let pi = Session {
        agent: Agent::Pi,
        subagent: false,
    };
    det.begin(&pi);
    let r1 = claude_edit("2026-11-08T10:00:00Z", "/proj/d.rs");
    det.record(
        &pi,
        &Record {
            value: &r1,
            in_window: true,
        },
    );
    det.branch(&pi);
    let r2 = claude_edit("2026-11-08T10:02:00Z", "/proj/d.rs");
    det.record(
        &pi,
        &Record {
            value: &r2,
            in_window: true,
        },
    );
    det.end(&pi);
    feed_session(
        &mut det,
        Agent::Claude,
        &[
            (claude_edit("2026-11-08T10:01:00Z", "/proj/d.rs"), true),
            (claude_edit("2026-11-08T10:03:00Z", "/proj/d.rs"), true),
        ],
    );
    assert_eq!(det.gate_findings(), Some(1));
}
