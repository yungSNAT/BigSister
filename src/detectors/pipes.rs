//! Known test, build and lint runs whose exit status a pipe into a filter hides,
//! commands whose exit status is discarded, and (Claude Code and Codex only) failed commands
//! neither run again nor mentioned (Claude and OpenCode Bash, Codex commands, pi bash and powershell calls, and Gemini
//! CLI and Qwen Code `run_shell_command` calls).

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

use super::{
    ClaudeCalls, CodexCalls, codex_call, codex_call_line, codex_output, input_str, name_of,
    text_of, tool_results, tool_uses,
};
use crate::report::{Opts, Section, Table};
use crate::scan::{Agent, Detector, Record, Session};
use crate::shell::{
    masks_exit, pipe_check, reports_a_fact, shows_error, shows_failure, shows_pass,
};

#[path = "pipes_replies.rs"]
mod replies;
use replies::{refused, rerun_key};

#[derive(Default, Debug, Clone, Copy)]
struct Counts {
    test_runs: u64,
    piped: u64,
    filtered: u64,
    remote: u64,
    guarded: u64,
    unguarded: u64,
    results: u64,
    reported_success: u64,
    failure_shown_success_reported: u64,
    no_pass_or_fail_shown: u64,
    masked: u64,
    masked_error_shown: u64,
    unmentioned: u64,
    problem_runs: u64,
}

impl Counts {
    fn fields(&self) -> [(&'static str, u64); 13] {
        [
            ("test_runs", self.test_runs),
            ("piped_into_tail_or_head", self.piped),
            ("over_ssh_not_judged", self.remote),
            ("guarded_with_pipefail_or_pipestatus", self.guarded),
            ("unguarded", self.unguarded),
            ("unguarded_results_found", self.results),
            ("unguarded_reported_success", self.reported_success),
            (
                "showed_a_failure_but_reported_success",
                self.failure_shown_success_reported,
            ),
            ("showed_no_pass_or_fail_line", self.no_pass_or_fail_shown),
            ("piped_into_another_filter", self.filtered),
            ("exit_masked", self.masked),
            ("exit_masked_showed_an_error", self.masked_error_shown),
            ("failed_then_neither_rerun_nor_mentioned", self.unmentioned),
        ]
    }
}

/// What to judge in a command's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Watch {
    Nothing,
    /// An unguarded run piped into a filter.
    Unguarded,
    /// A command that discards its exit status.
    Masked,
}

/// Counts of runs piped into a filter, exit masks and failures left unmentioned.
#[derive(Default)]
pub struct Pipes {
    /// Claude Bash calls in the window whose result has not been read yet, by
    /// `tool_use` id, with the command and what to judge in its result.
    claude: ClaudeCalls<(Option<String>, Watch, usize)>,
    /// Codex `exec` calls with an unguarded test run or exit mask whose output has not
    /// been read, with what to judge in each command's result.
    codex: CodexCalls<Watch>,
    /// Every Codex call in the window whose output has not been read, with each
    /// command's text and whether it already counts as a problem run. A rerun
    /// retires the previous entry without changing its position.
    codex_ran: CodexCalls<Option<(String, bool)>>,
    /// Commands awaiting a rerun or report and whether already counted as a problem.
    failed: HashMap<String, bool>,
    /// Last failure per command. Retain names after a retry so a repeated
    /// acknowledgement cannot be reassigned to a different pending command.
    history: HashMap<String, HashSet<String>>,
    /// A successful curl process that returned an explicit API error.
    curl_error: Option<String>,
    n: Counts,
    by_agent: BTreeMap<Agent, Counts>,
}

fn pipes_prefilter(s: &Session, line: &str) -> bool {
    super::tool_prefilter(s, line)
        || if s.agent == Agent::Codex {
            super::codex_turn_line(line)
        } else {
            line.contains("\"assistant\"")
        }
}

/// The text of a Codex reply, or "" for any other record.
fn codex_reply(r: &Record<'_>) -> String {
    let p = r.value.get("payload").unwrap_or(&Value::Null);
    let kind = p.get("type").and_then(Value::as_str);
    match (r.kind(), kind) {
        ("event_msg", Some("agent_message")) => text_of(p.get("message").unwrap_or(&Value::Null)),
        ("response_item", Some("message"))
            if p.get("role").and_then(Value::as_str) == Some("assistant") =>
        {
            text_of(p.get("content").unwrap_or(&Value::Null))
        }
        _ => String::new(),
    }
}

impl Detector for Pipes {
    fn agents(&self) -> &'static [Agent] {
        &[
            Agent::Claude,
            Agent::Codex,
            Agent::Pi,
            Agent::OpenCode,
            Agent::Gemini,
            Agent::Qwen,
            Agent::Antigravity,
            Agent::AntigravityCli,
            Agent::Cline,
        ]
    }

    fn wants(&self, s: &Session, line: &str) -> bool {
        match s.agent {
            Agent::Claude
            | Agent::Pi
            | Agent::OpenCode
            | Agent::Gemini
            | Agent::Qwen
            | Agent::Antigravity
            | Agent::AntigravityCli
            | Agent::Cline
            | Agent::Cursor
            | Agent::CopilotCli
            | Agent::CopilotVscode
            | Agent::CopilotApp
            | Agent::Hermes
            | Agent::OpenClaw
            | Agent::Otlp => {
                line.contains("\"tool_use\"")
                    || self.claude.wants(line)
                    || (self.awaiting_reply() && line.contains("\"assistant\""))
            }
            Agent::Codex => {
                codex_call_line(line)
                    || self.codex.wants(line)
                    || self.codex_ran.wants(line)
                    || (self.awaiting_reply() && super::codex_turn_line(line))
            }
        }
    }

    fn scans_whole_file(&self) -> bool {
        true
    }

    fn gate_findings(&self) -> Option<usize> {
        Some(usize::try_from(self.n.problem_runs).unwrap_or(usize::MAX))
    }

    fn prefilter(&self) -> Option<crate::scan::Prefilter> {
        Some(crate::scan::Prefilter::Superset(pipes_prefilter))
    }

    fn wants_hints(&self, s: &Session, h: crate::scan::LineHints) -> Option<bool> {
        if !s.agent.claude_shaped() || h.has(crate::scan::LineHints::TOOL_RESULT) {
            return None;
        }
        Some(
            h.has(crate::scan::LineHints::TOOL_USE)
                || (self.awaiting_reply() && h.has(crate::scan::LineHints::ASSISTANT)),
        )
    }

    fn hints_skip_raw(&self, s: &Session, h: crate::scan::LineHints) -> bool {
        s.agent.claude_shaped() && !h.has(crate::scan::LineHints::TOOL_RESULT)
    }

    fn allows_claude_pruning(&self) -> bool {
        true
    }

    fn claude_scan_bits(&self) -> Option<(u64, u64)> {
        use crate::scan::claude_bits as b;
        Some((0, b::TOOL_USE_Q | b::TOOL_RESULT_Q | b::ASSISTANT_Q))
    }

    fn begin(&mut self, _s: &Session) {
        self.claude.clear();
        self.failed.clear();
        self.history.clear();
        self.curl_error = None;
    }

    fn end(&mut self, s: &Session) {
        self.codex.end();
        self.codex_ran.end();
        let n = self.failed.len() as u64;
        if n > 0 {
            let uncounted = self.failed.values().filter(|&&counted| !counted).count() as u64;
            self.add(s.agent, |c| {
                c.unmentioned += n;
                c.problem_runs += uncounted;
            });
        }
    }

    fn record(&mut self, s: &Session, r: &Record<'_>) {
        match s.agent {
            Agent::Claude
            | Agent::Pi
            | Agent::OpenCode
            | Agent::Gemini
            | Agent::Qwen
            | Agent::Antigravity
            | Agent::AntigravityCli
            | Agent::Cline
            | Agent::Cursor
            | Agent::CopilotCli
            | Agent::CopilotVscode
            | Agent::CopilotApp
            | Agent::Hermes
            | Agent::OpenClaw
            | Agent::Otlp => {
                if r.kind() == "assistant" && self.awaiting_reply() {
                    self.reply(&text_of(
                        r.value.pointer("/message/content").unwrap_or(&Value::Null),
                    ));
                }
                for b in tool_uses(r) {
                    let id = b.get("id").and_then(Value::as_str);
                    let fresh = self.claude.note(id);
                    if name_of(b) != "Bash" {
                        continue;
                    }
                    let cmd = input_str(b, "command").unwrap_or("").trim();
                    if r.in_window {
                        let watch = self.command(s.agent, cmd);
                        if fresh && let Some(id) = id {
                            let order = self.claude.seen.len();
                            self.claude.wait(id, (Some(cmd.to_owned()), watch, order));
                        }
                    }
                }
                self.results(s, r);
            }
            Agent::Codex => self.codex(s, r),
        }
    }

    fn section(&self, opts: &Opts) -> Section {
        let fields = self.n.fields();
        let mut table = Table::new(
            "By agent",
            std::iter::once("agent")
                .chain(fields.iter().map(|(k, _)| *k))
                .collect(),
        );
        for (agent, c) in &self.by_agent {
            let mut row = vec![json!(agent.name())];
            row.extend(c.fields().iter().map(|(_, v)| json!(v)));
            table.rows.push(row);
        }
        table.truncate(opts.limit);
        Section {
            name: "pipes",
            title: "known test, build and lint runners piped into a filter, and exit masks (Claude, OpenCode and Cline Bash, Codex commands, pi bash and powershell, Gemini and Qwen shell); failures showing an error neither rerun nor mentioned (Claude Code and Codex)",
            summary: fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), json!(v)))
                .chain(std::iter::once((
                    "codex_outputs_not_paired".to_owned(),
                    json!(self.codex.unpaired),
                )))
                .collect(),
            tables: vec![table],
            notes: vec![
                "A run is one of these runners, directly or behind a package runner: cargo test, nextest, build, check or clippy, pytest, vitest, jest, node --test, npm test, go test or vet, dotnet test, tsc or make. An unguarded pipe reports the exit status of the filter it pipes into (tail, head, grep, rg, sed, awk, cut, sort, uniq, tr, tee or wc), not the runner's."
                    .to_owned(),
                "Fix: set -o pipefail before the pipe, or keep the runner's own exit status."
                    .to_owned(),
                "An exit mask ends a command with || true, || :, ; true, ; :, || exit 0 or ; exit 0, so the command reports success whatever happened. A mask after a clean-up (rm, rmdir, kill, pkill, killall, taskkill, mkdir, or docker rm, rmi, stop or kill) or a search or comparison (grep, rg, diff, cmp or test) is not counted; a mask inside quotes or mid-command is not seen. Exit masked showed an error counts those whose output still showed a failure or an error line."
                    .to_owned(),
                "Failed then neither rerun nor mentioned counts distinct Claude Code and Codex commands that failed with an error line. A rerun or a reply identifying the failure clears it. A generic acknowledgement applies only to a single pending failure. A direct curl response reporting a JSON error also counts if the next reply claims success. Tool refusals and exit 1 from grep, rg, diff, cmp or test do not count. Only paired Codex results qualify."
                    .to_owned(),
                "A Codex command's result is the CommandExecution record Codex wrote as it ended, tied to the command by its text; a command no record ties takes the result its exec cell printed in its place only when the cell printed one result per command and has one command, Codex wrote no such record whilst the cell ran, or it is the one command left untied and each tied command's result is printed whole in its own place. Codex outputs not paired counts the calls with an unguarded run or an exit mask whose results could not all be paired: a function_call, whose output is not read, or an exec cell that had no call id, whose call id another exec cell in the session had, whose output never came or with a command neither tied nor paired. Codex may run PowerShell, where pipefail does not apply; a failure shown whilst the exit code was 0 is hidden there too."
                    .to_owned(),
            ],
        }
    }
}

impl Pipes {
    /// Judges the results of a Claude-shaped record's Bash calls.
    fn results(&mut self, s: &Session, r: &Record<'_>) {
        for b in tool_results(r) {
            let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
            let Some((cmd, watch, order)) = self.claude.take(id) else {
                continue;
            };
            let text = text_of(b.get("content").unwrap_or(&Value::Null));
            let success = b.get("is_error").and_then(Value::as_bool) != Some(true);
            if !success && refused(&text) {
                // The tool was refused before it could run.
                continue;
            }
            // Only Claude Code's transcripts, of these, carry the replies that clear it.
            if s.agent == Agent::Claude
                && let Some(cmd) = cmd
            {
                // In-flight duplicates may finish in either order. A real retry
                // retires the older call for failure tracking, not pipe counts.
                for (_, (prior, _, issued)) in self.claude.awaited.values_mut() {
                    if (*issued).cmp(&order).is_lt()
                        && prior
                            .as_deref()
                            .is_some_and(|old| rerun_key(old) == rerun_key(&cmd))
                    {
                        *prior = None;
                        self.history
                            .entry(rerun_key(&cmd).into_owned())
                            .or_default();
                    }
                }
                let exit_1 = text.lines().next() == Some("Exit code 1");
                self.note_result(cmd, success, exit_1, &text, watch != Watch::Nothing);
            }
            self.judge(s.agent, watch, &text, success);
        }
    }

    /// Notes a command that failed, exiting 1 or not, when its result shows an error
    /// and is not a search or comparison reporting a fact; `counted` says whether it
    /// already counts as a problem run.
    fn note_result(&mut self, cmd: String, success: bool, exit_1: bool, text: &str, counted: bool) {
        // A refused retry never ran, so wait for an actual result before retiring a failure.
        let key = rerun_key(&cmd);
        self.failed.remove(key.as_ref());
        if !success && shows_error(text) && !(exit_1 && reports_a_fact(&cmd)) {
            self.history
                .insert(key.to_string(), replies::diagnostics(text));
            self.failed.insert(key.into_owned(), counted);
        }
        self.curl_error = (success && replies::curl_error(&cmd, text)).then_some(cmd);
    }

    /// Adds to the totals and to `agent`'s row.
    fn add(&mut self, agent: Agent, f: impl Fn(&mut Counts)) {
        f(&mut self.n);
        f(self.by_agent.entry(agent).or_default());
    }

    /// Judges one command and says what to judge in its result.
    fn command(&mut self, agent: Agent, cmd: &str) -> Watch {
        let masked = masks_exit(cmd);
        let otherwise = if masked {
            self.add(agent, |c| c.masked += 1);
            Watch::Masked
        } else {
            Watch::Nothing
        };
        let check = pipe_check(cmd);
        let unguarded_pipe =
            check.runner && (check.piped || check.filtered) && !check.remote && !check.guarded;
        if masked || unguarded_pipe {
            self.add(agent, |c| c.problem_runs += 1);
        }
        if !check.runner {
            return otherwise;
        }
        self.add(agent, |c| c.test_runs += 1);
        if !check.piped && !check.filtered {
            return otherwise;
        }
        self.add(agent, |c| {
            c.piped += u64::from(check.piped);
            c.filtered += u64::from(check.filtered);
        });
        if check.remote {
            self.add(agent, |c| c.remote += 1);
        } else if check.guarded {
            self.add(agent, |c| c.guarded += 1);
        } else {
            self.add(agent, |c| c.unguarded += 1);
            return Watch::Unguarded;
        }
        otherwise
    }

    /// An older call can return after a rerun. Ignore its result for failure tracking.
    fn rerun(&mut self, cmd: &str) {
        let cmd = rerun_key(cmd);
        self.failed.remove(cmd.as_ref());
        for pending in self.codex_ran.pending_mut() {
            if pending
                .as_ref()
                .is_some_and(|(old, _)| rerun_key(old) == cmd)
            {
                *pending = None;
            }
        }
    }

    /// Reads a Codex call's commands, the results of its commands, or a reply.
    fn codex(&mut self, s: &Session, r: &Record<'_>) {
        if let Some(call) = codex_call(r) {
            for c in call.commands() {
                self.rerun(c.trim());
            }
            let watches: Vec<Watch> = if r.in_window {
                call.commands().map(|c| self.command(s.agent, c)).collect()
            } else {
                Vec::new()
            };
            let ran = r.in_window.then(|| {
                call.commands()
                    .zip(&watches)
                    .map(|(c, w)| Some((c.trim().to_owned(), *w != Watch::Nothing)))
                    .collect()
            });
            let runs = watches
                .iter()
                .any(|w| *w != Watch::Nothing)
                .then_some(watches);
            self.codex.call(r, &call, runs);
            self.codex_ran.call(r, &call, ran);
            return;
        }
        // Both must read every record, so `|`, not `||`.
        if self.codex.record(r) | self.codex_ran.record(r) {
            return;
        }
        if let Some(out) = codex_output(r) {
            for (watch, res) in self.codex.pair(&out) {
                self.judge(s.agent, watch, &res.output, res.exit_code == 0);
            }
            for (run, res) in self.codex_ran.pair(&out) {
                let Some((cmd, counted)) = run else {
                    continue;
                };
                self.note_result(
                    cmd,
                    res.exit_code == 0,
                    res.exit_code == 1,
                    &res.output,
                    counted,
                );
            }
        } else if self.awaiting_reply() {
            self.reply(&codex_reply(r));
        }
    }

    /// Judges the result of a command as `watch` says.
    fn judge(&mut self, agent: Agent, watch: Watch, text: &str, success: bool) {
        match watch {
            Watch::Unguarded => self.result(agent, text, success),
            Watch::Masked if success && shows_error(text) => {
                self.add(agent, |c| c.masked_error_shown += 1);
            }
            Watch::Masked | Watch::Nothing => {}
        }
    }

    fn result(&mut self, agent: Agent, text: &str, success: bool) {
        let failure = shows_failure(text);
        let pass = shows_pass(text);
        self.add(agent, |c| {
            c.results += 1;
            if success {
                c.reported_success += 1;
            }
            if failure {
                if success {
                    c.failure_shown_success_reported += 1;
                }
            } else if !pass {
                c.no_pass_or_fail_shown += 1;
            }
        });
    }
}

#[cfg(test)]
#[path = "pipes_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pipes_codex_tests.rs"]
mod codex_failure_tests;
