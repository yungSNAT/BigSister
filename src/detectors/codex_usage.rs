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
    #[must_use]
    pub const fn total(self) -> u64 {
        self.uncached_input
            .saturating_add(self.cached_input)
            .saturating_add(self.non_reasoning_output)
            .saturating_add(self.reasoning_output)
    }

    pub fn add_assign(&mut self, rhs: Self) {
        self.uncached_input = self.uncached_input.saturating_add(rhs.uncached_input);
        self.cached_input = self.cached_input.saturating_add(rhs.cached_input);
        self.non_reasoning_output = self
            .non_reasoning_output
            .saturating_add(rhs.non_reasoning_output);
        self.reasoning_output = self.reasoning_output.saturating_add(rhs.reasoning_output);
    }
}

/// Accounting diagnostic recorded when an observation violates an invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexUsageDiagnostic {
    ImpossibleSubset,
    CounterRegression,
    ConflictingModel,
    RegressingRevision,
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

/// Accounts a Codex usage stream enforcing:
/// - subset partitioning (`cached <= input`, `reasoning <= output`),
/// - cumulative delta precedence over `last_token_usage`,
/// - unexplained initial & reset baselines (0 counted) and fork prefix exclusion,
/// - stable execution-ID deduplication with monotonic revision replacement.
#[must_use]
pub fn account_codex_stream(events: &[CodexUsageEvent]) -> CodexUsageSummary {
    let mut summary = CodexUsageSummary::default();
    let mut prev_cum: Option<CodexCounters> = None;
    let mut seen_exec: HashMap<&str, (Option<&str>, CodexCounters)> = HashMap::new();

    for ev in events {
        if ev.inherited_fork_prefix {
            apply_fork_prefix(ev, &mut prev_cum, &mut seen_exec, &mut summary);
        } else if let Some(cum) = ev.cumulative {
            apply_cumulative(cum, ev.fresh_origin, &mut prev_cum, &mut summary);
        } else if let Some(last) = ev.last {
            apply_last(ev, last, &mut seen_exec, &mut summary);
        }
    }

    summary
}

fn apply_fork_prefix<'a>(
    ev: &'a CodexUsageEvent,
    prev_cum: &mut Option<CodexCounters>,
    seen_exec: &mut HashMap<&'a str, (Option<&'a str>, CodexCounters)>,
    summary: &mut CodexUsageSummary,
) {
    if let Some(cum) = ev.cumulative {
        if cum.partition().is_ok() {
            *prev_cum = Some(cum);
        } else {
            summary
                .diagnostics
                .push(CodexUsageDiagnostic::ImpossibleSubset);
        }
    }
    if let (Some(id), Some(last)) = (ev.execution_id.as_deref(), ev.last) {
        seen_exec.entry(id).or_insert((ev.model.as_deref(), last));
    }
}

fn apply_cumulative(
    cum: CodexCounters,
    fresh_origin: bool,
    prev_cum: &mut Option<CodexCounters>,
    summary: &mut CodexUsageSummary,
) {
    if cum.partition().is_err() {
        summary
            .diagnostics
            .push(CodexUsageDiagnostic::ImpossibleSubset);
        return;
    }
    let delta = match *prev_cum {
        None if fresh_origin => {
            *prev_cum = Some(cum);
            cum
        }
        None => {
            *prev_cum = Some(cum);
            return;
        }
        Some(prev) => match cum.checked_delta(prev) {
            Some(d) => {
                *prev_cum = Some(cum);
                if d.is_zero() {
                    return;
                }
                d
            }
            None => {
                *prev_cum = Some(cum);
                summary
                    .diagnostics
                    .push(CodexUsageDiagnostic::CounterRegression);
                return;
            }
        },
    };
    match delta.partition() {
        Ok(part) => summary.usage.add_assign(part),
        Err(diag) => summary.diagnostics.push(diag),
    }
}

fn apply_last<'a>(
    ev: &'a CodexUsageEvent,
    last: CodexCounters,
    seen_exec: &mut HashMap<&'a str, (Option<&'a str>, CodexCounters)>,
    summary: &mut CodexUsageSummary,
) {
    if last.partition().is_err() {
        summary
            .diagnostics
            .push(CodexUsageDiagnostic::ImpossibleSubset);
        return;
    }
    let delta = if let Some(id) = ev.execution_id.as_deref() {
        match seen_exec.get(id).copied() {
            None => {
                seen_exec.insert(id, (ev.model.as_deref(), last));
                last
            }
            Some((prev_model, prev_last)) => {
                if prev_model != ev.model.as_deref() {
                    summary
                        .diagnostics
                        .push(CodexUsageDiagnostic::ConflictingModel);
                    return;
                }
                let Some(d) = last.checked_delta(prev_last) else {
                    summary
                        .diagnostics
                        .push(CodexUsageDiagnostic::RegressingRevision);
                    return;
                };
                seen_exec.insert(id, (ev.model.as_deref(), last));
                if d.is_zero() {
                    return;
                }
                d
            }
        }
    } else {
        last
    };
    match delta.partition() {
        Ok(part) => summary.usage.add_assign(part),
        Err(diag) => summary.diagnostics.push(diag),
    }
}

#[cfg(test)]
#[path = "codex_usage_tests.rs"]
mod tests;
