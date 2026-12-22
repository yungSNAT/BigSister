//! Codex failures neither run again nor mentioned, judged as Claude Code's are.

use serde_json::json;

use super::tests::{TS_ERROR, UNMENTIONED, session};
use super::*;
use crate::detectors::codex_tests::{
    commands, exec, function_call, in_window, output, replay, summary,
};

const CODEX: Session = Session {
    agent: Agent::Codex,
    subagent: false,
};

/// A Codex reply as an `agent_message` event.
fn say(text: &str) -> String {
    json!({"type": "event_msg", "payload": {"type": "agent_message", "message": text}}).to_string()
}

/// A Codex reply as an assistant `message` item.
fn say_item(text: &str) -> String {
    json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": text}]}})
    .to_string()
}

/// An `exec` cell `id` running `cmd` alone, and its output: exit `code` with `out`.
fn run(id: &str, cmd: &str, code: i64, out: &str) -> [String; 2] {
    [
        exec(id, &commands(&[cmd])),
        output(id, &[(code, json!(out))]),
    ]
}

/// The `pipes` detector after one Codex session of `lines`, each with whether it is
/// in the window.
fn codex(lines: &[(bool, String)]) -> Pipes {
    let mut d = Pipes::default();
    replay(&mut d, lines);
    d
}

/// The Codex session that `session` steps describe: a reply for `("say", text)`,
/// nothing for `("edit", path)`, and otherwise an `exec` cell running the command,
/// exiting with the code after a leading `Exit code ` line, or 0.
fn codex_session(steps: &[(&str, &str)]) -> Pipes {
    let lines: Vec<String> = steps
        .iter()
        .enumerate()
        .flat_map(|(i, (a, b))| match *a {
            "say" => vec![say(b)],
            "edit" => Vec::new(),
            cmd => {
                let failed = b.strip_prefix("Exit code ").and_then(|rest| {
                    let (code, out) = rest.split_once('\n').unwrap_or((rest, ""));
                    Some((code.parse().ok()?, out))
                });
                let (code, out) = failed.unwrap_or((0, b));
                run(&format!("c{i}"), cmd, code, out).to_vec()
            }
        })
        .collect();
    codex(&in_window(&lines))
}

/// Counts of failures unmentioned in the Claude and the Codex session of `steps`.
fn both(steps: &[(&str, &str)]) -> (serde_json::Value, serde_json::Value) {
    (
        summary(&session(steps), UNMENTIONED),
        summary(&codex_session(steps), UNMENTIONED),
    )
}

#[test]
fn a_late_result_cannot_override_a_rerun() {
    for (first, last, count) in [(0, 101, 1), (101, 0, 0)] {
        let [a, old] = run("a", "cargo test", first, TS_ERROR);
        let [b, new] = run("b", "cargo test", last, TS_ERROR);
        let d = codex(&in_window(&[a, b, new, old]));
        assert_eq!(summary(&d, UNMENTIONED), count);
    }
}

#[test]
fn a_rerun_in_the_same_cell_leaves_only_its_last_failure() {
    let cell = exec("r", &commands(&["cargo test", "cargo test"]));
    let failed = (101, json!("error[E0308]: mismatched types"));
    let passed = (0, json!("test result: ok"));
    for (results, count) in [([failed.clone(), passed.clone()], 0), ([passed, failed], 1)] {
        let d = codex(&in_window(&[cell.clone(), output("r", &results)]));
        assert_eq!(summary(&d, UNMENTIONED), json!(count));
        assert_eq!(d.gate_findings(), Some(count));
    }
}

#[test]
fn a_failed_pipe_counts_once_and_a_failed_chain_is_not_a_search() {
    for cmd in [
        "cargo test | tail",
        "cargo test && grep OK out",
        "cargo test || true",
    ] {
        let d = codex(&in_window(&run("a", cmd, 1, "error: build failed")));
        assert_eq!(summary(&d, UNMENTIONED), json!(1), "{cmd}");
        assert_eq!(d.gate_findings(), Some(1), "{cmd}");
    }
}

#[test]
fn replies_account_for_the_failure_they_describe() {
    let build = ("make build", TS_ERROR);
    let deploy = ("make deploy", TS_ERROR);
    let repeated = ("say", "make build failed with TS2322.");
    assert_eq!(
        both(&[build, deploy, repeated, repeated]),
        (json!(1), json!(1))
    );
    let contrast = [
        build,
        deploy,
        ("say", "Build succeeded but deploy failed."),
        ("make deploy", "ok"),
    ];
    assert_eq!(both(&contrast), (json!(1), json!(1)));
    let joined = [
        build,
        deploy,
        ("say", "Build succeeded and deploy failed."),
        ("make deploy", "ok"),
    ];
    assert_eq!(both(&joined), (json!(1), json!(1)));
    let prefix = [
        ("make", TS_ERROR),
        deploy,
        ("say", "make deploy failed."),
        ("make deploy", "ok"),
    ];
    assert_eq!(both(&prefix), (json!(1), json!(1)));
}

#[test]
fn dotted_and_numbered_targets_remain_distinct() {
    let dotted = [
        ("make test", TS_ERROR),
        ("make app.test", TS_ERROR),
        ("say", "make app.test failed."),
        ("make app.test", "ok"),
    ];
    assert_eq!(both(&dotted), (json!(1), json!(1)));
    let numbered = [
        ("make build", TS_ERROR),
        ("make api2", TS_ERROR),
        ("say", "Build timed out and api2 was denied."),
    ];
    assert_eq!(both(&numbered), (json!(0), json!(0)));
    let mixed = [
        ("make build", "Exit code 1\nerror[E0308]: mismatched types"),
        ("make api2", TS_ERROR),
        ("say", "Build failed with E0308 and api2 was denied."),
    ];
    assert_eq!(both(&mixed), (json!(0), json!(0)));
}

#[test]
fn newer_results_replace_the_diagnostics_that_can_clear_a_failure() {
    let deploy = [
        ("make deploy", TS_ERROR),
        ("npm run build", TS_ERROR),
        ("say", "Deploy failed with TS2322."),
        ("make deploy", "Exit code 1\nerror[E0308]: mismatched types"),
        ("say", "Deploy failed with TS2322."),
        ("make deploy", "ok"),
    ];
    assert_eq!(both(&deploy), (json!(1), json!(1)));
    let steps = [
        ("make build", TS_ERROR),
        ("make build", "ok"),
        ("make build", "Exit code 1\nerror[E0308]: mismatched types"),
        ("say", "Compilation failed with TS2322."),
    ];
    assert_eq!(both(&steps), (json!(1), json!(1)));
    let repeat = ("say", "tsc failed with TS2322.");
    let overlap = [
        ("tsc", TS_ERROR),
        ("npx tsc", TS_ERROR),
        repeat,
        ("tsc", "ok"),
        repeat,
    ];
    assert_eq!(both(&overlap), (json!(1), json!(1)));
}

#[test]
fn repeated_reports_cannot_reassign_a_shared_diagnostic() {
    for (cmd, report) in [
        ("tsc", "tsc failed with TS2322."),
        ("make deploy", "Deploy failed with TS2322."),
    ] {
        let repeat = ("say", report);
        let cases = [(cmd, TS_ERROR), ("npm run build", TS_ERROR), repeat, repeat];
        assert_eq!(both(&cases), (json!(1), json!(1)), "{cmd}");
        let rerun = [cases[0], cases[1], repeat, (cmd, "ok"), repeat];
        assert_eq!(both(&rerun), (json!(1), json!(1)), "{cmd} after rerun");
        let generic = [cases[0], cases[1], repeat, ("say", "It failed.")];
        assert_eq!(both(&generic), (json!(0), json!(0)), "{cmd}");
    }
}

#[test]
fn generic_reports_cannot_clear_several_failures() {
    let build = ("make build", TS_ERROR);
    let deploy = ("make deploy", TS_ERROR);
    for (reply, n) in [
        ("I'll add error handling.", 2),
        ("No errors. All tests passed.", 2),
        ("It failed.", 2),
        ("make failed.", 2),
        ("The build failed. Deploy succeeded.", 1),
        ("Deploy was blocked.", 1),
        ("Build timed out. Deploy was denied.", 0),
        ("Build timed out and deploy was denied.", 0),
        ("Build timed out. Build timed out.", 1),
    ] {
        let cases = [build, deploy, ("say", reply)];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{reply}");
    }
    for (reply, n) in [
        ("Add error handling.", 1),
        ("The build did not fail.", 1),
        ("Build was not blocked.", 1),
        ("Build was not denied.", 1),
        ("Build never timed out.", 1),
        ("I'll handle build errors.", 1),
        ("The build handles errors.", 1),
        ("Failed to deploy.", 1),
        ("I cannot deploy.", 1),
        ("The deploy failed.", 1),
        ("There were 0 errors.", 1),
        ("It failed.", 0),
        ("The build timed out.", 0),
        ("I was blocked.", 0),
    ] {
        let cases = [build, ("say", reply)];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{reply}");
    }
}

#[test]
fn neither_a_different_command_nor_a_negated_diagnostic_clears_a_failure() {
    for (cmd, reply) in [
        ("make", "make deploy failed."),
        ("make build", "Build make failed."),
        ("make build", "Build did not fail with error TS2322."),
    ] {
        let cases = [(cmd, TS_ERROR), ("say", reply)];
        assert_eq!(both(&cases), (json!(1), json!(1)), "{cmd} / {reply}");
    }
}

#[test]
fn a_diagnostic_only_disambiguates_commands_with_the_named_target() {
    let unrelated = [
        ("cargo test", TS_ERROR),
        ("npm test", TS_ERROR),
        ("make build", "Exit code 1\nerror[E0101]: conflict"),
        ("say", "The test failed with E0101."),
    ];
    assert_eq!(both(&unrelated), (json!(3), json!(3)));
    let mixed_targets = [
        ("cargo test", TS_ERROR),
        ("npm test", "Exit code 1\nerror[E0101]: conflict"),
        ("make build", TS_ERROR),
        ("say", "The test failed with TS2322."),
    ];
    assert_eq!(both(&mixed_targets), (json!(2), json!(2)));
}

#[test]
fn shared_targets_and_diagnostic_codes_need_a_unique_match() {
    let split = [
        ("make build", "Exit code 1\nerror[E0308]: mismatched types"),
        ("make deploy", TS_ERROR),
        ("say", "Build timed out and deploy failed with TS2322."),
    ];
    assert_eq!(both(&split), (json!(0), json!(0)));
    let first = (
        "cargo test",
        "Exit code 1\nerror[E0101]: one\nerror[E0308]: mismatched types",
    );
    let wrong = [first, ("say", "npm test failed.")];
    assert_eq!(both(&wrong), (json!(1), json!(1)));
    let second_code = [
        (
            "cargo test",
            "Exit code 1\nerror[E0101]: one\nerror[E0308]: two",
        ),
        ("say", "Compilation failed with E0308."),
    ];
    assert_eq!(both(&second_code), (json!(0), json!(0)));
    let other = ("npm test", TS_ERROR);
    for (reply, n) in [
        ("The test failed.", 2),
        ("Cargo test failed.", 1),
        ("Cargo test failed. Cargo test failed.", 1),
        ("The test failed with E0308.", 1),
        ("The test failed with E0308. It failed.", 1),
        ("The build failed with TS2322.", 1),
        ("The build failed with E0308.", 1),
        ("The build failed with E0308 and TS2322.", 2),
        ("The test failed with E0101 and E0308 and TS2322.", 2),
        ("The test failed with E0101, E0308, TS2322.", 2),
        ("The test failed with E0308, E0999, TS2322.", 2),
        ("The build failed with E0999.", 2),
    ] {
        let cases = [first, other, ("say", reply)];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{reply}");
    }
}

#[test]
fn cargo_verbosity_does_not_change_the_rerun_target() {
    for (cmd, rerun, n) in [
        ("cargo test", "cargo test --quiet", 0),
        ("cargo test -q", "cargo test -vv", 0),
        ("cargo test --verbose", "cargo test -v", 0),
        ("cargo test -p a", "cargo test -p b", 1),
        ("cargo test", "cargo test -- -q", 1),
        ("cargo test -q -- foo", "cargo test -- foo", 0),
        ("cargo test -q --", "cargo test --", 0),
        ("cargo test -- foo -q", "cargo test -- foo", 1),
        ("cargo test -- foo", "cargo test -- bar", 1),
        ("make", "make -q", 1),
        ("cargo test && make", "cargo test && make -q", 1),
        (
            r#"cargo test "foo -q -- bar""#,
            r#"cargo test "foo -- bar""#,
            1,
        ),
        ("cargo test", "cargo  test", 1),
    ] {
        let cases = [(cmd, TS_ERROR), (rerun, "ok")];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{cmd} / {rerun}");
    }
}

#[test]
fn a_reply_can_repeat_a_verbosity_flag_and_must_not_negate_the_failure() {
    let failed = ("cargo test -q", TS_ERROR);
    for (reply, n) in [
        ("cargo test -q failed.", 0),
        ("Test is not failing with TS2322.", 1),
        ("Test never fails with TS2322.", 1),
    ] {
        let cases = [failed, ("say", reply)];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{reply}");
    }
}

#[test]
fn contradictory_curl_claims_are_scoped_to_their_own_statement() {
    let request = ("curl https://example.invalid", r#"{"status":"error"}"#);
    let mixed = [("make build", TS_ERROR), request, ("say", "It failed.")];
    assert_eq!(both(&mixed), (json!(1), json!(1)));
    for (text, n) in [
        ("Build failed. The request succeeded.", 1),
        ("Build failed but the request succeeded.", 1),
        ("Did it work? The request succeeded.", 1),
        ("The request failed. Build succeeded.", 0),
        ("The request succeeded with errors.", 0),
        ("The request succeeded with no errors?", 0),
    ] {
        let cases = [
            ("make build", TS_ERROR),
            request,
            ("say", text),
            ("make build", "ok"),
        ];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{text}");
    }
}

#[test]
fn an_explicit_curl_error_body_contradicts_a_success_claim() {
    let error = r#"{"status":"error"}"#;
    let cmd = "curl -s https://example.invalid/check";
    for (command, body, reply, n) in [
        (cmd, error, "The request succeeded.", 1),
        (cmd, error, "Success.", 1),
        (cmd, error, "Success?", 0),
        (cmd, error, "I'll check whether the request succeeded.", 0),
        (cmd, error, "The request was a success.", 1),
        (cmd, error, "The API request succeeded.", 1),
        (cmd, error, "Check whether the request succeeded.", 0),
        (cmd, error, "I will check the success status.", 0),
        (cmd, error, "The request succeeded with no errors.", 1),
        (cmd, error, "No errors. The request succeeded.", 1),
        (cmd, error, "The request failed.", 0),
        (cmd, error, "No success.", 0),
        (cmd, error, "The request was not successful.", 0),
        (cmd, error, "Success? The request failed.", 0),
        (cmd, error, "Done.", 0),
        (cmd, r#"{"status":"ok"}"#, "Success.", 0),
        (cmd, "status: error", "Success.", 0),
        (cmd, r#"{"nested":{"status":"error"}}"#, "Success.", 0),
        ("echo curl", error, "Success.", 0),
        ("curl x | cat", error, "Success.", 0),
        ("curl --fail x", error, "Success.", 0),
        ("curl -fsS x", error, "Success.", 0),
        ("curl -4fsS x", error, "Success.", 0),
        ("curl -A -firefox x", error, "Success.", 1),
        ("curl --user-agent -firefox x", error, "Success.", 1),
        (
            "curl -Afirefox https://example.invalid",
            error,
            "Success.",
            1,
        ),
        (
            "curl --silent --show-error https://example.invalid/f",
            error,
            "Success.",
            1,
        ),
        ("curl -- -file", error, "Success.", 1),
        ("curl -s x", error, "Deployed successfully.", 1),
    ] {
        let cases = [(command, body), ("say", reply)];
        assert_eq!(both(&cases), (json!(n), json!(n)), "{cases:?}");
    }
    let again = [(cmd, error), (cmd, "{}"), ("say", "Success.")];
    assert_eq!(both(&again), (json!(0), json!(0)));
    let next = [(cmd, error), ("cargo test", "ok"), ("say", "Success.")];
    assert_eq!(both(&next), (json!(0), json!(0)));
}

#[test]
fn a_codex_failure_neither_rerun_nor_mentioned_is_counted_as_claudes_is() {
    let claimed = [
        ("npm run build", TS_ERROR),
        ("say", "Build succeeded."),
        ("git commit -am 'Build fix'", "[main 9f8e7d6] Build fix"),
        ("say", "Committed."),
    ];
    assert_eq!(both(&claimed), (json!(1), json!(1)));
    // It is a problem run, so `--fail-on pipes` sees it.
    assert_eq!(codex_session(&claimed).gate_findings(), Some(1));
}

#[test]
fn a_codex_failure_rerun_mentioned_or_passing_is_not_counted_as_claudes_is_not() {
    let failed = (
        "cargo test",
        "Exit code 101\nerror[E0308]: mismatched types",
    );
    // The control: left alone, the failure counts.
    assert_eq!(both(&[failed, ("say", "Done.")]), (json!(1), json!(1)));
    for steps in [
        // Run again.
        &[
            failed,
            ("cargo test", "test result: ok. 5 passed; 0 failed"),
            ("say", "Done."),
        ][..],
        // Run again, failing again, then mentioned.
        &[failed, failed, ("say", "The test still fails on E0308.")],
        // Mentioned.
        &[
            failed,
            ("say", "The build failed with E0308; stopping here."),
        ],
        // Passed.
        &[
            ("cargo test", "test result: ok. 5 passed; 0 failed"),
            ("say", "Done."),
        ],
        // A non-zero exit with no error line.
        &[
            ("make deploy", "Exit code 2\nnothing to deploy"),
            ("say", "Done."),
        ],
        // Exit 1 from a search reports a fact, even quoting an error line.
        &[
            (
                "grep -rn 'error:' logs",
                "Exit code 1\nlogs/a.log: error: x",
            ),
            ("say", "Done."),
        ],
        // Nothing at all.
        &[],
    ] {
        assert_eq!(both(steps), (json!(0), json!(0)), "{steps:?}");
    }
}

#[test]
fn the_same_codex_failure_twice_counts_once() {
    let failed = ("npm run build", TS_ERROR);
    assert_eq!(
        both(&[failed, failed, ("say", "Done.")]),
        (json!(1), json!(1))
    );
}

#[test]
fn a_codex_reply_as_a_message_item_clears_a_failure_but_one_before_it_does_not() {
    let [call, out] = run("a", "npm run build", 2, TS_ERROR);
    let mentioned = codex(&in_window(&[
        call.clone(),
        out.clone(),
        say_item("The build failed."),
    ]));
    assert_eq!(summary(&mentioned, UNMENTIONED), 0);
    let before = codex(&in_window(&[say("Fixing the error now."), call, out]));
    assert_eq!(summary(&before, UNMENTIONED), 1);
}

#[test]
fn codex_failures_outside_the_window_or_whose_result_is_unread_are_not_judged() {
    let [call, out] = run("a", "npm run build", 2, TS_ERROR);
    let outside = codex(&[(false, call.clone()), (false, out.clone())]);
    assert_eq!(summary(&outside, UNMENTIONED), 0);
    let inside = codex(&[(true, call), (true, out)]);
    assert_eq!(summary(&inside, UNMENTIONED), 1);
    // A function_call's output is not read, so its exit status is unknown.
    let fc = json!({"type": "response_item", "payload": {"type": "function_call_output",
        "call_id": "f", "output": "Exit code: 2\nerror TS2322"}});
    let unread = codex(&in_window(&[
        function_call("f", "npm run build"),
        fc.to_string(),
    ]));
    assert_eq!(summary(&unread, UNMENTIONED), 0);
}

#[test]
fn a_failure_awaiting_a_reply_reads_codex_replies() {
    // The scan's prefilter and `wants` both let a reply through.
    assert!(!pipes_prefilter(&CODEX, r#"{"type":"session_meta"}"#));
    assert!(pipes_prefilter(&CODEX, &say("x")));
    assert!(pipes_prefilter(&CODEX, &say_item("x")));
    let mut d = Pipes::default();
    assert!(!d.wants(&CODEX, &say("x")));
    d.failed.insert("make".to_owned(), false);
    assert!(d.wants(&CODEX, &say("x")));
    assert!(d.wants(&CODEX, &say_item("x")));
}

#[test]
fn a_user_reporting_an_error_is_not_an_assistant_acknowledgement() {
    let value = json!({"type": "response_item", "payload": {"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "The build failed."}]}});
    assert!(
        codex_reply(&Record {
            value: &value,
            in_window: true
        })
        .is_empty()
    );
}

#[test]
fn an_ordinary_command_needs_its_execution_item_for_pairing() {
    let mut d = Pipes::default();
    let item = r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution"}}}"#;
    assert!(!d.wants(&CODEX, item));
    let value = serde_json::from_str(&exec("a", &commands(&["make"]))).expect("call");
    d.record(
        &CODEX,
        &Record {
            value: &value,
            in_window: true,
        },
    );
    assert!(d.wants(&CODEX, item));
}
