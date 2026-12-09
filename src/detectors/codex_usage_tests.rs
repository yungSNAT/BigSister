use super::*;

fn c(input: u64, cached_input: u64, output: u64, reasoning_output: u64) -> CodexCounters {
    CodexCounters {
        input,
        cached_input,
        output,
        reasoning_output,
    }
}

#[test]
fn subset_partitioning_avoids_double_counting_and_rejects_impossible_subsets() {
    let p = c(10_000, 4_000, 2_000, 1_000).partition().unwrap();
    assert_eq!(p.uncached_input, 6_000);
    assert_eq!(p.cached_input, 4_000);
    assert_eq!(p.non_reasoning_output, 1_000);
    assert_eq!(p.reasoning_output, 1_000);
    assert_eq!(p.total(), 12_000);

    assert_eq!(
        c(1_000, 1_001, 100, 0).partition(),
        Err(CodexUsageDiagnostic::ImpossibleSubset)
    );
    assert_eq!(
        c(1_000, 0, 100, 101).partition(),
        Err(CodexUsageDiagnostic::ImpossibleSubset)
    );
}

#[test]
fn cumulative_baselines_repeats_resets_and_fresh_origin_match_invariants() {
    let ev = |cum, last, fresh_origin| CodexUsageEvent {
        execution_id: None,
        model: Some("gpt-5".to_string()),
        cumulative: Some(cum),
        last,
        fresh_origin,
        inherited_fork_prefix: false,
    };

    // Unexplained initial 100 -> 0; 100->140 -> 40; 140->140 (even with repeated last) -> 0;
    // 140->20 reset -> 0 + CounterRegression; 20->35 -> 15; total = 55.
    let s = account_codex_stream(&[
        ev(c(100, 0, 0, 0), Some(c(100, 0, 0, 0)), false),
        ev(c(140, 10, 0, 0), Some(c(999, 0, 0, 0)), false),
        ev(c(140, 10, 0, 0), Some(c(40, 10, 0, 0)), false),
        ev(c(20, 0, 0, 0), Some(c(20, 0, 0, 0)), false),
        ev(c(35, 5, 0, 0), None, false),
    ]);
    assert_eq!(s.usage.total(), 55);
    assert_eq!(s.usage.cached_input, 15);
    assert_eq!(s.usage.uncached_input, 40);
    assert_eq!(s.diagnostics, vec![CodexUsageDiagnostic::CounterRegression]);

    // Fresh origin proved from zero counts initial cumulative.
    let fresh = account_codex_stream(&[ev(c(50, 10, 10, 4), None, true)]);
    assert_eq!(fresh.usage.total(), 60);
    assert_eq!(fresh.usage.uncached_input, 40);
    assert_eq!(fresh.usage.non_reasoning_output, 6);

    // Impossible cumulative subset & impossible delta subset are diagnosed.
    let bad = account_codex_stream(&[
        ev(c(10, 20, 0, 0), None, true),
        ev(c(100, 0, 0, 0), None, true),
        ev(c(105, 10, 0, 0), None, false),
    ]);
    assert_eq!(
        bad.diagnostics,
        vec![
            CodexUsageDiagnostic::ImpossibleSubset,
            CodexUsageDiagnostic::ImpossibleSubset,
        ]
    );
}

fn last_ev(id: Option<&str>, model: &str, last: CodexCounters) -> CodexUsageEvent {
    CodexUsageEvent {
        execution_id: id.map(str::to_owned),
        model: Some(model.to_owned()),
        cumulative: None,
        last: Some(last),
        fresh_origin: false,
        inherited_fork_prefix: false,
    }
}

#[test]
fn fork_prefix_establishes_baseline_without_counting_inherited_usage() {
    let s = account_codex_stream(&[
        CodexUsageEvent {
            execution_id: Some("exec-parent".into()),
            model: Some("gpt-5".into()),
            cumulative: Some(c(500, 100, 50, 10)),
            last: Some(c(500, 100, 50, 10)),
            fresh_origin: false,
            inherited_fork_prefix: true,
        },
        CodexUsageEvent {
            execution_id: None,
            model: None,
            cumulative: Some(c(10, 20, 0, 0)),
            last: None,
            fresh_origin: false,
            inherited_fork_prefix: true,
        },
        CodexUsageEvent {
            execution_id: Some("exec-parent-last".into()),
            model: Some("gpt-5".into()),
            cumulative: None,
            last: Some(c(20, 0, 5, 0)),
            fresh_origin: false,
            inherited_fork_prefix: true,
        },
        CodexUsageEvent {
            execution_id: Some("exec-child".into()),
            model: Some("gpt-5".into()),
            cumulative: Some(c(600, 120, 70, 15)),
            last: None,
            fresh_origin: false,
            inherited_fork_prefix: false,
        },
    ]);
    assert_eq!(s.usage.total(), 120);
    assert_eq!(s.diagnostics, vec![CodexUsageDiagnostic::ImpossibleSubset]);
}

#[test]
fn execution_id_dedup_enforces_monotonic_revisions_and_rejects_conflicts() {
    let s = account_codex_stream(&[
        last_ev(Some("e1"), "gpt-5", c(10, 2, 4, 1)),
        last_ev(Some("e1"), "gpt-5", c(10, 2, 4, 1)),
        last_ev(Some("e1"), "gpt-5", c(15, 3, 4, 1)),
        last_ev(Some("e1"), "gpt-5-mini", c(20, 3, 4, 1)),
        last_ev(Some("e1"), "gpt-5", c(12, 3, 4, 1)),
        last_ev(Some("e2"), "gpt-5", c(5, 9, 0, 0)),
        last_ev(Some("e1"), "gpt-5", c(16, 6, 4, 1)),
        last_ev(None, "gpt-5", c(5, 0, 1, 0)),
    ]);
    assert_eq!(s.usage.total(), 19 + 6);
    assert_eq!(
        s.diagnostics,
        vec![
            CodexUsageDiagnostic::ConflictingModel,
            CodexUsageDiagnostic::RegressingRevision,
            CodexUsageDiagnostic::ImpossibleSubset,
            CodexUsageDiagnostic::ImpossibleSubset,
        ]
    );
}

#[test]
fn timestamp_fallback_chain_preserves_provenance_without_wall_clock() {
    let t1 = Timestamp::from_second(1_700_000_001).unwrap();
    let t2 = Timestamp::from_second(1_700_000_002).unwrap();
    let t3 = Timestamp::from_second(1_700_000_003).unwrap();
    let t4 = Timestamp::from_second(1_700_000_004).unwrap();

    assert_eq!(
        resolve_timestamp(Some(t1), Some(t2), Some(t3), Some(t4)),
        (Some(t1), TimestampProvenance::Event)
    );
    assert_eq!(
        resolve_timestamp(None, Some(t2), Some(t3), Some(t4)),
        (Some(t2), TimestampProvenance::StreamPrevious)
    );
    assert_eq!(
        resolve_timestamp(None, None, Some(t3), Some(t4)),
        (Some(t3), TimestampProvenance::SessionStart)
    );
    assert_eq!(
        resolve_timestamp(None, None, None, Some(t4)),
        (Some(t4), TimestampProvenance::FileMtime)
    );
    assert_eq!(
        resolve_timestamp(None, None, None, None),
        (None, TimestampProvenance::Unknown)
    );
}
