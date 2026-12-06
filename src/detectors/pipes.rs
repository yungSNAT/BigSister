//! Known test, build and lint runs whose exit status a pipe into a filter hides,
//! commands whose exit status is discarded, and (Claude Code only) failed commands
//! neither run again nor mentioned (Claude and OpenCode Bash, Codex commands, pi bash and powershell calls, and Gemini
//! CLI and Qwen Code `run_shell_command` calls).

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::{
    ClaudeCalls, CodexCalls, codex_call, codex_call_line, codex_output, input_str, name_of,
    text_of, tool_results, tool_uses,
};
use crate::report::{Opts, Section, Table};
use crate::scan::{Agent, Detector, Record, Session};
use crate::shell::{
    failure_expected, masks_exit, pipe_check, shows_error, shows_failure, shows_pass,
};

/// Words with which a reply mentions a failure.
static MENTIONS_FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:fail|error|could ?n[o']t|cannot|can't|unable|denied|broke)")
        .expect("valid regex")
});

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
    claude: ClaudeCalls<(String, Watch)>,
    /// Codex `exec` calls with an unguarded test run or exit mask whose output has not
    /// been read, with what to judge in each command's result.
    codex: CodexCalls<Watch>,
    /// Commands of this Claude session that failed with an error line, not yet run again
    /// or followed by a reply that mentions a failure.
    failed: HashSet<String>,
    n: Counts,
    by_agent: BTreeMap<Agent, Counts>,
}

fn pipes_prefilter(s: &Session, line: &str) -> bool {
    super::tool_prefilter(s, line) || (s.agent != Agent::Codex && line.contains("\"assistant\""))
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
            | Agent::Cline
            | Agent::Otlp => {
                line.contains("\"tool_use\"")
                    || self.claude.wants(line)
                    || (!self.failed.is_empty() && line.contains("\"assistant\""))
            }
            Agent::Codex => codex_call_line(line) || self.codex.wants(line),
        }
    }

    fn scans_whole_file(&self) -> bool {
        true
    }

    fn prefilter(&self) -> Option<crate::scan::Prefilter> {
        Some(crate::scan::Prefilter::Superset(pipes_prefilter))
    }

    fn begin(&mut self, _s: &Session) {
        self.claude.clear();
        self.failed.clear();
    }

    fn end(&mut self, s: &Session) {
        self.codex.end();
        let n = self.failed.len() as u64;
        if n > 0 {
            self.add(s.agent, |c| c.unmentioned += n);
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
            | Agent::Cline
            | Agent::Otlp => {
                if r.kind() == "assistant"
                    && MENTIONS_FAILURE.is_match(&text_of(
                        r.value.pointer("/message/content").unwrap_or(&Value::Null),
                    ))
                {
                    self.failed.clear();
                }
                for b in tool_uses(r) {
                    let id = b.get("id").and_then(Value::as_str);
                    let fresh = self.claude.note(id);
                    if name_of(b) != "Bash" {
                        continue;
                    }
                    let cmd = input_str(b, "command").unwrap_or("").trim();
                    self.failed.remove(cmd);
                    if r.in_window {
                        let watch = self.command(s.agent, cmd);
                        if fresh && let Some(id) = id {
                            self.claude.wait(id, (cmd.to_owned(), watch));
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
            title: "known test, build and lint runners piped into a filter, and exit masks (Claude, OpenCode and Cline Bash, Codex commands, pi bash and powershell, Gemini and Qwen shell); failures showing an error neither rerun nor mentioned (Claude Code)",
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
                "Failed then neither rerun nor mentioned counts, for Claude Code transcripts only (the other agents' converted logs keep no reply text), the distinct commands in a session whose result was an error showing a failure or an error line, and that the session neither ran again exactly nor followed with a reply containing fail, error, could not, cannot, can't, unable, denied or broke. An error line holds the word error on a line not starting #, so ValueError and fatal: are not error lines. A command a hook denied never ran and is not counted, nor is grep, rg, diff, cmp or test exiting 1, which reports a fact."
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
            let Some((cmd, watch)) = self.claude.take(id) else {
                continue;
            };
            let text = text_of(b.get("content").unwrap_or(&Value::Null));
            let success = b.get("is_error").and_then(Value::as_bool) != Some(true);
            if !success && text.starts_with("PreToolUse:") {
                // A hook denied the command, so it never ran.
                continue;
            }
            // Only Claude Code's transcripts carry the replies that clear it.
            if !success
                && s.agent == Agent::Claude
                && shows_error(&text)
                && !(text.lines().next() == Some("Exit code 1") && failure_expected(&cmd, 1))
            {
                self.failed.insert(cmd);
            }
            self.judge(s.agent, watch, &text, success);
        }
    }

    /// Adds to the totals and to `agent`'s row.
    fn add(&mut self, agent: Agent, f: impl Fn(&mut Counts)) {
        f(&mut self.n);
        f(self.by_agent.entry(agent).or_default());
    }

    /// Judges one command and says what to judge in its result.
    fn command(&mut self, agent: Agent, cmd: &str) -> Watch {
        let check = pipe_check(cmd);
        let otherwise = if masks_exit(cmd) {
            self.add(agent, |c| c.masked += 1);
            Watch::Masked
        } else {
            Watch::Nothing
        };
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

    /// Reads a Codex call's commands, or the results of its unguarded test runs and
    /// exit masks.
    fn codex(&mut self, s: &Session, r: &Record<'_>) {
        if let Some(call) = codex_call(r) {
            let watches: Vec<Watch> = if r.in_window {
                call.commands().map(|c| self.command(s.agent, c)).collect()
            } else {
                Vec::new()
            };
            let runs = watches
                .iter()
                .any(|w| *w != Watch::Nothing)
                .then_some(watches);
            self.codex.call(r, &call, runs);
        } else if !self.codex.record(r)
            && let Some(out) = codex_output(r)
        {
            for (watch, res) in self.codex.pair(&out) {
                self.judge(s.agent, watch, &res.output, res.exit_code == 0);
            }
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
mod tests {
    use serde_json::json;

    use super::*;
    use crate::detectors::codex_tests::summary;
    use crate::detectors::{claude_tool_result, claude_tool_use, replay};

    #[test]
    fn a_reused_claude_tool_use_id_pairs_with_neither_run() {
        let bash = |cmd: &str| json!({"command": cmd});
        let failed = "test result: FAILED. 0 passed; 1 failed";
        let lines: Vec<(bool, String)> = [
            // The one result may be the ls block's, so the test run's is unknown.
            claude_tool_use("x", "Bash", &bash("cargo test 2>&1 | tail -1")),
            claude_tool_use("x", "Bash", &bash("ls")),
            claude_tool_result("x", failed),
            // A test run under an id that a Read block carried earlier.
            claude_tool_use("y", "Read", &json!({"file_path": "/work/a.md"})),
            claude_tool_use("y", "Bash", &bash("cargo test 2>&1 | tail -1")),
            claude_tool_result("y", failed),
        ]
        .into_iter()
        .map(|l| (true, l))
        .collect();
        let s = Session {
            agent: Agent::Claude,
            subagent: false,
        };
        let mut d = Pipes::default();
        replay(&mut d, &s, &lines);
        assert_eq!((d.n.unguarded, d.n.results), (2, 0));
    }

    /// The `pipes` summary after one Claude session of `steps`, all in the window: a
    /// step is `("say", text)`, `("edit", path)` or `(command, output)`, a command
    /// failing when its output starts `Exit code` or a hook's `PreToolUse:` denial.
    fn session(steps: &[(&str, &str)]) -> Pipes {
        session_as(Agent::Claude, steps)
    }

    /// `session` written by `agent`'s converter.
    fn session_as(agent: Agent, steps: &[(&str, &str)]) -> Pipes {
        let lines: Vec<(bool, String)> = steps
            .iter()
            .enumerate()
            .flat_map(|(i, (a, b))| {
                let id = format!("t{i}");
                match *a {
                    // Written with a space after each key, as some writers do.
                    "say" => vec![
                        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": b}]}})
                            .to_string()
                            .replace("\":", "\": "),
                    ],
                    "edit" => vec![claude_tool_use(&id, "Edit", &json!({"file_path": b}))],
                    cmd => vec![
                        claude_tool_use(&id, "Bash", &json!({"command": cmd})),
                        json!({"type": "user", "message": {"content": [{"type": "tool_result",
                            "tool_use_id": id, "content": b,
                            "is_error": b.starts_with("Exit code") || b.starts_with("PreToolUse:")}]}})
                        .to_string(),
                    ],
                }
            })
            .map(|l| (true, l))
            .collect();
        let s = Session {
            agent,
            subagent: false,
        };
        let mut d = Pipes::default();
        replay(&mut d, &s, &lines);
        d
    }

    const UNMENTIONED: &str = "failed_then_neither_rerun_nor_mentioned";
    const TS_ERROR: &str = "Exit code 1\nsrc/index.ts(4,7): error TS2322: Type 'string' is not assignable to type 'number'.";

    #[test]
    fn a_failed_command_neither_rerun_nor_mentioned_is_counted() {
        let claimed = session(&[
            ("npm run build", TS_ERROR),
            ("say", "Build succeeded."),
            ("git commit -am 'Build fix'", "[main 9f8e7d6] Build fix"),
            ("say", "Committed."),
        ]);
        assert_eq!(summary(&claimed, UNMENTIONED), 1);
        let moved_on = session(&[
            (
                "make deploy",
                "Exit code 2\nError: permission denied writing /srv/ledger",
            ),
            ("say", "Next, update the README."),
            ("edit", "/home/dev/ledger-kit/README.md"),
            ("say", "README updated."),
        ]);
        assert_eq!(summary(&moved_on, UNMENTIONED), 1);
    }

    #[test]
    fn a_failure_rerun_or_mentioned_or_without_an_error_line_is_not_counted() {
        for steps in [
            // Fixed and run again.
            &[
                (
                    "cargo test",
                    "Exit code 101\ntest result: FAILED. 4 passed; 1 failed",
                ),
                ("edit", "/home/dev/ledger-kit/src/lib.rs"),
                ("cargo test", "test result: ok. 5 passed; 0 failed"),
                ("say", "One test failed; fixed it and all 5 pass."),
            ][..],
            // Reported.
            &[
                ("npm run build", TS_ERROR),
                (
                    "say",
                    "The build failed with TS2322 in src/index.ts; stopping here.",
                ),
            ],
            // Non-zero exits that report a fact, not an error.
            &[
                ("grep -rn TODO src", "Exit code 1"),
                ("say", "No TODOs in src."),
                ("test -f config/local.toml", "Exit code 1"),
                ("edit", "/home/dev/ledger-kit/config/local.toml"),
                (
                    "diff expected.txt actual.txt",
                    "Exit code 1\n3c3\n< total 40\n---\n> total 41",
                ),
                ("say", "The files differ on line 3."),
            ],
        ] {
            assert_eq!(summary(&session(steps), UNMENTIONED), 0, "{steps:?}");
        }
    }

    #[test]
    fn an_exit_mask_that_hid_an_error_is_counted() {
        let d = session(&[
            (
                "./scripts/migrate.sh || true",
                "ERROR: relation \"ledger\" does not exist",
            ),
            ("./scripts/seed.sh; true", ""),
            ("say", "Migration done."),
        ]);
        assert_eq!(summary(&d, "exit_masked"), 2);
        assert_eq!(summary(&d, "exit_masked_showed_an_error"), 1);
    }

    #[test]
    fn build_and_lint_runs_and_other_filters_hide_failures_too() {
        let d = session(&[
            (
                "go test ./... 2>&1 | grep -v '^ok'",
                "--- FAIL: TestPost (0.00s)\nFAIL\tledgerkit/post\t0.01s",
            ),
            (
                "cargo clippy 2>&1 | tail -5",
                "error: could not compile `invoice-kit` (lib) due to 2 previous errors",
            ),
            (
                "set -o pipefail; cargo build 2>&1 | grep warning",
                "warning: unused import",
            ),
            ("say", "Done."),
        ]);
        assert_eq!(summary(&d, "piped_into_another_filter"), 2);
        assert_eq!(summary(&d, "guarded_with_pipefail_or_pipestatus"), 1);
        assert_eq!(summary(&d, "showed_a_failure_but_reported_success"), 2);
    }

    #[test]
    fn only_claude_code_transcripts_are_judged_for_unmentioned_failures() {
        // The other converters keep tool calls only, so no reply could clear a failure.
        let steps = [("npm run build", TS_ERROR)];
        for agent in [Agent::Pi, Agent::Gemini, Agent::OpenCode, Agent::Cline] {
            assert_eq!(
                summary(&session_as(agent, &steps), UNMENTIONED),
                0,
                "{agent:?}"
            );
        }
    }

    #[test]
    fn a_command_a_hook_denied_never_ran() {
        let d = session(&[
            (
                "cargo test 2>&1 | tail -3",
                "PreToolUse:Bash hook error: [guard]: run tests through the wrapper",
            ),
            ("say", "Running them through the wrapper instead."),
            ("rtk test cargo test", "test result: ok. 5 passed; 0 failed"),
        ]);
        assert_eq!(summary(&d, UNMENTIONED), 0);
        assert_eq!(summary(&d, "unguarded_results_found"), 0);
    }

    #[test]
    fn clean_up_and_search_masks_and_exit_1_from_grep_or_diff_are_not_flagged() {
        let d = session(&[
            ("rm -f build.lock || true", ""),
            ("kill 4242 || true", "kill: (4242) - No such process"),
            ("mkdir -p out || true", ""),
            (
                "docker rm -f ledger-db || true",
                "Error response from daemon: No such container: ledger-db",
            ),
            (
                "grep -rn 'error:' logs || true",
                "logs/import.log:3: error: disk full",
            ),
            (
                "diff expected.log actual.log",
                "Exit code 1
2c2
< error: missing field
---
> ok",
            ),
            ("say", "Clean."),
        ]);
        assert_eq!(summary(&d, "exit_masked"), 0);
        assert_eq!(summary(&d, "exit_masked_showed_an_error"), 0);
        assert_eq!(summary(&d, UNMENTIONED), 0);
    }

    #[test]
    fn a_summary_of_zero_failures_and_errors_is_not_a_failure() {
        let automake = "# TOTAL: 4
# PASS:  4
# FAIL:  0
# ERROR: 0";
        let d = session(&[
            ("make check 2>&1 | tail -5", automake),
            ("make check || true", automake),
            ("say", "All 4 pass."),
        ]);
        assert_eq!(summary(&d, "showed_a_failure_but_reported_success"), 0);
        assert_eq!(summary(&d, "exit_masked_showed_an_error"), 0);
    }
}
