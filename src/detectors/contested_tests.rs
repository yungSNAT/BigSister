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

fn claude_edit_tool_cwd(ts: &str, cwd: &str, tool_cwd: &str, path: &str) -> Value {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "cwd": cwd,
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Edit",
                "input": { "cwd": tool_cwd, "file_path": path }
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

fn opts_paths() -> Opts {
    Opts {
        paths: true,
        ..opts()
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

    let psec = det.section(&opts_paths());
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
    let sec = det.section(&opts_paths());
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
    let sec = det.section(&opts_paths());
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
    let tool_override = claude_edit_tool_cwd("2026-11-08T10:00:00Z", "/repo", "/", "src/lib.rs");
    feed_session(&mut det, Agent::Claude, &[(tool_override, true)]);
    let sec = det.section(&opts_paths());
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
    let bad_tool_cwd =
        claude_edit_tool_cwd("2026-11-08T10:00:00Z", "c:/repo", "c:other", "src/lib.rs");
    feed_session(&mut det, Agent::Claude, &[(bad_tool_cwd, true)]);
    assert_eq!(det.gate_findings(), Some(0));
}

#[test]
fn sums_fractional_second_overlaps_before_converting_to_whole_seconds() {
    let mut det = Contested::default();
    // Two disjoint 750ms overlaps (10:00:00.000..0.750 and 10:01:00.000..0.750) sum to 1500ms = 1s.
    for (s, e) in [
        ("2026-11-08T10:00:00.000Z", "2026-11-08T10:00:00.750Z"),
        ("2026-11-08T10:01:00.000Z", "2026-11-08T10:01:00.750Z"),
    ] {
        let recs = [
            (claude_edit(s, "/proj/ms.rs"), true),
            (claude_edit(e, "/proj/ms.rs"), true),
        ];
        feed_session(&mut det, Agent::Claude, &recs);
        feed_session(&mut det, Agent::Claude, &recs);
    }
    assert_eq!(det.section(&opts()).tables[0].rows[0][3], json!(1));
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
    let sec = det.section(&opts_paths());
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

fn sw_ms(first_ms: i64, last_ms: i64) -> SessionWrite {
    SessionWrite {
        agent: Agent::Claude,
        first: Timestamp::from_millisecond(first_ms).expect("valid start"),
        last: Timestamp::from_millisecond(last_ms).expect("valid end"),
        writes: 1,
    }
}

fn naive_overlap_summary(sessions: &[SessionWrite]) -> (Vec<usize>, i64) {
    let mut intervals: Vec<(Timestamp, Timestamp)> = Vec::new();
    let mut involved = vec![false; sessions.len()];
    for i in 0..sessions.len() {
        for j in (i + 1)..sessions.len() {
            let start = sessions[i].first.max(sessions[j].first);
            let end = sessions[i].last.min(sessions[j].last);
            if start <= end {
                involved[i] = true;
                involved[j] = true;
                intervals.push((start, end));
            }
        }
    }
    let participants: Vec<usize> = involved
        .into_iter()
        .enumerate()
        .filter_map(|(idx, hit)| hit.then_some(idx))
        .collect();
    if intervals.is_empty() {
        return (participants, 0);
    }
    intervals.sort_unstable();
    let mut merged: Vec<(Timestamp, Timestamp)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        if let Some((_, cur_end)) = merged.last_mut()
            && start <= *cur_end
        {
            if end > *cur_end {
                *cur_end = end;
            }
        } else {
            merged.push((start, end));
        }
    }
    let total: SignedDuration = merged
        .into_iter()
        .map(|(s, e)| (e - s).max(SignedDuration::ZERO))
        .sum();
    (participants, total.as_secs())
}

#[test]
fn overlap_summary_matches_reference_on_boundary_cases() {
    type OverlapCase = (&'static str, &'static [(i64, i64)], &'static [usize], i64);
    let cases: &[OverlapCase] = &[
        ("empty", &[], &[], 0),
        ("single", &[(0, 10)], &[], 0),
        ("disjoint", &[(0, 10), (20, 30)], &[], 0),
        ("touching", &[(20, 30), (0, 10), (10, 20)], &[0, 1, 2], 0),
        ("zero_pair", &[(5, 5), (5, 5)], &[0, 1], 0),
        ("zero_inside", &[(0, 10), (5, 5)], &[0, 1], 0),
        ("zero_bridge", &[(0, 10), (10, 10), (10, 20)], &[0, 1, 2], 0),
        ("duplicates", &[(0, 10), (0, 10), (0, 10)], &[0, 1, 2], 10),
        ("subsumed", &[(20, 30), (0, 100), (10, 50)], &[0, 1, 2], 40),
        (
            "multi_hole",
            &[(70, 80), (30, 40), (0, 10), (45, 55), (5, 15), (35, 50)],
            &[1, 2, 3, 4, 5],
            15,
        ),
        (
            "nested_holes",
            &[(0, 100), (10, 20), (15, 25), (30, 40)],
            &[0, 1, 2, 3],
            25,
        ),
    ];
    for &(name, spans, want_parts, want_secs) in cases {
        let sessions: Vec<SessionWrite> = spans
            .iter()
            .map(|&(a, b)| sw_ms(a * 1_000, b * 1_000))
            .collect();
        let got = overlap_summary(&sessions);
        assert_eq!(got, (want_parts.to_vec(), want_secs), "case {name}");
        assert_eq!(got, naive_overlap_summary(&sessions), "ref {name}");
    }
}

#[test]
fn overlap_summary_differential_parity_random_sets() {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for case_idx in 0..200u32 {
        let len = usize::try_from(next_u64() % 30).expect("fits usize");
        let base_ms = 1_700_000_000_000i64;
        // Alternate coarse (more touching/duplicate) and fine (sub-second) grids.
        let step_ms = if case_idx % 2 == 0 { 1_000 } else { 250 };
        let span = if case_idx % 3 == 0 { 8 } else { 40 };
        let sessions: Vec<SessionWrite> = (0..len)
            .map(|_| {
                let a = i64::try_from(next_u64() % span).expect("fits i64") * step_ms;
                let dur = i64::try_from(next_u64() % (span / 2 + 1)).expect("fits i64") * step_ms;
                sw_ms(base_ms + a, base_ms + a + dur)
            })
            .collect();
        assert_eq!(
            overlap_summary(&sessions),
            naive_overlap_summary(&sessions),
            "parity mismatch on random case {case_idx}"
        );
    }
}
