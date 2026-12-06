//! Test runs whose exit status a pipe into `tail` or `head` hides (Claude and OpenCode
//! Bash, Codex commands, pi bash and powershell calls, and Gemini CLI and Qwen Code
//! `run_shell_command` calls).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{
    ClaudeCalls, CodexCalls, codex_call, codex_call_line, codex_output, input_str, name_of,
    text_of, tool_results, tool_uses,
};
use crate::report::{Opts, Section, Table};
use crate::scan::{Agent, Detector, Record, Session};
use crate::shell::{pipe_check, shows_failure, shows_pass};

#[derive(Default, Debug, Clone, Copy)]
struct Counts {
    test_runs: u64,
    piped: u64,
    remote: u64,
    guarded: u64,
    unguarded: u64,
    results: u64,
    reported_success: u64,
    failure_shown_success_reported: u64,
    no_pass_or_fail_shown: u64,
}

impl Counts {
    fn fields(&self) -> [(&'static str, u64); 9] {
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
        ]
    }
}

/// Counts of test runs piped into `tail` or `head`.
#[derive(Default)]
pub struct Pipes {
    /// Unguarded Claude runs whose result has not been read yet, by `tool_use` id.
    claude: ClaudeCalls<()>,
    /// Codex `exec` calls with an unguarded test run whose output has not been read,
    /// with whether each command is one.
    codex: CodexCalls<bool>,
    n: Counts,
    by_agent: BTreeMap<Agent, Counts>,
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
            | Agent::Otlp => line.contains("\"tool_use\"") || self.claude.wants(line),
            Agent::Codex => codex_call_line(line) || self.codex.wants(line),
        }
    }

    fn scans_whole_file(&self) -> bool {
        true
    }

    fn prefilter(&self) -> Option<crate::scan::Prefilter> {
        Some(crate::scan::Prefilter::Superset(super::tool_prefilter))
    }

    fn begin(&mut self, _s: &Session) {
        self.claude.clear();
    }

    fn end(&mut self, _s: &Session) {
        self.codex.end();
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
                for b in tool_uses(r) {
                    let id = b.get("id").and_then(Value::as_str);
                    let fresh = self.claude.note(id);
                    if name_of(b) == "Bash"
                        && r.in_window
                        && self.command(s.agent, input_str(b, "command").unwrap_or(""))
                        && fresh
                        && let Some(id) = id
                    {
                        self.claude.wait(id, ());
                    }
                }
                for b in tool_results(r) {
                    let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                    if self.claude.take(id).is_some() {
                        let text = text_of(b.get("content").unwrap_or(&Value::Null));
                        let success = b.get("is_error").and_then(Value::as_bool) != Some(true);
                        self.result(s.agent, &text, success);
                    }
                }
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
            title: "test runs piped into tail or head (Claude, OpenCode and Cline Bash, Codex commands, pi bash and powershell, Gemini and Qwen shell)",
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
                "An unguarded pipe reports tail's or head's exit status, not the test runner's."
                    .to_owned(),
                "Fix: set -o pipefail before the pipe, or keep the runner's own exit status."
                    .to_owned(),
                "A Codex command's result is the CommandExecution record Codex wrote as it ended, tied to the command by its text; a command no record ties takes the result its exec cell printed in its place only when the cell printed one result per command and has one command, Codex wrote no such record whilst the cell ran, or it is the one command left untied and each tied command's result is printed whole in its own place. Codex outputs not paired counts the calls with an unguarded test run whose results could not all be paired: a function_call, whose output is not read, or an exec cell that had no call id, whose call id another exec cell in the session had, whose output never came or with a command neither tied nor paired. Codex may run PowerShell, where pipefail does not apply; a failure shown whilst the exit code was 0 is hidden there too."
                    .to_owned(),
            ],
        }
    }
}

impl Pipes {
    /// Adds to the totals and to `agent`'s row.
    fn add(&mut self, agent: Agent, f: impl Fn(&mut Counts)) {
        f(&mut self.n);
        f(self.by_agent.entry(agent).or_default());
    }

    /// Judges one command and says whether it is an unguarded test run.
    fn command(&mut self, agent: Agent, cmd: &str) -> bool {
        let check = pipe_check(cmd);
        if !check.runner {
            return false;
        }
        self.add(agent, |c| c.test_runs += 1);
        if !check.piped {
            return false;
        }
        self.add(agent, |c| c.piped += 1);
        if check.remote {
            self.add(agent, |c| c.remote += 1);
        } else if check.guarded {
            self.add(agent, |c| c.guarded += 1);
        } else {
            self.add(agent, |c| c.unguarded += 1);
            return true;
        }
        false
    }

    /// Reads a Codex call's commands, or the results of its unguarded test runs.
    fn codex(&mut self, s: &Session, r: &Record<'_>) {
        if let Some(call) = codex_call(r) {
            let unguarded: Vec<bool> = if r.in_window {
                call.commands().map(|c| self.command(s.agent, c)).collect()
            } else {
                Vec::new()
            };
            let runs = unguarded.contains(&true).then_some(unguarded);
            self.codex.call(r, &call, runs);
        } else if !self.codex.record(r)
            && let Some(out) = codex_output(r)
        {
            for (unguarded, res) in self.codex.pair(&out) {
                if unguarded {
                    self.result(s.agent, &res.output, res.exit_code == 0);
                }
            }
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
    /// failing when its output starts `Exit code`.
    fn session(steps: &[(&str, &str)]) -> Pipes {
        let lines: Vec<(bool, String)> = steps
            .iter()
            .enumerate()
            .flat_map(|(i, (a, b))| {
                let id = format!("t{i}");
                match *a {
                    "say" => vec![
                        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": b}]}})
                            .to_string(),
                    ],
                    "edit" => vec![claude_tool_use(&id, "Edit", &json!({"file_path": b}))],
                    cmd => vec![
                        claude_tool_use(&id, "Bash", &json!({"command": cmd})),
                        json!({"type": "user", "message": {"content": [{"type": "tool_result",
                            "tool_use_id": id, "content": b, "is_error": b.starts_with("Exit code")}]}})
                        .to_string(),
                    ],
                }
            })
            .map(|l| (true, l))
            .collect();
        let s = Session {
            agent: Agent::Claude,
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
            ("rm -f build.lock; true", ""),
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
}
