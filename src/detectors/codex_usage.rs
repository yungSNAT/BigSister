//! Normalized Codex token-usage accounting invariants (subset partitioning,
//! cumulative-vs-last delta precedence, reset & fork baselines, stable execution-ID
//! deduplication and deterministic timestamp fallback provenance).

use std::collections::HashMap;

use jiff::Timestamp;

/// Provenance of the timestamp attached to an accounted usage observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampProvenance {
    Event,
    StreamPrevious,
    SessionStart,
    FileMtime,
    Unknown,
}

/// Deterministic timestamp fallback chain (never substitutes wall-clock time).
#[must_use]
pub fn resolve_timestamp(
    event_ts: Option<Timestamp>,
    stream_prev_ts: Option<Timestamp>,
    session_start_ts: Option<Timestamp>,
    file_mtime: Option<Timestamp>,
) -> (Option<Timestamp>, TimestampProvenance) {
    if let Some(ts) = event_ts {
        (Some(ts), TimestampProvenance::Event)
    } else if let Some(ts) = stream_prev_ts {
        (Some(ts), TimestampProvenance::StreamPrevious)
    } else if let Some(ts) = session_start_ts {
        (Some(ts), TimestampProvenance::SessionStart)
    } else if let Some(ts) = file_mtime {
        (Some(ts), TimestampProvenance::FileMtime)
    } else {
        (None, TimestampProvenance::Unknown)
    }
}

/// Raw Codex token counters where `cached_input` is a subset of `input` and
/// `reasoning_output` is a subset of `output`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodexCounters {
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
    pub reasoning_output: u64,
}

/// Partitioned, non-double-counted Codex token usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodexPartitionedUsage {
    pub uncached_input: u64,
    pub cached_input: u64,
    pub non_reasoning_output: u64,
    pub reasoning_output: u64,
}

impl CodexPartitionedUsage {
    /// Total tokens without double-counting cached input or reasoning output.
    /// Saturates at `u64::MAX`; use [`Self::checked_total`] to detect overflow.
    #[must_use]
    pub const fn total(self) -> u64 {
        self.uncached_input
            .saturating_add(self.cached_input)
            .saturating_add(self.non_reasoning_output)
            .saturating_add(self.reasoning_output)
    }

    /// Exact total tokens, returning `None` if the sum exceeds `u64::MAX`.
    #[must_use]
    pub const fn checked_total(self) -> Option<u64> {
        let Some(a) = self.uncached_input.checked_add(self.cached_input) else {
            return None;
        };
        let Some(b) = a.checked_add(self.non_reasoning_output) else {
            return None;
        };
        b.checked_add(self.reasoning_output)
    }

    /// Adds `rhs` saturating on overflow; returns `true` if any component or the
    /// combined total overflowed `u64::MAX`.
    pub fn add_assign_checked(&mut self, rhs: Self) -> bool {
        let mut overflowed = false;
        for (dst, src) in [
            (&mut self.uncached_input, rhs.uncached_input),
            (&mut self.cached_input, rhs.cached_input),
            (&mut self.non_reasoning_output, rhs.non_reasoning_output),
            (&mut self.reasoning_output, rhs.reasoning_output),
        ] {
            match dst.checked_add(src) {
                Some(v) => *dst = v,
                None => {
                    *dst = u64::MAX;
                    overflowed = true;
                }
            }
        }
        overflowed || self.checked_total().is_none()
    }
}

/// Accounting diagnostic recorded when an observation violates an invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexUsageDiagnostic {
    ImpossibleSubset,
    CounterRegression,
    ConflictingModel,
    RegressingRevision,
    CounterOverflow,
}

impl CodexCounters {
    /// Partitions raw Codex counters using checked subtraction, rejecting impossible
    /// subset relationships (`cached_input > input` or `reasoning_output > output`).
    pub fn partition(self) -> Result<CodexPartitionedUsage, CodexUsageDiagnostic> {
        let uncached_input = self
            .input
            .checked_sub(self.cached_input)
            .ok_or(CodexUsageDiagnostic::ImpossibleSubset)?;
        let non_reasoning_output = self
            .output
            .checked_sub(self.reasoning_output)
            .ok_or(CodexUsageDiagnostic::ImpossibleSubset)?;
        Ok(CodexPartitionedUsage {
            uncached_input,
            cached_input: self.cached_input,
            non_reasoning_output,
            reasoning_output: self.reasoning_output,
        })
    }

    /// Computes a coherent component-wise delta `self - prev`. Returns `None` if any
    /// component regressed (never clamps individual negative deltas to zero).
    #[must_use]
    pub fn checked_delta(self, prev: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_sub(prev.input)?,
            cached_input: self.cached_input.checked_sub(prev.cached_input)?,
            output: self.output.checked_sub(prev.output)?,
            reasoning_output: self.reasoning_output.checked_sub(prev.reasoning_output)?,
        })
    }

    #[must_use]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_add(rhs.input)?,
            cached_input: self.cached_input.checked_add(rhs.cached_input)?,
            output: self.output.checked_add(rhs.output)?,
            reasoning_output: self.reasoning_output.checked_add(rhs.reasoning_output)?,
        })
    }

    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.input == 0 && self.cached_input == 0 && self.output == 0 && self.reasoning_output == 0
    }
}

/// One Codex usage event in stream order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexUsageEvent {
    pub execution_id: Option<String>,
    pub model: Option<String>,
    pub cumulative: Option<CodexCounters>,
    pub last: Option<CodexCounters>,
    /// True only when transcript evidence proves a fresh execution starting from zero.
    pub fresh_origin: bool,
    /// True for an explicitly identifiable inherited fork prefix record.
    pub inherited_fork_prefix: bool,
}

/// Result of accounting a stream of Codex usage events.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CodexUsageSummary {
    pub usage: CodexPartitionedUsage,
    pub diagnostics: Vec<CodexUsageDiagnostic>,
}

struct StreamState<'a> {
    prev_cum: Option<CodexCounters>,
    pending_last: CodexCounters,
    seen_exec: HashMap<&'a str, (Option<&'a str>, Option<CodexCounters>)>,
    summary: CodexUsageSummary,
}

impl<'a> StreamState<'a> {
    fn new() -> Self {
        Self {
            prev_cum: None,
            pending_last: CodexCounters::default(),
            seen_exec: HashMap::new(),
            summary: CodexUsageSummary::default(),
        }
    }

    fn record_usage(&mut self, part: CodexPartitionedUsage) {
        if self.summary.usage.add_assign_checked(part) {
            self.summary
                .diagnostics
                .push(CodexUsageDiagnostic::CounterOverflow);
        }
    }

    fn validate_exec_model(&self, ev: &'a CodexUsageEvent) -> Result<(), CodexUsageDiagnostic> {
        if let Some(id) = ev.execution_id.as_deref()
            && let Some((prev_model, _)) = self.seen_exec.get(id).copied()
            && prev_model != ev.model.as_deref()
        {
            return Err(CodexUsageDiagnostic::ConflictingModel);
        }
        Ok(())
    }

    fn validate_last(
        &self,
        ev: &'a CodexUsageEvent,
        last: CodexCounters,
    ) -> Result<(CodexCounters, CodexPartitionedUsage), CodexUsageDiagnostic> {
        last.partition()?;
        self.validate_exec_model(ev)?;
        let delta = match ev
            .execution_id
            .as_deref()
            .and_then(|id| self.seen_exec.get(id).and_then(|(_, prev)| *prev))
        {
            None => last,
            Some(prev_last) => last
                .checked_delta(prev_last)
                .ok_or(CodexUsageDiagnostic::RegressingRevision)?,
        };
        let part = delta.partition()?;
        Ok((delta, part))
    }

    fn validate_optional_last(&self, ev: &'a CodexUsageEvent) -> Result<(), CodexUsageDiagnostic> {
        match ev.last {
            Some(last) => self.validate_last(ev, last).map(|_| ()),
            None => self.validate_exec_model(ev),
        }
    }

    fn commit_exec(&mut self, ev: &'a CodexUsageEvent, observed: Option<CodexCounters>) {
        if let Some(id) = ev.execution_id.as_deref() {
            let prev_last = self.seen_exec.get(id).and_then(|(_, l)| *l);
            self.seen_exec
                .insert(id, (ev.model.as_deref(), observed.or(prev_last)));
        }
    }

    fn cumulative_baseline(
        &mut self,
        ev: &'a CodexUsageEvent,
        cum: CodexCounters,
    ) -> Option<CodexCounters> {
        match self.prev_cum {
            None if !ev.fresh_origin => {
                self.prev_cum = Some(cum);
                self.pending_last = CodexCounters::default();
                self.commit_exec(ev, ev.last);
                None
            }
            None => Some(self.pending_last),
            Some(prev) => match prev.checked_add(self.pending_last) {
                Some(eff) => Some(eff),
                None => {
                    self.prev_cum = Some(cum);
                    self.pending_last = CodexCounters::default();
                    self.commit_exec(ev, ev.last);
                    self.summary
                        .diagnostics
                        .push(CodexUsageDiagnostic::CounterOverflow);
                    None
                }
            },
        }
    }

    fn apply_cumulative_inner(
        &mut self,
        ev: &'a CodexUsageEvent,
        cum: CodexCounters,
        count_usage: bool,
    ) {
        if cum.partition().is_err() {
            self.summary
                .diagnostics
                .push(CodexUsageDiagnostic::ImpossibleSubset);
            return;
        }
        if let Err(diag) = self.validate_optional_last(ev) {
            self.summary.diagnostics.push(diag);
            return;
        }
        let Some(baseline) = self.cumulative_baseline(ev, cum) else {
            return;
        };
        let Some(delta) = cum.checked_delta(baseline) else {
            self.prev_cum = Some(cum);
            self.pending_last = CodexCounters::default();
            self.commit_exec(ev, ev.last);
            self.summary
                .diagnostics
                .push(CodexUsageDiagnostic::CounterRegression);
            return;
        };
        let part = match delta.partition() {
            Ok(p) => p,
            Err(diag) => {
                self.summary.diagnostics.push(diag);
                return;
            }
        };
        let exec_obs = self.next_exec_observation(ev, delta);
        self.prev_cum = Some(cum);
        self.pending_last = CodexCounters::default();
        self.commit_exec(ev, exec_obs);
        if count_usage && !delta.is_zero() {
            self.record_usage(part);
        }
    }

    fn next_exec_observation(
        &mut self,
        ev: &'a CodexUsageEvent,
        delta: CodexCounters,
    ) -> Option<CodexCounters> {
        if let Some(last) = ev.last {
            return Some(last);
        }
        let prev_exec = ev
            .execution_id
            .as_deref()
            .and_then(|id| self.seen_exec.get(id).and_then(|(_, l)| *l));
        match prev_exec {
            None => Some(delta),
            Some(prev) => match prev.checked_add(delta) {
                Some(sum) => Some(sum),
                None => {
                    self.summary
                        .diagnostics
                        .push(CodexUsageDiagnostic::CounterOverflow);
                    Some(prev)
                }
            },
        }
    }

    fn apply_last_inner(
        &mut self,
        ev: &'a CodexUsageEvent,
        last: CodexCounters,
        count_usage: bool,
    ) {
        let (delta, part) = match self.validate_last(ev, last) {
            Ok(v) => v,
            Err(diag) => {
                self.summary.diagnostics.push(diag);
                return;
            }
        };
        let Some(next_pending) = self.pending_last.checked_add(delta) else {
            self.summary
                .diagnostics
                .push(CodexUsageDiagnostic::CounterOverflow);
            return;
        };
        self.commit_exec(ev, Some(last));
        self.pending_last = next_pending;
        if count_usage && !delta.is_zero() {
            self.record_usage(part);
        }
    }
}

/// Accounts a Codex usage stream enforcing:
/// - subset partitioning (`cached <= input`, `reasoning <= output`),
/// - cumulative delta precedence reconciled with `last_token_usage`,
/// - unexplained initial & reset baselines (0 counted) and fork prefix exclusion,
/// - stable execution-ID deduplication with monotonic revision replacement,
/// - explicit overflow diagnostics without wrapping or panicking.
#[must_use]
pub fn account_codex_stream(events: &[CodexUsageEvent]) -> CodexUsageSummary {
    let mut state = StreamState::new();
    for ev in events {
        let count_usage = !ev.inherited_fork_prefix;
        if let Some(cum) = ev.cumulative {
            state.apply_cumulative_inner(ev, cum, count_usage);
        } else if let Some(last) = ev.last {
            state.apply_last_inner(ev, last, count_usage);
        }
    }
    state.summary
}

#[cfg(test)]
#[path = "codex_usage_tests.rs"]
mod tests;
