use super::*;

fn c(input: u64, cached_input: u64, output: u64, reasoning_output: u64) -> CodexCounters {
    CodexCounters {
        input,
        cached_input,
        output,
        reasoning_output,
    }
}

fn cum_ev(
    id: Option<&str>,
    model: &str,
    cum: CodexCounters,
    last: Option<CodexCounters>,
    fresh_origin: bool,
) -> CodexUsageEvent {
    CodexUsageEvent {
        execution_id: id.map(str::to_owned),
        model: Some(model.to_owned()),
        cumulative: Some(cum),
        last,
        fresh_origin,
        inherited_fork_prefix: false,
    }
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
fn subset_partitioning_avoids_double_counting_and_rejects_impossible_subsets() {
    let p = c(10_000, 4_000, 2_000, 1_000).partition().unwrap();
    assert_eq!(p.uncached_input, 6_000);
    assert_eq!(p.cached_input, 4_000);
    assert_eq!(p.non_reasoning_output, 1_000);
    assert_eq!(p.reasoning_output, 1_000);
    assert_eq!(p.total(), 12_000);
    assert_eq!(p.checked_total(), Some(12_000));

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
    // Unexplained initial 100 -> 0; 100->140 -> 40; 140->140 (even with repeated last) -> 0;
    // 140->20 reset -> 0 + CounterRegression; 20->35 -> 15; total = 55.
    let s = account_codex_stream(&[
        cum_ev(None, "gpt-5", c(100, 0, 0, 0), Some(c(100, 0, 0, 0)), false),
        cum_ev(
            None,
            "gpt-5",
            c(140, 10, 0, 0),
            Some(c(999, 0, 0, 0)),
            false,
        ),
        cum_ev(
            None,
            "gpt-5",
            c(140, 10, 0, 0),
            Some(c(40, 10, 0, 0)),
            false,
        ),
        cum_ev(None, "gpt-5", c(20, 0, 0, 0), Some(c(20, 0, 0, 0)), false),
        cum_ev(None, "gpt-5", c(35, 5, 0, 0), None, false),
    ]);
    assert_eq!(s.usage.total(), 55);
    assert_eq!(s.usage.cached_input, 15);
    assert_eq!(s.usage.uncached_input, 40);
    assert_eq!(s.diagnostics, vec![CodexUsageDiagnostic::CounterRegression]);

    // Fresh origin proved from zero counts initial cumulative.
    let fresh = account_codex_stream(&[cum_ev(None, "gpt-5", c(50, 10, 10, 4), None, true)]);
    assert_eq!(fresh.usage.total(), 60);
    assert_eq!(fresh.usage.uncached_input, 40);
    assert_eq!(fresh.usage.non_reasoning_output, 6);

    // Impossible cumulative subset & impossible delta subset are diagnosed without poisoning baseline.
    let bad = account_codex_stream(&[
        cum_ev(None, "gpt-5", c(10, 20, 0, 0), None, true),
        cum_ev(None, "gpt-5", c(100, 0, 0, 0), None, true),
        cum_ev(None, "gpt-5", c(105, 10, 0, 0), None, false),
    ]);
    assert_eq!(
        bad.diagnostics,
        vec![
            CodexUsageDiagnostic::ImpossibleSubset,
            CodexUsageDiagnostic::ImpossibleSubset,
        ]
    );
}

#[test]
fn mixed_cumulative_and_last_reconcile_without_double_counting_and_check_exec_conflicts() {
    // Fresh cumulative 100 + last-only 20 + cumulative 120 => total 120 (not 140),
    // then cumulative 150 => +30 => total 150.
    let s = account_codex_stream(&[
        cum_ev(Some("e1"), "gpt-5", c(100, 0, 0, 0), None, true),
        last_ev(Some("e2"), "gpt-5", c(20, 0, 0, 0)),
        cum_ev(
            Some("e2"),
            "gpt-5",
            c(120, 0, 0, 0),
            Some(c(20, 0, 0, 0)),
            false,
        ),
        cum_ev(Some("e3"), "gpt-5", c(150, 0, 0, 0), None, false),
        // Conflicting model on cumulative event for existing exec ID is rejected.
        cum_ev(Some("e1"), "gpt-5-mini", c(200, 0, 0, 0), None, false),
    ]);
    assert_eq!(s.usage.total(), 150);
    assert_eq!(s.diagnostics, vec![CodexUsageDiagnostic::ConflictingModel]);

    // Cumulative-only execution record followed by last-only and cumulative for same exec ID => 100.
    let same_exec = account_codex_stream(&[
        cum_ev(Some("e1"), "gpt-5", c(100, 0, 0, 0), None, true),
        last_ev(Some("e1"), "gpt-5", c(100, 0, 0, 0)),
        cum_ev(Some("e1"), "gpt-5", c(100, 0, 0, 0), None, false),
    ]);
    assert_eq!(same_exec.usage.total(), 100);
    assert!(same_exec.diagnostics.is_empty());
}

fn fork_ev(
    id: Option<&str>,
    model: Option<&str>,
    cumulative: Option<CodexCounters>,
    last: Option<CodexCounters>,
) -> CodexUsageEvent {
    CodexUsageEvent {
        execution_id: id.map(str::to_owned),
        model: model.map(str::to_owned),
        cumulative,
        last,
        fresh_origin: false,
        inherited_fork_prefix: true,
    }
}

#[test]
fn fork_prefix_tracks_latest_revision_and_validates_inherited_records() {
    let s = account_codex_stream(&[
        fork_ev(
            Some("exec-parent"),
            Some("gpt-5"),
            Some(c(500, 100, 50, 10)),
            Some(c(500, 100, 50, 10)),
        ),
        // Malformed cumulative & last subsets in prefix are rejected without poisoning state.
        fork_ev(None, None, Some(c(10, 20, 0, 0)), None),
        fork_ev(
            Some("exec-parent-last"),
            Some("gpt-5"),
            None,
            Some(c(5, 9, 0, 0)),
        ),
        // Inherited execution revised 10 -> 15; non-prefix replay at 15 must add 0.
        fork_ev(
            Some("exec-parent-last"),
            Some("gpt-5"),
            None,
            Some(c(10, 0, 0, 0)),
        ),
        fork_ev(
            Some("exec-parent-last"),
            Some("gpt-5"),
            None,
            Some(c(15, 0, 0, 0)),
        ),
        last_ev(Some("exec-parent-last"), "gpt-5", c(15, 0, 0, 0)),
        cum_ev(
            Some("exec-child"),
            "gpt-5",
            c(600, 120, 70, 15),
            None,
            false,
        ),
    ]);
    // Child cumulative 670 minus inherited (550 cumulative + 15 last-only) = 105.
    assert_eq!(s.usage.total(), 105);
    assert_eq!(
        s.diagnostics,
        vec![
            CodexUsageDiagnostic::ImpossibleSubset,
            CodexUsageDiagnostic::ImpossibleSubset,
        ]
    );
}

#[test]
fn fork_prefix_reconciles_inherited_last_and_rejects_impossible_delta() {
    let fork_reconcile = account_codex_stream(&[
        fork_ev(None, None, None, None),
        fork_ev(None, Some("gpt-5"), Some(c(100, 0, 0, 0)), None),
        fork_ev(None, Some("gpt-5"), Some(c(105, 10, 0, 0)), None),
        fork_ev(Some("p-last"), Some("gpt-5"), None, Some(c(20, 0, 0, 0))),
        cum_ev(Some("c1"), "gpt-5", c(150, 0, 0, 0), None, false),
    ]);
    assert_eq!(fork_reconcile.usage.total(), 30);
    assert_eq!(
        fork_reconcile.diagnostics,
        vec![CodexUsageDiagnostic::ImpossibleSubset]
    );

    // Fresh-origin inherited cumulative-only record establishes exec baseline without counting.
    let mut inherited_fresh = fork_ev(Some("e-inh"), Some("gpt-5"), Some(c(100, 0, 0, 0)), None);
    inherited_fresh.fresh_origin = true;
    let inh_replay = account_codex_stream(&[
        inherited_fresh,
        last_ev(Some("e-inh"), "gpt-5", c(100, 0, 0, 0)),
    ]);
    assert_eq!(inh_replay.usage.total(), 0);
    assert!(inh_replay.diagnostics.is_empty());
}

#[test]
fn execution_id_dedup_enforces_monotonic_revisions_and_preserves_baseline_on_rejection() {
    let s = account_codex_stream(&[
        last_ev(Some("e1"), "gpt-5", c(100, 20, 0, 0)),
        last_ev(Some("e1"), "gpt-5", c(100, 20, 0, 0)),
        // Invalid delta (+1 input, +10 cached) must be rejected WITHOUT advancing baseline.
        last_ev(Some("e1"), "gpt-5", c(101, 30, 0, 0)),
        // Subsequent valid revision recovers against baseline (100, 20) -> +10 input, +10 cached.
        last_ev(Some("e1"), "gpt-5", c(110, 30, 0, 0)),
        last_ev(Some("e1"), "gpt-5-mini", c(120, 30, 0, 0)),
        last_ev(Some("e1"), "gpt-5", c(90, 20, 0, 0)),
        last_ev(Some("e2"), "gpt-5", c(5, 9, 0, 0)),
        last_ev(None, "gpt-5", c(5, 0, 1, 0)),
    ]);
    assert_eq!(s.usage.total(), 110 + 6);
    assert_eq!(s.usage.cached_input, 30);
    assert_eq!(s.usage.uncached_input, 85);
    assert_eq!(
        s.diagnostics,
        vec![
            CodexUsageDiagnostic::ImpossibleSubset,
            CodexUsageDiagnostic::ConflictingModel,
            CodexUsageDiagnostic::RegressingRevision,
            CodexUsageDiagnostic::ImpossibleSubset,
        ]
    );
}

#[test]
fn overflow_boundaries_saturate_and_emit_explicit_diagnostic() {
    let max_in = c(u64::MAX, 0, 1, 0);
    let p = max_in.partition().unwrap();
    assert_eq!(p.checked_total(), None);
    assert_eq!(p.total(), u64::MAX);
    assert_eq!(
        CodexPartitionedUsage {
            uncached_input: u64::MAX,
            cached_input: 1,
            non_reasoning_output: 0,
            reasoning_output: 0,
        }
        .checked_total(),
        None
    );

    let mut acc = CodexPartitionedUsage::default();
    assert!(acc.add_assign_checked(p));
    assert!(acc.add_assign_checked(CodexPartitionedUsage {
        uncached_input: 1,
        cached_input: 0,
        non_reasoning_output: 0,
        reasoning_output: 0,
    }));
    assert_eq!(acc.uncached_input, u64::MAX);

    // Pending-last overflow + cumulative effective-baseline overflow both emit CounterOverflow.
    let s1 = account_codex_stream(&[
        last_ev(None, "gpt-5", c(u64::MAX, 0, 0, 0)),
        last_ev(None, "gpt-5", c(1, 0, 0, 0)),
    ]);
    assert_eq!(s1.diagnostics, vec![CodexUsageDiagnostic::CounterOverflow]);

    // Inherited effective-baseline overflow recovers cleanly for subsequent child deltas.
    let s2 = account_codex_stream(&[
        fork_ev(None, Some("gpt-5"), Some(c(u64::MAX, 0, 0, 0)), None),
        fork_ev(None, Some("gpt-5"), None, Some(c(1, 0, 0, 0))),
        cum_ev(None, "gpt-5", c(10, 0, 0, 0), None, false),
        cum_ev(None, "gpt-5", c(25, 0, 0, 0), None, false),
    ]);
    assert_eq!(s2.usage.total(), 15);
    assert_eq!(s2.diagnostics, vec![CodexUsageDiagnostic::CounterOverflow]);
}

#[test]
fn exec_counter_overflow_emits_diagnostic_and_preserves_monotonic_ceiling() {
    let s3 = account_codex_stream(&[
        cum_ev(Some("e-max"), "gpt-5", c(u64::MAX, 0, 0, 0), None, true),
        cum_ev(None, "gpt-5", c(0, 0, 0, 0), None, false),
        cum_ev(Some("e-max"), "gpt-5", c(10, 0, 0, 0), None, false),
        last_ev(Some("e-max"), "gpt-5", c(50, 0, 0, 0)),
    ]);
    assert_eq!(
        s3.diagnostics,
        vec![
            CodexUsageDiagnostic::CounterRegression,
            CodexUsageDiagnostic::CounterOverflow,
            CodexUsageDiagnostic::CounterOverflow,
            CodexUsageDiagnostic::RegressingRevision,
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
