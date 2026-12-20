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
