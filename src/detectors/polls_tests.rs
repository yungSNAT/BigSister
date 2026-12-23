use super::*;

#[test]
fn only_supported_codex_shell_calls_with_ids_wait_for_results() {
    let s = Session {
        agent: Agent::Codex,
        subagent: false,
    };
    for (name, id, waiting) in [
        ("exec_command", "c", true),
        ("shell_command", "c", true),
        ("shell", "", false),
        ("preview", "c", false),
    ] {
        let mut d = Polls::default();
        let value = json!({"type":"response_item", "payload":{
            "type":"function_call", "name":name, "call_id":id, "arguments":r#"{"cmd":"git status"}"#
        }});
        d.codex(
            &s,
            &Record {
                value: &value,
                in_window: true,
            },
        );
        assert_eq!(d.latest.contains_key("git status"), waiting, "{name}");
    }
}

#[test]
fn only_results_of_awaited_runs_are_parsed() {
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Polls::default();
    let run = d.observe(&s, "git status", true, true).expect("a run");
    d.claude.wait("toolu_a", run);
    let result = |id: &str| {
        format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}"}}]}}}}"#
        )
    };
    assert!(d.wants(&s, &result("toolu_a")));
    assert!(!d.wants(&s, &result("toolu_b")));
}

const CLAUDE: Session = Session {
    agent: Agent::Claude,
    subagent: false,
};

/// A Claude `tool_use` block running `git status` with id `id`.
fn call(id: &str) -> String {
    format!(
        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Bash","input":{{"command":"git status"}}}}]}}}}"#
    )
}

/// The main-scope totals after one Claude session of `lines`, all in the window.
fn claude_totals(lines: &[String]) -> Counts {
    let mut d = Polls::default();
    d.begin(&CLAUDE);
    for line in lines {
        if d.wants(&CLAUDE, line) {
            let value: Value = serde_json::from_str(line).expect("valid JSON");
            d.record(
                &CLAUDE,
                &Record {
                    value: &value,
                    in_window: true,
                },
            );
        }
    }
    d.end(&CLAUDE);
    d.totals[&(Agent::Claude, "main")]
}

#[test]
fn a_claude_run_whose_result_never_comes_hides_an_earlier_failure() {
    let failure = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","is_error":true}]}}"#;
    let c = claude_totals(&[
        call("toolu_a"),
        failure.to_owned(),
        call("toolu_b"),
        call("toolu_c"),
    ]);
    // b follows the failure; c follows b, whose result never came.
    assert_eq!((c.polls, c.polls_after_failure), (2, 1));
}

#[test]
fn a_reused_claude_tool_use_id_pairs_with_neither_run() {
    let result = |is_error: bool| {
        format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_a","is_error":{is_error},"content":"clean"}}]}}}}"#
        )
    };
    // The repeat is a poll, but the one result may be the first run's, so its
    // characters are not the poll's.
    let c = claude_totals(&[call("toolu_a"), call("toolu_a"), result(false)]);
    assert_eq!((c.polls, c.poll_chars), (1, 0));
    // Nor does a failure read for the reused id mark the next run.
    let c = claude_totals(&[
        call("toolu_a"),
        call("toolu_a"),
        result(true),
        call("toolu_b"),
    ]);
    assert_eq!((c.polls, c.polls_after_failure), (2, 0));
}

#[test]
fn command_results_count_every_run_in_the_window_by_verb_class() {
    let bash = |id: &str, cmd: &str| {
        crate::detectors::claude_tool_use(id, "Bash", &json!({"command": cmd}))
    };
    let result = crate::detectors::claude_tool_result;
    let lines = [
        (false, bash("toolu_c", "cargo build")),
        (false, result("toolu_c", "1234567")),
        (true, bash("toolu_a", "git status")),
        (true, result("toolu_a", "0123456789")),
        (true, bash("toolu_b", "git status")),
        (true, result("toolu_b", "abcde")),
        (true, bash("toolu_d", "ls")),
    ];
    let mut d = Polls::default();
    crate::detectors::replay(&mut d, &CLAUDE, &lines);
    let r = |verb: &str| {
        d.results
            .get(&(Agent::Claude, verb.to_owned()))
            .map(|r| (r.commands, r.results, r.chars))
    };
    // A run before the window counts nowhere; a run whose result never comes counts
    // as a command only.
    assert_eq!(r("git"), Some((2, 2, 15)));
    assert_eq!(r("ls"), Some((1, 0, 0)));
    assert_eq!(r("cargo"), None);
}

#[test]
fn sleep_and_timeout_durations_do_not_split_a_polling_loop() {
    let bash = |id: &str, cmd: &str| {
        crate::detectors::claude_tool_use(id, "Bash", &json!({"command": cmd}))
    };
    let c = claude_totals(&[
        bash("toolu_a", "sleep 10; cat job.status"),
        bash("toolu_b", "sleep 15; cat job.status"),
        bash("toolu_c", "sleep 20; cat job.status"),
        bash("toolu_d", "timeout 30 gh run watch 4242"),
        bash("toolu_e", "timeout 1.5m gh run watch 4242"),
    ]);
    assert_eq!(c.polls, 3);
    // A sleep before a different check, and different files, are not repeats.
    let c = claude_totals(&[
        bash("toolu_a", "sleep 2"),
        bash("toolu_b", "curl -s localhost:8080/health"),
        bash("toolu_c", "sleep 5; cat a.status"),
        bash("toolu_d", "sleep 5; cat b.status"),
    ]);
    assert_eq!(c.polls, 0);
}

/// A Claude `Bash` call running `cmd` with id `id`.
fn bash(id: &str, cmd: &str) -> String {
    crate::detectors::claude_tool_use(id, "Bash", &json!({"command": cmd}))
}

/// A Claude `tool_result` for id `id`, marked as an error when `failed`.
fn ran(id: &str, failed: bool) -> String {
    json!({"type": "user", "message": {"content": [
        {"type": "tool_result", "tool_use_id": id, "is_error": failed, "content": "out"}
    ]}})
    .to_string()
}

#[test]
fn a_raised_timeout_after_a_failure_retries_with_a_new_limit() {
    let c = claude_totals(&[
        bash("toolu_a", "timeout 60 ./job"),
        ran("toolu_a", true),
        bash("toolu_b", "timeout 600 ./job"),
    ]);
    assert_eq!((c.polls, c.polls_after_failure), (0, 0));
    // The same limit, a lower one, or a raised one after a success, is a poll.
    for (second, failed) in [
        ("timeout 60 ./job", true),
        ("timeout 30 ./job", true),
        ("timeout 600 ./job", false),
    ] {
        let c = claude_totals(&[
            bash("toolu_a", "timeout 60 ./job"),
            ran("toolu_a", failed),
            bash("toolu_b", second),
        ]);
        assert_eq!(c.polls, 1, "{second} {failed}");
    }
    // A result not yet read leaves the failure unknown, so the repeat is a poll.
    let c = claude_totals(&[
        bash("toolu_a", "timeout 60 ./job"),
        bash("toolu_b", "timeout 600 ./job"),
    ]);
    assert_eq!(c.polls, 1);
    // After an edit it is a rerun, as before.
    let edit = crate::detectors::claude_tool_use("toolu_e", "Edit", &json!({}));
    let c = claude_totals(&[
        bash("toolu_a", "timeout 60 ./job"),
        ran("toolu_a", true),
        edit,
        bash("toolu_b", "timeout 600 ./job"),
    ]);
    assert_eq!((c.polls, c.reruns_after_edit), (0, 1));
}

#[test]
fn disabling_a_timeout_raises_the_limit() {
    for (first, second, polls) in [("60", "0", 0), ("0", "60", 1)] {
        let c = claude_totals(&[
            bash("toolu_a", &format!("timeout {first} ./job")),
            ran("toolu_a", true),
            bash("toolu_b", &format!("timeout {second} ./job")),
        ]);
        assert_eq!(c.polls, polls, "{first} to {second}");
    }
}

#[test]
fn raising_a_shorter_timeout_also_retries_the_command() {
    let c = claude_totals(&[
        bash("toolu_a", "timeout 10 a && timeout 120 b"),
        ran("toolu_a", true),
        bash("toolu_b", "timeout 30 a && timeout 120 b"),
    ]);
    assert_eq!((c.polls, c.polls_after_failure), (0, 0));
}

#[test]
fn start_sleep_compares_as_sleep() {
    let c = claude_totals(&[
        bash("toolu_a", "Start-Sleep -Seconds 10; ./check"),
        bash("toolu_b", "sleep 10; ./check"),
        bash("toolu_c", "start-sleep 10; ./check"),
        bash("toolu_d", "START-SLEEP -s 15; ./check"),
        bash("toolu_e", "Start-Sleep -Milliseconds 500; ./check"),
        bash("toolu_f", "Start-Sleep -m 250; ./check"),
    ]);
    assert_eq!(c.polls, 5);
    // A true poll still counts.
    let c = claude_totals(&[
        bash("toolu_a", "sleep 10; ./check"),
        bash("toolu_b", "sleep 10; ./check"),
    ]);
    assert_eq!(c.polls, 1);
}

#[test]
fn waits_written_as_n() {
    for (cmd, key) in [
        ("Start-Sleep -Seconds 10; ./check", "sleep N; ./check"),
        (
            "while(1){Start-Sleep 2.5; gh run view}",
            "while(1){sleep N; gh run view}",
        ),
        ("start-sleep 10", "sleep N"),
        ("Start-Sleep", "Start-Sleep"),
        ("Start-Sleep -Seconds", "Start-Sleep -Seconds"),
        ("Restart-Sleep 5", "Restart-Sleep 5"),
        ("Write-Output Start-Sleep 5", "Write-Output Start-Sleep 5"),
        ("echo 'a; Start-Sleep 1'", "echo 'a; Start-Sleep 1'"),
        (
            r#"echo "a; Start-Sleep 1"; Start-Sleep 2"#,
            r#"echo "a; Start-Sleep 1"; sleep N"#,
        ),
        ("  Start-Sleep 5; Start-Sleep 6", "  sleep N; sleep N"),
        ("Start-Sleep -Duration 5", "Start-Sleep -Duration 5"),
        ("", ""),
    ] {
        assert_eq!(waits::key(cmd), key, "{cmd}");
    }
}

#[test]
fn a_timeout_limit_is_read_in_seconds() {
    for (cmd, limit) in [
        ("timeout 60 ./job", vec![60.0]),
        ("timeout 1.5m ./job", vec![90.0]),
        ("timeout 2h ./job; timeout 1d ./b", vec![7200.0, 86_400.0]),
        ("timeout 10s ./job", vec![10.0]),
        ("pytest --timeout 30", vec![]),
        ("echo timeout 30", vec![]),
        ("echo 'a; timeout 30'; timeout 2 cmd", vec![2.0]),
        ("timeout -k 5 ./job", vec![]),
        ("", vec![]),
    ] {
        assert_eq!(waits::timeout_limits(cmd), limit, "{cmd}");
    }
}
