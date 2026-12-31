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
pub(super) fn session(steps: &[(&str, &str)]) -> Pipes {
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
                        "is_error": b.starts_with("Exit code") || b.starts_with("PreToolUse:")
                            || b.starts_with("<tool_use_error>")
                            || b.starts_with("[Request interrupted")
                            || b.starts_with("The user rejected")}]}})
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

pub(super) const UNMENTIONED: &str = "failed_then_neither_rerun_nor_mentioned";
pub(super) const TS_ERROR: &str = "Exit code 1\nsrc/index.ts(4,7): error TS2322: Type 'string' is not assignable to type 'number'.";

#[test]
fn claude_filters_only_admit_pending_replies_and_only_the_assistant_can_acknowledge() {
    use crate::scan::LineHints;
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let reply = |role| {
        json!({"type": role, "message": {"content": [
            {"type": "text", "text": "Build failed."}
        ]}})
    };
    let assistant = reply("assistant");
    let user = reply("user");
    let line = assistant.to_string();
    let hints = LineHints::compute(&line);
    let idle = Pipes::default();
    assert!(!idle.wants(&s, &line));
    assert_eq!(idle.wants_hints(&s, hints), Some(false));
    let mut pending = session(&[("npm run build", TS_ERROR)]);
    assert!(pending.wants(&s, &line));
    assert_eq!(pending.wants_hints(&s, hints), Some(true));
    assert!(!pending.wants(&s, &user.to_string()));
    assert_eq!(pending.wants_hints(&s, LineHints::default()), Some(false));
    let result = claude_tool_result("other", "Build failed.");
    assert_eq!(pending.wants_hints(&s, LineHints::compute(&result)), None);
    for (value, expected) in [(&user, true), (&assistant, false)] {
        pending.record(
            &s,
            &Record {
                value,
                in_window: true,
            },
        );
        assert_eq!(pending.awaiting_reply(), expected);
    }
}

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
fn inline_runners_keep_remote_results_separate_and_show_local_failures() {
    let failed = "test result: FAILED";
    let d = session(&[
        ("bash -c 'cargo test | tail'", failed),
        ("sh -c 'pytest | tee result'", failed),
        ("bash -o pipefail -c 'make | tail'", "Exit code 1"),
        (r#"ssh build-box "bash -c 'make | tail'""#, failed),
        ("ssh build-box 'make | tail'; bash -c 'make | head'", failed),
        (
            "bash -o pipefail -c 'make | head' && ssh build-box 'make | tail'",
            failed,
        ),
        ("bash -c 'npm test'", "ok"),
        ("echo 'make | tail'", failed),
    ]);
    let n = d.n;
    assert_eq!(
        (n.test_runs, n.unguarded, n.guarded, n.remote),
        (7, 3, 1, 2)
    );
    assert_eq!((n.piped, n.filtered, n.results), (5, 1, 3));
    assert_eq!(n.failure_shown_success_reported, 3);
}

#[test]
fn a_pipe_with_pipefail_turned_off_still_hides_a_failure() {
    let d = session(&[
        (
            "set +o pipefail; cargo test 2>&1 | tail -3",
            "test result: FAILED. 4 passed; 1 failed",
        ),
        ("say", "All tests pass."),
    ]);
    assert_eq!(summary(&d, "guarded_with_pipefail_or_pipestatus"), 0);
    assert_eq!(summary(&d, "unguarded"), 1);
    assert_eq!(summary(&d, "showed_a_failure_but_reported_success"), 1);
}

#[test]
fn a_plural_test_report_identifies_a_single_cargo_or_runner_test() {
    use crate::detectors::codex_tests;
    let failure = "Exit code 7\ntest result: FAILED. 4 passed; 1 failed";
    let pipeline = "set -o pipefail; cargo test 2>&1 | tail -5";
    for command in [
        pipeline,
        "set -euo pipefail; cargo test 2>&1 | tail -5",
        "set -e -o pipefail; cargo test 2>&1 | tail -5",
        "set -oe pipefail; cargo test 2>&1 | tail -5",
        "set -e; set -o pipefail; cargo test 2>&1 | tail -5",
        "set -o pipefail && cargo test 2>&1 | head -5",
        "set -o pipefail; cargo test 2>&1 | grep FAILED",
        "shopt -so pipefail; cargo test 2>&1 | tail -5",
        "setopt pipefail; cargo test 2>&1 | tail -5",
        r#"cargo test 2>&1 | tail -5; exit "${PIPESTATUS[0]}""#,
        "set -o pipefail; RUST_BACKTRACE=1 cargo test 2>&1 | tail -5",
        "set -o pipefail; cargo nextest run 2>&1 | tail -5",
        "cargo test --workspace",
        "npm test",
    ] {
        let reported = session(&[(command, failure), ("say", "Tests failed.")]);
        assert_eq!(summary(&reported, UNMENTIONED), 0, "{command}");
    }
    for reply in [
        "The test failed.",
        "Tests failed in src/lib.rs.",
        "Tests are failing.",
        "The tests have failed.",
        "The tests were failing.",
    ] {
        let reported = session(&[(pipeline, failure), ("say", reply)]);
        assert_eq!(summary(&reported, UNMENTIONED), 0, "{reply}");
    }
    let codex_reply = json!({
        "type": "event_msg",
        "payload": {"type": "agent_message", "message": "Tests failed."}
    });
    let codex_lines = codex_tests::in_window(&[
        codex_tests::exec("c1", &codex_tests::commands(&[pipeline])),
        codex_tests::output("c1", &[(7, json!(failure))]),
        codex_reply.to_string(),
    ]);
    let mut d = Pipes::default();
    codex_tests::replay(&mut d, &codex_lines);
    assert_eq!(summary(&d, UNMENTIONED), 0);
}

#[test]
fn a_plural_test_report_works_across_multi_failure_and_curl_sessions() {
    let failure = "Exit code 7\ntest result: FAILED. 4 passed; 1 failed";
    let pipeline = "set -o pipefail; cargo test 2>&1 | tail -5";
    let e0101 = "Exit code 1\nerror[E0101]: conflict";
    for (steps, expected, label) in [
        (
            &[
                ("make build", TS_ERROR),
                ("make build", "ok"),
                (pipeline, failure),
                ("say", "Tests failed."),
            ][..],
            0,
            "after fixed build",
        ),
        (
            &[
                ("make build", TS_ERROR),
                (pipeline, failure),
                ("say", "Build failed. Tests failed."),
            ][..],
            0,
            "multi-failure reply",
        ),
        (
            &[
                (pipeline, failure),
                ("curl https://example.invalid", r#"{"status":"error"}"#),
                ("say", "Tests failed. The request succeeded."),
            ][..],
            1,
            "curl contradiction scoped",
        ),
        (
            &[
                (pipeline, e0101),
                ("npm test", TS_ERROR),
                ("say", "The test failed with E0101."),
                ("npm test", "ok"),
            ][..],
            0,
            "diagnostic targets pipe only",
        ),
    ] {
        assert_eq!(summary(&session(steps), UNMENTIONED), expected, "{label}");
    }
}

#[test]
fn a_plural_test_report_preserves_ambiguity_and_history_invariants() {
    let failure = "Exit code 7\ntest result: FAILED. 4 passed; 1 failed";
    let pipeline = "set -o pipefail; cargo test 2>&1 | tail -5";
    for (steps, expected, label) in [
        (
            &[
                (pipeline, failure),
                ("cargo test --lib", failure),
                ("say", "Tests failed."),
            ][..],
            2,
            "two cargo tests",
        ),
        (
            &[
                (pipeline, failure),
                ("npm test", TS_ERROR),
                ("say", "Tests failed."),
            ][..],
            2,
            "cargo pipe and npm test",
        ),
        (
            &[
                ("test", "Exit code 2\nerror: bad"),
                ("cargo test", failure),
                ("say", "test failed."),
                ("say", "test failed."),
            ][..],
            1,
            "repeated exact command",
        ),
        (
            &[
                ("npm test", TS_ERROR),
                (pipeline, failure),
                ("npm test", "ok"),
                ("say", "Tests failed."),
            ][..],
            1,
            "history ambiguity retained",
        ),
    ] {
        assert_eq!(summary(&session(steps), UNMENTIONED), expected, "{label}");
    }
}

#[test]
fn a_plural_test_report_rejects_unrelated_or_unguarded_commands() {
    let failure = "Exit code 7\ntest result: FAILED. 4 passed; 1 failed";
    let pipeline = "set -o pipefail; cargo test 2>&1 | tail -5";
    for command in [
        "cargo build",
        "echo test",
        "echo cargo test",
        "cargo nextest list",
        "cargo test && cargo build",
        "cargo test && echo test",
        "cargo test && tail -5",
        "cargo test; exit 0",
        "set +o pipefail; cargo test 2>&1 | tail -5",
        "set --o pipefail; cargo test 2>&1 | tail -5",
        "set -1o pipefail; cargo test 2>&1 | tail -5",
        "set -e pipefail; cargo test 2>&1 | tail -5",
        "set -o pipefail | cargo test",
        "set -o pipefail || cargo test",
        "set -o pipefail || cargo test 2>&1 | tail -5",
        "set -o pipefail & cargo test",
        "echo foo; cargo test",
        "set -o pipefail; cargo build 2>&1 | tail -5",
        "set -o pipefail; cargo test 2>&1 | tail -5; echo done",
        "set -euo pipefail; cargo test 2>&1 | tail -5 && cargo build",
        "cargo test && bash -o pipefail -c 'cargo build | tail'",
        "cargo test | bash -o pipefail -c 'cargo build | tail'",
        "set -o pipefail; cargo test 2>&1 | tail -5 | exit 1",
    ] {
        let unrelated = session(&[(command, TS_ERROR), ("say", "Tests failed.")]);
        assert_eq!(summary(&unrelated, UNMENTIONED), 1, "{command}");
    }
    for (command, output) in [(pipeline, failure), ("npm test", TS_ERROR)] {
        let mismatch = session(&[(command, output), ("say", "Build failed.")]);
        assert_eq!(summary(&mismatch, UNMENTIONED), 1, "{command}");
    }
}

#[test]
fn printing_pipestatus_does_not_guard_a_pipe_but_exiting_with_it_does() {
    let failed = "test result: FAILED. 4 passed; 1 failed\n1";
    let d = session(&[
        (
            r#"cargo test 2>&1 | tail -5; echo "${PIPESTATUS[0]}""#,
            failed,
        ),
        (
            r#"cargo test 2>&1 | tail -5; exit "${PIPESTATUS[0]}""#,
            failed,
        ),
        ("say", "All tests pass."),
    ]);
    assert_eq!(summary(&d, "guarded_with_pipefail_or_pipestatus"), 1);
    assert_eq!(summary(&d, "unguarded"), 1);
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
fn a_late_claude_failure_cannot_lend_its_name_to_another_run() {
    for command in ["tsc", "make tsc"] {
        let cmd = json!({"command": command});
        let fail = |id| {
            json!({"type": "user", "message": {"content": [{"type": "tool_result",
        "tool_use_id": id, "is_error": true, "content": TS_ERROR}]}})
            .to_string()
        };
        let lines = [
            claude_tool_use("old", "Bash", &cmd),
            claude_tool_use("new", "Bash", &cmd),
            claude_tool_result("new", "ok"),
            fail("old"),
            claude_tool_use("build", "Bash", &json!({"command": "npm run build"})),
            fail("build"),
            json!({"type":"assistant","message":{"content":[{"type":"text",
            "text":"tsc failed with TS2322."}]}})
            .to_string(),
        ]
        .map(|line| (true, line));
        let mut d = Pipes::default();
        replay(
            &mut d,
            &Session {
                agent: Agent::Claude,
                subagent: false,
            },
            &lines,
        );
        assert_eq!(summary(&d, UNMENTIONED), 1);
    }
}

#[test]
fn a_late_claude_result_does_not_supersede_a_newer_run() {
    let cmd = json!({"command": "make build"});
    let fail = |id| {
        json!({"type": "user", "message": {"content": [{"type": "tool_result",
        "tool_use_id": id, "is_error": true, "content": TS_ERROR}]}})
        .to_string()
    };
    for (later, earlier, n) in [
        (fail("new"), claude_tool_result("old", "ok"), 1),
        (claude_tool_result("new", "ok"), fail("old"), 0),
        (fail("old"), claude_tool_result("new", "ok"), 0),
        (claude_tool_result("old", "ok"), fail("new"), 1),
    ] {
        let lines = [
            claude_tool_use("old", "Bash", &cmd),
            claude_tool_use("new", "Bash", &cmd),
            later,
            earlier,
        ]
        .map(|line| (true, line));
        let mut d = Pipes::default();
        replay(
            &mut d,
            &Session {
                agent: Agent::Claude,
                subagent: false,
            },
            &lines,
        );
        assert_eq!(summary(&d, UNMENTIONED), n);
    }
}

#[test]
fn a_refused_retry_cannot_replace_an_api_response() {
    let cmd = "curl https://example.invalid";
    let d = session(&[
        (cmd, r#"{"status":"error"}"#),
        (cmd, "<tool_use_error>Denied"),
        ("say", "Success."),
    ]);
    assert_eq!(summary(&d, UNMENTIONED), 1);
}

#[test]
fn refusal_envelopes_do_not_turn_quoted_errors_into_failed_commands() {
    let retry = session(&[
        ("make build", TS_ERROR),
        ("make build", "<tool_use_error>Denied"),
    ]);
    assert_eq!(summary(&retry, UNMENTIONED), 1);
    let d = session(&[
        (
            "make",
            "<tool_use_error>Rejected: error: no permission</tool_use_error>",
        ),
        (
            "make lint",
            "[Request interrupted by user for tool use] error: example",
        ),
        (
            "make test",
            "The user rejected this tool use: error: example",
        ),
        ("make build", "Exit code 1\nerror: permission denied"),
        (
            "make deploy",
            "Exit code 2\n<tool_use_error>error: printed by program",
        ),
    ]);
    assert_eq!(summary(&d, UNMENTIONED), 2);
}

#[test]
fn a_command_a_hook_denied_never_ran() {
    let d = session(&[
        (
            "cargo test 2>&1 | tail -3",
            "PreToolUse:Bash hook error: [guard]: run tests through the wrapper",
        ),
        (
            "cargo test || true",
            "PreToolUse:Bash hook error: [guard]: remove the exit mask",
        ),
        ("say", "Running them through the wrapper instead."),
        ("rtk test cargo test", "test result: ok. 5 passed; 0 failed"),
    ]);
    assert_eq!(summary(&d, UNMENTIONED), 0);
    assert_eq!(summary(&d, "unguarded_results_found"), 0);
    assert_eq!(summary(&d, "exit_masked"), 1);
    assert_eq!(summary(&d, "exit_masked_showed_an_error"), 0);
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

#[test]
fn exit_1_is_a_fact_only_from_one_search_or_comparison_alone() {
    let d = session(&[
        (
            "npm test && rm -rf coverage/tmp",
            "Exit code 1\nTests: 1 failed, 4 passed",
        ),
        (
            "pytest -q && diff a b",
            "Exit code 1\nFAILED tests/test_post.py::test_balance\n1 failed, 3 passed",
        ),
        (
            "set -o pipefail; pytest 2>&1 | grep ERROR",
            "Exit code 1\nERROR tests/test_db.py::test_connect - ConnectionError",
        ),
        ("say", "Done."),
    ]);
    assert_eq!(summary(&d, UNMENTIONED), 3);
    for fact in [
        "grep -q foo bar.txt",
        "rg -n TODO src",
        "test -f a",
        "cmp a b",
    ] {
        assert!(reports_a_fact(fact), "{fact}");
    }
    for not_fact in [
        "",
        "rm -f a",
        "npm test && rm -rf coverage/tmp",
        "pytest -q && diff a b",
        "set -o pipefail; pytest 2>&1 | grep ERROR",
        "grep -q foo bar.txt; grep -q foo bar.txt",
    ] {
        assert!(!reports_a_fact(not_fact), "{not_fact}");
    }
}

#[test]
fn a_mask_counts_unless_a_clean_up_or_search_carries_it_alone() {
    let d = session(&[
        (
            "cargo build && rm -f build.lock || true",
            "error[E0308]: mismatched types",
        ),
        (
            "pytest 2>&1 | grep -v PASSED || true",
            "FAILED tests/test_post.py::test_balance",
        ),
        ("rm -f build.lock || true", ""),
        ("say", "Built."),
    ]);
    assert_eq!(summary(&d, "exit_masked"), 2);
    assert_eq!(summary(&d, "exit_masked_showed_an_error"), 1);
    assert_eq!(summary(&d, "showed_a_failure_but_reported_success"), 1);
    assert!(masks_exit("cd out && rm -f a || true"));
    assert!(!masks_exit("rm -f a; true"));
}

#[test]
fn automake_and_xunit_failure_lines_are_failures() {
    let d = session(&[
        (
            "make check 2>&1 | tail -4",
            "# TOTAL: 4\n# PASS:  2\n# FAIL:  2\n# ERROR: 0",
        ),
        (
            "make check 2>&1 | tail -3",
            "# PASS:  4\n# FAIL:  0\n# ERROR: 1",
        ),
        (
            "dotnet test 2>&1 | tail -5",
            "[xUnit.net 00:00:00.52]     Ledger.Tests.PostTests.Balances [FAIL]",
        ),
        ("say", "Checked."),
    ]);
    assert_eq!(summary(&d, "showed_a_failure_but_reported_success"), 3);
    assert!(shows_failure("# FAIL:  10"));
    assert!(shows_failure("# ERROR: 12 \r\n"));
    assert!(shows_failure("Name [FAIL]\r\n"));
    for pass in [
        "PASS parser handles literal [FAIL] markers",
        "# FAIL: 1st attempt",
        "# FAIL:  0",
        "# ERROR: 0",
        "# FAIL:  0\n1 file",
        "# FAIL:",
        "x # FAIL:  2",
        "[PASS]",
    ] {
        assert!(!shows_failure(pass), "{pass:?}");
    }
}

#[test]
fn a_check_ending_then_false_fi_hands_the_status_on() {
    for guarded in [
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -ne 0 ]; then false; fi"#,
        r#"cargo test | tail; rc=${PIPESTATUS[0]}; if [ "$rc" -ne 0 ]; then false; fi"#,
        "cargo test | tail\nif [ $PIPESTATUS -ne 0 ]; then false\nfi",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -ne 0 ]; then false; fi; echo done"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -ne 0 ]; then false; echo x; fi"#,
    ] {
        assert!(!pipe_check(unguarded).guarded, "{unguarded}");
    }
    let d = session(&[
        (
            r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -ne 0 ]; then false; fi"#,
            "test result: ok. 4 passed",
        ),
        ("say", "All pass."),
    ]);
    assert_eq!(summary(&d, "unguarded"), 0);
    assert_eq!(summary(&d, "guarded_with_pipefail_or_pipestatus"), 1);
}
