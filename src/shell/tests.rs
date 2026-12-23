use super::*;

/// Parsing alone: every word counts as a known program.
fn vc(cmd: &str) -> String {
    verb_class(cmd, &mut |_| true)
}

fn hl(cmd: &str) -> String {
    hook_label(cmd, &mut |_| true)
}

#[test]
fn segments_split_on_operators_but_not_in_quotes_or_redirects() {
    let s = segments("cd /x && cargo test 2>&1 | tail -5; echo 'a | b'");
    assert_eq!(
        s,
        vec![
            vec!["cd", "/x"],
            vec!["cargo", "test", "2>&1"],
            vec!["tail", "-5"],
            vec!["echo", "a | b"]
        ]
    );
}

#[test]
fn split_marks_only_single_pipes() {
    let piped: Vec<bool> = split("a | b || c |& d && e")
        .iter()
        .map(|s| s.piped)
        .collect();
    assert_eq!(piped, vec![true, false, true, false, false]);
}

#[test]
fn an_unquoted_newline_separates_commands_and_a_quoted_one_does_not() {
    assert_eq!(
        segments("echo ok\nrm -rf x"),
        vec![vec!["echo", "ok"], vec!["rm", "-rf", "x"]]
    );
    assert_eq!(
        segments("echo 'a\nrm -rf x'"),
        vec![vec!["echo", "a\nrm -rf x"]]
    );
    assert_eq!(
        segments("echo \"a\nb\" && ls"),
        vec![vec!["echo", "a\nb"], vec!["ls"]]
    );
}

#[test]
fn heredoc_bodies_are_not_commands() {
    let cmd = "git commit -F - <<'EOF'\nMore notes here\ncargo test | tail\nEOF\ncat a.md";
    assert_eq!(
        segments(cmd),
        vec![
            vec!["git", "commit", "-F", "-", "<<EOF"],
            vec!["cat", "a.md"]
        ]
    );
    assert_eq!(read_targets(cmd), vec!["a.md"]);
    assert!(!pipe_check(cmd).runner);
    assert_eq!(
        segments("cat << -X\nbody\n-X\nls"),
        vec![vec!["cat", "<<", "-X"], vec!["ls"]]
    );
}

#[test]
fn verb_classes() {
    assert_eq!(
        vc("cd /c/x && RUST_LOG=1 rtk bypass cargo test --locked"),
        "cargo"
    );
    assert_eq!(
        vc("ssh -o BatchMode=yes me@build-box 'agent-heavy status'"),
        "ssh agent-heavy"
    );
    assert_eq!(vc("ssh build-box"), "ssh");
    // A wrapper with no command after it runs nothing.
    assert_eq!(vc("sudo -u me"), "(empty)");
    assert_eq!(vc("rtk bypass"), "(empty)");
    assert_eq!(vc(r#""C:\Program Files\Git\bin\git.exe" status"#), "git");
    assert_eq!(vc("Get-Content -Raw x.md"), "get-content");
    assert_eq!(vc("sudo -u root agent-heavy status"), "agent-heavy");
    assert_eq!(vc("sudo --user root -- agent-heavy"), "agent-heavy");
    assert_eq!(vc("time --output t.txt cargo build"), "cargo");
    assert_eq!(vc("time -p cargo build"), "cargo");
    assert_eq!(vc("OUT=/tmp/zz; sleep 5"), "sleep");
    assert_eq!(vc("$x=1; & git status"), "git");
    assert_eq!(vc("$files.Count"), "(other)");
    assert_eq!(vc("rtk test cargo test"), "cargo");
    assert_eq!(vc(""), "(empty)");
}

#[test]
fn assignment_values_never_become_classes() {
    for cmd in [
        "$x = 'sentinel'",
        "$stamp = Get-Date",
        "$env:NAME=sentinel",
        "$n += 1",
        "$i = 0",
        "X=1",
    ] {
        assert_eq!(vc(cmd), "(assignment)", "{cmd}");
    }
    assert_eq!(vc("$env:K = 'v'; cargo test"), "cargo");
}

#[test]
fn odd_first_words_and_hosts_are_other() {
    assert_eq!(vc("https://example.test/sentinel"), "(other)");
    assert_eq!(vc("ssh 'me@sentinel host' ls"), "ssh ls");
    assert_eq!(vc("ssh $HOST ls"), "ssh ls");
    assert_eq!(vc("ssh build-box -- cargo test"), "ssh cargo");
    // A flag that takes no value is passed over alone, one that takes one with it.
    assert_eq!(vc("ssh -t -p 22 build-box git status"), "ssh git");
    assert_eq!(vc(r#"RUST_LOG="a b" cargo test"#), "cargo");
}

#[test]
fn comments_and_here_strings_are_skipped() {
    assert_eq!(
        segments("cargo test # sentinel note\nls"),
        vec![vec!["cargo", "test"], vec!["ls"]]
    );
    for q in ['\'', '"'] {
        let cmd = format!("$body = @{q}\nsentinel | text\n{q}@\ngit status");
        assert_eq!(
            segments(&cmd),
            vec![vec!["$body", "="], vec!["git", "status"]],
            "{cmd}"
        );
    }
    assert_eq!(
        segments("cat<<EOF\nsentinel\nEOF\nls"),
        vec![vec!["cat<<EOF"], vec!["ls"]]
    );
    assert_eq!(
        segments("echo $((1<<2))\nls"),
        vec![vec!["echo", "$((1<<2))"], vec!["ls"]]
    );
}

#[test]
fn read_targets_cover_common_readers() {
    assert_eq!(
        read_targets("cat a.md b.md | head -20"),
        vec!["a.md", "b.md"]
    );
    assert_eq!(
        read_targets("sed -n '1,40p' src/lib.rs"),
        vec!["src/lib.rs"]
    );
    assert_eq!(
        read_targets("head -n 30 notes.txt && tail -5 log.txt"),
        vec!["notes.txt", "log.txt"]
    );
    assert_eq!(
        read_targets(r"Get-Content -Raw -LiteralPath 'C:\hub\x.md' -TotalCount 50"),
        vec![r"C:\hub\x.md"]
    );
    assert_eq!(read_targets("gc -Encoding utf8 y.md"), vec!["y.md"]);
    assert_eq!(
        read_targets("Get-Content z.md -ErrorAction SilentlyContinue"),
        vec!["z.md"]
    );
}

#[test]
fn read_targets_skip_writes_and_searches() {
    assert!(read_targets("sed -i 's/a/b/' x.rs").is_empty());
    assert!(read_targets("sed -Ei 's/a/b/' x.rs").is_empty());
    assert!(read_targets("sed --in-place 's/a/b/' x.rs").is_empty());
    assert!(read_targets("cat <<'EOF' > out.txt").is_empty());
    assert!(read_targets("cat > out.txt").is_empty());
    assert!(read_targets("rg -n foo src").is_empty());
    assert!(read_targets("type cargo").is_empty());
    assert!(read_targets("cat $f ${dir}/x.md").is_empty());
    assert!(read_targets("Get-Content -LiteralPath $p").is_empty());
    assert!(read_targets("cat << EOF\nbody\nEOF").is_empty());
    assert!(read_targets("cat << -X\nbody\n-X").is_empty());
    assert!(read_targets("sed --in-place=.bak 's/a/b/' x.rs").is_empty());
}

#[test]
fn read_targets_skip_option_values() {
    assert_eq!(read_targets("bat --theme zqx a.md"), vec!["a.md"]);
    assert_eq!(read_targets("less +F b.md"), vec!["b.md"]);
    assert_eq!(read_targets("tail -s 5 c.md"), vec!["c.md"]);
    assert!(read_targets("cat <<'END-X'\ncat body.md\nEND-X").is_empty());
    assert_eq!(read_targets("sed --expression=1p a.md"), vec!["a.md"]);
    assert_eq!(read_targets("bat -l rust x.rs"), vec!["x.rs"]);
    assert_eq!(read_targets("$text = Get-Content x.md"), vec!["x.md"]);
}

#[test]
fn pipe_checks() {
    let c = pipe_check("cargo test 2>&1 | tail -5");
    assert_eq!(
        c,
        PipeCheck {
            runner: true,
            piped: true,
            filtered: false,
            remote: false,
            guarded: false
        }
    );
    assert!(pipe_check("set -o pipefail; pytest -q | tail -3").guarded);
    assert!(pipe_check("cd x && npx vitest run | head -20").piped);
    assert!(!pipe_check("git log | head").runner);
    assert!(!pipe_check("cargo test --locked").piped);
    assert!(!pipe_check("cargo test > out.txt; tail out.txt").piped);
    assert!(!pipe_check("cargo test || tail log").piped);
    for wrapped in [
        "agent-heavy --wait 900 -- cargo test --locked 2>&1 | tail -3",
        "nice -n 19 pytest -q | tail",
        "timeout -k 5 10m cargo nextest run | head",
        "env RUST_LOG=1 rtk test cargo test | tail -5",
        "rtk test cargo test | tail",
        "for c in a b; do cargo test -p $c | tail -2; done",
    ] {
        assert!(pipe_check(wrapped).piped, "{wrapped}");
    }
    assert!(!pipe_check("echo cargo test | tail").runner);
    assert!(!pipe_check("agent-heavy status | tail").runner);
}

#[test]
fn pipe_checks_follow_inline_scripts_and_their_callers() {
    for cmd in [
        "bash -lc 'cargo test | tail -3'",
        "set -o pipefail; bash -c 'make | head'",
        "bash -o pipefail -c 'make | tail'; echo done",
        "bash -o pipefail -c 'make | tail; echo done'",
        "bash -o pipefail -c 'set +o pipefail; make | tail'",
        "bash --norc -c -- 'make | tail'",
        "bash -n +n -c 'make | tail'",
        "bash --init-file -e -o pipefail -c 'make | tail; echo done'",
        "bash -o pipefail +o pipefail -c 'make | tail'",
        "set -o pipefail; bash -c 'make | tail' | head",
        "bash -o pipefail -c 'make | tail' | head",
        "bash -c 'make' | head",
        r#"bash -c "sh -c 'make | tail'""#,
        r#"ssh build-box "bash -lc 'make'" | tail"#,
    ] {
        let got = pipe_check(cmd);
        assert!(
            got.runner && got.piped && !got.guarded && !got.remote,
            "{cmd}: {got:?}"
        );
    }
    for cmd in [
        "bash -euo pipefail -c 'npm test | head; echo done'",
        "bash -c -o pipefail 'pytest | tail'",
        "bash -c 'set -o pipefail; make | tail'; exit $?",
        "bash -c 'make | tail; exit ${PIPESTATUS[0]}'",
        "set -o pipefail; bash -c 'cargo test' | tail",
        "set -e; bash -o pipefail -c 'make | tail'; echo done",
    ] {
        assert!(pipe_check(cmd).guarded, "{cmd}");
    }
    assert!(pipe_check("env CI=1 timeout 90 /bin/sh -ec 'pytest | grep ok'").filtered);
    assert!(pipe_check(r#"ssh build-box "bash -lc 'cargo test | tail'""#).remote);
    let quoted = pipe_check(r#"bash -c 'make "a | tail"'"#);
    assert!(quoted.runner && !quoted.piped, "{quoted:?}");
    let default = pipe_check(r#"bash -c "make ${ARGS:-a | tail -1}""#);
    assert!(default.runner && !default.piped, "{default:?}");
}

#[test]
fn a_status_the_outer_shell_expands_does_not_guard_an_inline_script() {
    // The outer shell reads each `$` in double quotes before the inner one starts.
    for (cmd, guarded) in [
        (r#"bash -c "make | tail; exit ${PIPESTATUS[0]}""#, false),
        (
            r#"bash -c "make | tail; (( ${PIPESTATUS[0]} == 0 ))""#,
            false,
        ),
        (r#"bash -o pipefail -c "make | tail; exit $?""#, false),
        (r#"bash -c "make | tail; rc=$PIPESTATUS; exit $rc""#, false),
        (r#"bash -c "make | tail; exit \${PIPESTATUS[0]}""#, true),
        (r#"bash -c "make | tail; exit \\${PIPESTATUS[0]}""#, false),
        (r#"bash -c 'make | tail; exit "${PIPESTATUS[0]}"'"#, true),
        ("bash -c 'make | tail; rc=$PIPESTATUS; exit $rc'", true),
        (r"bash -c 'make | tail; exit \${PIPESTATUS[0]}'", false),
        (r#"bash -c "set -o pipefail; make $ARGS | tail""#, true),
        (r#"bash -c "set -o pipefail; make $(nproc) | tail""#, true),
    ] {
        let got = pipe_check(cmd);
        assert!(got.runner && got.piped, "{cmd}: {got:?}");
        assert_eq!(got.guarded, guarded, "{cmd}: {got:?}");
    }
}

#[test]
fn inline_scripts_need_a_command_operand_and_a_real_runner() {
    for cmd in [
        "echo bash -c 'make | head'",
        "bash --norc 'make | head'",
        "bash script.sh -c 'make | head'",
        "bash -nc 'make | head'",
        "bash -o noexec -c 'make | head'",
        "bash --help -c 'make | head'",
        "bash --version -c 'make | head'",
        "bash -c 'echo done' 'make | head'",
        "bash -c 'echo cargo test | tail'",
        "bash -c --",
        "bash --rcfile",
        "bash -c -o",
        r#"bash -c "sh -c 'bash -c make'" | head"#,
    ] {
        assert_eq!(pipe_check(cmd), PipeCheck::default(), "{cmd}");
    }
    assert!(!masks_exit("bash -n -c 'make || true'"));
}

#[test]
fn pipe_checks_guard_only_when_pipefail_is_on_or_the_status_is_read() {
    for guarded in [
        "set -o pipefail; cargo test | tail -5",
        "set -euo pipefail\ncargo test 2>&1 | tail -5",
        "set -e -o pipefail && pytest -q | grep -v PASSED",
        "shopt -so pipefail; cargo test | tail",
        "shopt -s -o pipefail; cargo test | tail",
        "setopt pipefail; cargo test | tail",
        "setopt PIPE_FAIL; cargo test | tail",
        "setopt pipefail extended_glob; cargo test | tail",
        "cargo test | tail -5; exit ${PIPESTATUS[0]}",
        "cargo test | tail -5; exit $pipestatus[1]",
        "cargo test 2>&1 | tail -5 && exit ${PIPESTATUS[0]}",
        r#"cargo test | tail -5; [ "'${PIPESTATUS[0]}'" = "'0'" ]"#,
        "set -eo pipefail; cargo build | tail; cargo test | tail",
        "set -o pipefail; cargo build | tail && cargo test | tail",
        "(set -o pipefail; cargo test | tail -5)",
        "{ set -o pipefail; cargo test | tail -5; }",
        "set -o pipefail; ssh build-box cargo test | tail",
        "if true; then set -o pipefail; fi; cargo test | tail",
        "(set -o pipefail; cargo test | tail)",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        "set +o pipefail; cargo test | tail -5",
        "set -o pipefail; set +o pipefail; cargo test | tail -5",
        "shopt -uo pipefail; cargo test | tail",
        "shopt -s pipefail; cargo test | tail",
        "unsetopt pipefail; cargo test | tail",
        "setopt no_pipefail; cargo test | tail",
        "cargo test | tail -5; set -o pipefail",
        "cargo test | tail -5; echo pipefail",
        "echo ${PIPESTATUS[0]}; cargo test | tail -5",
        "cargo test | tail -5; ls; echo ${PIPESTATUS[0]}",
        "cargo test | tail -5 | grep -c x; echo ok; echo ${PIPESTATUS[0]}",
        "cargo build | tail; set -o pipefail; cargo test | tail",
        "cargo test --features pipefail | tail",
        "ssh build-box cargo test | tail",
        "set -o pipefail; ssh build-box 'cargo test | tail'",
        "set -o pipefail; cargo test",
        // Words after `--` are positional parameters, and `--foo` is no flag cluster.
        "set -- -o pipefail; cargo test | tail",
        "set --foo pipefail; cargo test | tail",
        "set -o pipefail; cargo build | tail; cargo test | tail",
    ] {
        assert!(!pipe_check(unguarded).guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_follow_pipefail_per_shell() {
    for guarded in [
        "set -o pipefail; (true; cargo test | tail -5)",
        "set -e; (set -o pipefail; cargo build | tail -5); set -o pipefail; cargo test | tail",
        "(set -o pipefail; cargo build | tail -5) && set -o pipefail && cargo test | tail",
        "set -o pipefail; echo \"$(date)\"; cargo test | tail",
        "set -o pipefail; cargo test | tail -n $(echo 5)",
        "set -o pipefail; cargo test | tail -n $((2+3))",
        "set -eo pipefail; for ((i=0; i<2; i++)); do cargo test | tail; done",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    // pipefail set in a subshell, a pipeline or the background stays there.
    for unguarded in [
        "(set -o pipefail); cargo test | tail -5",
        "(set -o pipefail; cargo build | tail -5); cargo test | tail",
        "x=$(set -o pipefail; echo hi); cargo test | tail",
        "echo $(set -o pipefail); cargo test | tail",
        "set -o pipefail | cat; cargo test | tail",
        "set -o pipefail & cargo test | tail",
        "set -o pipefail; (set +o pipefail; cargo test | tail -5)",
        // Arithmetic and arrays close no subshell, even across `;`.
        "(for ((i=0; i<2; i++)); do :; done; set -o pipefail; true); cargo test | tail",
        "(a=(x y); set -o pipefail; true); cargo test | tail",
        "(echo $((1+2)); set -o pipefail); cargo test | tail",
        // Without `-e`, a later command or loop iteration discards an earlier failure.
        "(set -o pipefail; cargo build | tail -5); set -o pipefail; cargo test | tail",
        "set -o pipefail; for ((i=0; i<2; i++)); do cargo test | tail; done",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_guard_only_when_the_status_read_hands_it_on() {
    // The pair from the review: printing the status leaves the shell exiting 0.
    assert!(!pipe_check(r#"cargo test | tail -5; echo "${PIPESTATUS[0]}""#).guarded);
    assert!(pipe_check(r#"cargo test | tail -5; exit "${PIPESTATUS[0]}""#).guarded);
    for guarded in [
        "cargo test | tail -5; return ${PIPESTATUS[0]}",
        r#"cargo test | tail -5; [ "${PIPESTATUS[0]}" -eq 0 ] || exit 1"#,
        "cargo test | tail -5; [[ ${PIPESTATUS[0]} -eq 0 ]] || exit",
        "cargo test | tail -5; test ${PIPESTATUS[0]} = 0 || return 1",
        "cargo test | tail -5; [ $pipestatus[1] -eq 0 ] || false",
        "cargo test | tail -5\nif [ ${PIPESTATUS[0]} -ne 0 ]; then exit 1; fi",
        "cargo test | tail -5; rc=${PIPESTATUS[0]}; exit $rc",
        r#"cargo test | tail -5; local rc="${PIPESTATUS[0]}"; echo done; exit "$rc""#,
        "cargo test | tail -5; rc=${PIPESTATUS[0]}; [ $rc -eq 0 ] || exit $rc",
        "(true; cargo test | tail -5; exit ${PIPESTATUS[0]})",
        // As the last command, its status is the command's.
        "cargo test | tail -5; (exit ${PIPESTATUS[0]})",
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ]",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        "cargo test | tail -5; echo ${PIPESTATUS[0]}",
        "cargo test | tail -5; printf '%s\\n' \"${PIPESTATUS[@]}\"",
        "cargo test | tail -5; rc=${PIPESTATUS[0]}",
        "cargo test | tail -5; rc=${PIPESTATUS[0]}; echo $rc",
        "cargo test | tail -5; rc=${PIPESTATUS[0]}; exit 0",
        "cargo test | tail -5; rc=${PIPESTATUS[0]} make report; exit $rc",
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ]; echo done",
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || exit 0",
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || echo failed",
        "cargo test | tail -5; exit $?",
        // Literal text names the array without reading it.
        "cargo test | tail -5; echo PIPESTATUS",
        "cargo test | tail -5; echo 'exit ${PIPESTATUS[0]}'",
        "cargo test | tail -5; exit '${PIPESTATUS[0]}'",
        r"cargo test | tail -5; exit \${PIPESTATUS[0]}",
        r#"cargo test | tail -5; exit "\${PIPESTATUS[0]}""#,
        r#"cargo test | tail -5; echo "exit code: ${PIPESTATUS[0]}""#,
        "cargo test | tail -5; exit $PIPESTATUS_SAVED",
        // A subshell's exit leaves the outer shell running.
        "cargo test | tail -5; (exit ${PIPESTATUS[0]}); echo done",
        "(true; cargo test | tail -5; exit ${PIPESTATUS[0]}); echo done",
        "(true; cargo test | tail -5); exit ${PIPESTATUS[0]}",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_count_a_status_read_only_when_it_reaches_the_shell() {
    for guarded in [
        "cargo test | tail -5; ([ ${PIPESTATUS[0]} -eq 0 ] || exit 1)",
        "cargo test | tail -5; declare -i rc=${PIPESTATUS[0]}; exit $rc",
        // A keyword alone on its line runs nothing.
        "cargo test | tail -5 && {\n  exit ${PIPESTATUS[0]}\n}",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        // An exit inside a subshell, or in an `if` condition, leaves the shell running.
        "cargo test | tail -5; ([ ${PIPESTATUS[0]} -eq 0 ] || exit 1); echo done",
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || (exit 1); echo done",
        "cargo test | tail -5; if (exit ${PIPESTATUS[0]}); then echo ok; fi",
        "(true; cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || exit 0)",
        // The read follows another pipeline, or runs only if `tail` fails.
        "cargo test | tail -5 & exit ${PIPESTATUS[0]}",
        "cargo test | tail -5 || exit ${PIPESTATUS[0]}",
        // A later assignment replaces the saved status.
        r#"cargo test | tail -5; rc=${PIPESTATUS[0]}; rc=0; exit "$rc""#,
        // A pipeline still open at the end hands nothing on.
        "cargo test | tail -5 |",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

// In the comments of the next 2 tests, `bash -c '…'; echo $?` with `false | true` in
// place of `cargo test | tail -5` (`true | false | true` for `echo y | cargo test |
// tail -5`) printed the status given, on bash 5.3.

#[test]
fn pipe_checks_count_return_and_false_only_as_the_last_command() {
    for guarded in [
        // 1: the last command's status is the shell's.
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || false",
        // 2: `return` outside a function fails, and as the last command so does the shell.
        "cargo test | tail -5; return ${PIPESTATUS[0]}",
        "cd x; cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || return 1",
        // 1: `exit` ends the shell wherever it runs.
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || exit 1; echo done",
        "cargo test | tail -5; exit ${PIPESTATUS[0]}; echo done",
        "(true; cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ]) || exit 1; echo done",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        // 0: `false` only sets the status, and the shell carries on past a failed `return`.
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || false; echo done",
        "cargo test | tail -5; return ${PIPESTATUS[0]}; echo done",
        "cargo test | tail -5; [ ${PIPESTATUS[0]} -eq 0 ] || return 1; echo done",
        "cargo test | tail -5\nif [ ${PIPESTATUS[0]} -ne 0 ]; then return 1; fi; echo done",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_count_only_the_runners_pipestatus() {
    for guarded in [
        // 1: bash reads `$PIPESTATUS` as `${PIPESTATUS[0]}`.
        "cargo test | tail -5; exit $PIPESTATUS",
        "cargo test | tail -5; exit ${PIPESTATUS}",
        // 1: the runner is the second stage.
        "echo y | cargo test | tail -5; exit ${PIPESTATUS[1]}",
        "echo y | cargo test | tail -5; rc=${PIPESTATUS[1]}; exit $rc",
        // 1 on zsh 5.9, which counts from 1.
        "echo y | cargo test | tail -5; exit $pipestatus[2]",
        "cargo test | tail -5; exit ${pipestatus[1]}",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        // 0: index 1 is `tail`'s status.
        "cargo test | tail -5; exit ${PIPESTATUS[1]}",
        "cargo test | tail -5; rc=${PIPESTATUS[1]}; exit $rc",
        "cargo test | tail -5; [ ${PIPESTATUS[1]} -eq 0 ] || exit 1",
        // 0: index 0 is `echo`'s status.
        "echo y | cargo test | tail -5; exit $PIPESTATUS",
        "echo y | cargo test | tail -5; exit ${PIPESTATUS[0]}",
        // 0 on zsh 5.9: `$pipestatus[1]` is `echo`'s status, and `exit` given every
        // stage's status does not exit.
        "echo y | cargo test | tail -5; exit $pipestatus[1]",
        "cargo test | tail -5; exit $pipestatus; echo done",
        // 1 or 2 whether the runner passed or not: given every stage's status, `exit`
        // and `[` fail.
        "cargo test | tail -5; exit ${PIPESTATUS[@]}",
        r#"cargo test | tail -5; exit "${PIPESTATUS[*]}""#,
        "cargo test | tail -5; [ ${PIPESTATUS[@]} -eq 0 ] || exit 1",
        // 2 either way: bash reads `$PIPESTATUS[0]` as `${PIPESTATUS}[0]`, as `1[0]`.
        "cargo test | tail -5; exit $PIPESTATUS[0]",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn a_status_read_search_stops_once_the_saved_status_is_replaced() {
    // Each runner's search saves its status in `a` and stops 3 segments later, where
    // the next runner's status replaces it; the last runner's search sees 1 segment.
    // Searching on to the end would look at about 1.5 million segments.
    let runs = 1000;
    let cmd = "cargo test | tail; a=${PIPESTATUS[0]}; ".repeat(runs);
    pipes::SCANNED.with(|n| n.set(0));
    assert!(!pipe_check(&cmd).guarded);
    assert_eq!(
        pipes::SCANNED.with(std::cell::Cell::get),
        4 * (runs - 1) + 1
    );
}

#[test]
fn split_keeps_raw_words_and_marks_background_commands() {
    let segs = split(r#"echo "a b" 'c'; sleep 1 & make && make test &> log"#);
    assert_eq!(segs[0].words, ["echo", "a b", "c"]);
    assert_eq!(segs[0].raw, ["echo", r#""a b""#, "'c'"]);
    let background: Vec<bool> = segs.iter().map(|s| s.background).collect();
    assert_eq!(background, [false, true, false, false, false]);
    let or: Vec<bool> = split("make || echo failed | cat")
        .iter()
        .map(|s| s.or)
        .collect();
    assert_eq!(or, [true, false, false]);
    let and: Vec<bool> = split("make && make test; echo done")
        .iter()
        .map(|s| s.and)
        .collect();
    assert_eq!(and, [true, false, false]);
}

#[test]
fn pipe_checks_track_errexit_options_with_pipefail() {
    // Verified with `bash -c '<cmd>'; echo $?` (bash 5.3) substituting `false | true`
    // for `cargo test | tail`: every `guarded` exits 1 and every `unguarded` exits 0.
    for guarded in [
        "set -eo pipefail; cargo test | tail; echo done",
        "set -oe pipefail; cargo test | tail; echo done",
        "set -o pipefail -e; cargo test | tail; echo done",
        "set -e; set -o pipefail; cargo test | tail; echo done",
        "set -o errexit -o pipefail; cargo test | tail; echo done",
        "set -oo errexit pipefail; cargo test | tail; echo done",
        "shopt -so errexit pipefail; cargo test | tail; echo done",
        "setopt pipefail errexit; cargo test | tail; echo done",
        "setopt pipefail err_exit; cargo test | tail; echo done",
        "unsetopt no_pipefail; cargo test | tail",
        "set -oe pipefail; cargo test | tail -5",
        "set -eo pipefail; true && cargo test | tail; echo done",
        "(set -eo pipefail; cargo test | tail; echo inner)",
        "(set -eo pipefail; cargo test | tail) || exit 1; echo done",
        "set -e; (set -o pipefail; cargo test | tail); echo done",
        "set -e; (set -o pipefail; cargo test | tail; echo inner); echo outer",
        "set -eo pipefail; { cargo test | tail; }; echo done",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        "set -o pipefail; cargo test | tail; echo done",
        "set -eo pipefail; set +e; cargo test | tail; echo done",
        "set -eo pipefail; set +o errexit; cargo test | tail; echo done",
        "shopt -so errexit pipefail; shopt -uo errexit; cargo test | tail; echo done",
        "setopt pipefail err_exit; setopt no_err_exit; cargo test | tail; echo done",
        "setopt pipefail; setopt no_pipefail; cargo test | tail",
        "set - -o pipefail; cargo test | tail",
        "set -o; cargo test | tail",
        "set -o nounset; cargo test | tail",
        "shopt -so nounset; cargo test | tail",
        "set +oe pipefail; cargo test | tail",
        "(set -eo pipefail; cargo test | tail); echo done",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_require_errexit_or_exit_propagation_with_pipefail() {
    for guarded in [
        "set -o pipefail; cargo test | tail && echo ok",
        "set -o pipefail; cargo test | tail || exit 1; echo done",
        "set -o pipefail; cargo test | tail && echo ok || exit 1; echo done",
        "set -o pipefail; cargo test | tail; exit $?",
        "set -o pipefail; cargo test | tail; rc=$?; echo hi; exit $rc",
        "set -o pipefail; if cargo test | tail; then echo ok; else exit 1; fi; echo done",
        "set -o pipefail; if ! cargo test | tail; then exit 1; fi; echo done",
        "set -o pipefail; if true; then cargo test | tail; fi",
        "set -o pipefail; if true; then cargo test | tail; else echo no; fi",
        "set -o pipefail; if true; then cargo test | tail; else if true; then :; fi; fi",
        "set -o pipefail; if true; then cargo test | tail; else echo a; if true; then :; fi; fi",
        "set -o pipefail; if true; then cargo test | tail; else echo a; if true; then :; fi; echo b; fi",
        "set -o pipefail; (cargo test | tail) && echo ok",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        "set -o pipefail; cargo test | tail && echo ok; echo done",
        "set -eo pipefail; cargo test | tail && echo ok; echo done",
        "set -eo pipefail; cargo test | tail || echo failed",
        "set -eo pipefail; if cargo test | tail; then echo ok; fi",
        "set -o pipefail; (cargo test | tail); echo done",
        "set -o pipefail; if true; then cargo test | tail; fi; echo done",
        "set -o pipefail; if true; then cargo test | tail; else echo no",
        "set -o pipefail; { cargo test | tail; }; echo done",
        "set -o pipefail; cargo test | tail &",
        "set -o pipefail; cargo test | tail &&",
        "set -eo pipefail; ! cargo test | tail; echo done",
        "set -eo pipefail; while cargo test | tail; do :; done",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_scope_pipefail_out_of_functions_and_conditionals() {
    for guarded in [
        "{ set -o pipefail; }; cargo test | tail",
        "(set -o pipefail; f() { :; }; cargo test | tail)",
        "set -o pipefail; f() { set +o pipefail; }; cargo test | tail",
        "f() { set -o pipefail; cargo test | tail; }",
        "f() ( : ); { set -o pipefail; }; cargo test | tail",
        "cd dir && set -o pipefail && cargo test | tail",
        "true && set -eo pipefail && cargo test | tail; echo done",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        "f() { set -o pipefail; }; cargo test | tail",
        "f() {\n  set -o pipefail\n}\ncargo test | tail",
        "f () { set -o pipefail; }; cargo test | tail",
        "function f { set -o pipefail; }; cargo test | tail",
        "function f {\n  set -o pipefail\n}\ncargo test | tail",
        "function f\n{\n  set -o pipefail\n}\ncargo test | tail",
        "function f() { set -o pipefail; }; cargo test | tail",
        "function f () { set -o pipefail; }; cargo test | tail",
        "f()\n{\n  set -o pipefail\n}\ncargo test | tail",
        "f() { { set -o pipefail; }; }; cargo test | tail",
        "(f() { set -o pipefail; }; cargo test | tail)",
        "f() ( set -o pipefail ); { echo hi; }; cargo test | tail",
        "f () ( set -o pipefail ); cargo test | tail",
        "if true; then (set -o pipefail); fi; cargo test | tail",
        "if true; then f() ( set -o pipefail ); fi; cargo test | tail",
        "false && set -o pipefail; cargo test | tail",
        "true || set -o pipefail && cargo test | tail",
        "true || set -o pipefail; cargo test | tail",
        "set -o pipefail; false && set +o pipefail; cargo test | tail",
        "f() { set -o pipefail; cargo test | tail; echo done; }",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_recognise_else_and_and_or_guards() {
    for guarded in [
        // `else exit 1` and multi-statement / nested `if` branches.
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else exit 1; fi"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else exit 1; fi; echo done"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else false; fi"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else echo fail; exit 1; fi; echo done"#,
        "cargo test | tail; if [ ${PIPESTATUS[0]} -eq 0 ]; then echo ok; else\n  exit 1\nfi",
        "cargo test | tail; if [ ${PIPESTATUS[0]} -eq 0 ]; then if true; then echo ok; fi; elif [ ${PIPESTATUS[0]} -eq 2 ]; then echo skip; else exit 1; fi",
        "cargo test | tail; if [ ${PIPESTATUS[0]} -eq 0 ]; then echo a; if true; then :; fi; else exit 1; fi",
        "cargo test | tail; if [ ${PIPESTATUS[0]} -eq 0 ]; then echo ok; else if true; then :; fi; exit 1; fi",
        // `&& echo ok || exit 1` and brace-group handlers.
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -ne 0 ] && exit 1; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok || exit 1"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok || exit 1; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok && echo ok2 || exit 1; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok || false"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] || { echo fail; exit 1; }; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] || { echo fail; false; }"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] || { { echo fail; }; exit 1; }; echo done"#,
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else false; fi; echo done"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else exit 0; fi"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else echo fail; fi"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else (exit 1); fi; echo done"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else false && exit 1; fi"#,
        r#"cargo test | tail; if [ "${PIPESTATUS[0]}" -eq 0 ]; then echo ok; else true || exit 1; fi"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] || { echo fail; false; }; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok || echo fail; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] && echo ok || false; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] || { echo fail; }; echo done"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] || { echo fail"#,
        r#"cargo test | tail; [ "${PIPESTATUS[0]}" -eq 0 ] ||"#,
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_recognise_arithmetic_status_guards() {
    for guarded in [
        "cargo test | tail; (( PIPESTATUS[0] == 0 )) || exit 1",
        "cargo test | tail; (( PIPESTATUS[0] == 0 )) || exit 1; echo done",
        "cargo test | tail; ((PIPESTATUS[0]==0)) || exit 1; echo done",
        "cargo test | tail; (( ${PIPESTATUS[0]} == 0 )) || exit 1; echo done",
        "cargo test | tail; (( PIPESTATUS == 0 )) || exit 1",
        "cargo test | tail; (( pipestatus[1] == 0 )) || exit 1",
        "cargo test | tail; rc=${PIPESTATUS[0]}; (( rc == 0 )) || exit 1; echo done",
        "cargo test | tail; rc=${PIPESTATUS[0]}; other=1; (( rc == 0 )) || exit 1; echo done",
        "cargo test | tail; (( PIPESTATUS[0] == 0 )) && echo ok || exit 1; echo done",
        "cargo test | tail; if (( PIPESTATUS[0] != 0 )); then exit 1; fi; echo done",
        "cargo test | tail; (( PIPESTATUS[0] == 0 ))",
    ] {
        assert!(pipe_check(guarded).guarded, "{guarded}");
    }
    for unguarded in [
        "cargo test | tail; (( PIPESTATUS[1] == 0 )) || exit 1",
        "cargo test | tail; (( PIPESTATUS_SAVED == 0 )) || exit 1",
        "cargo test | tail; (( PIPESTATUS[0] == 0 )); echo done",
        "cargo test | tail; (( PIPESTATUS[0] == 0 )) || exit 0",
        "cargo test | tail; rc=${PIPESTATUS[0]}; (( src == 0 )) || exit 1",
        "cargo test | tail; rc=${PIPESTATUS[0]}; rc=0; (( rc == 0 )) || exit 1",
    ] {
        let c = pipe_check(unguarded);
        assert!(c.runner && c.piped && !c.guarded, "{unguarded}");
    }
}

#[test]
fn pipe_checks_ignore_quoted_text() {
    assert!(!pipe_check(r#"git commit -m "fix cargo test | tail output""#).runner);
    let local = pipe_check("cargo test -p ssh-config 2>&1 | tail -3");
    assert!(local.piped && !local.remote);
    assert!(!pipe_check("cat ~/.ssh/config | head").runner);
}

#[test]
fn pipe_checks_over_ssh() {
    let remote = pipe_check("ssh build-box 'cargo test | tail'");
    assert!(remote.runner && remote.piped && remote.remote);
    let local = pipe_check("ssh build-box 'cargo test' | tail -3");
    assert!(local.runner && local.piped && !local.remote);
    let unpiped = pipe_check("ssh -p 22 build-box cargo test");
    assert!(unpiped.runner && !unpiped.piped && !unpiped.remote);
    let both = pipe_check("ssh build-box 'cargo test | tail' | tail");
    assert!(both.piped && !both.remote);
    let both_f = pipe_check("ssh build-box 'cargo test | grep x' | grep y");
    assert!(both_f.filtered && !both_f.remote);
    assert!(pipe_check("cargo build | grep x && cargo test | grep y").filtered);
    assert!(!pipe_check("ssh build-box ls").runner);
}

#[test]
fn mixed_ssh_calls_preserve_known_local_failures() {
    for cmd in [
        "ssh build-box 'make | tail'; cargo test | head",
        "cargo test | head; ssh build-box 'make | tail'",
        "bash -c 'make | head' && ssh build-box 'make | tail'",
        r#"bash -c "ssh build-box 'make | tail'" | head"#,
    ] {
        let c = pipe_check(cmd);
        assert!(c.runner && c.piped && !c.remote && !c.guarded, "{cmd}");
    }
    let guarded = pipe_check(r#"set -o pipefail; bash -c "ssh build-box 'make | tail'" | head"#);
    assert!(guarded.piped && guarded.guarded && !guarded.remote);
    for cmd in [
        "ssh build-box 'make | head'; bash -o pipefail -c 'make | tail'",
        "bash -o pipefail -c 'make | head' && ssh build-box 'make | tail'",
        "ssh build-box 'make | head'; cargo test",
    ] {
        let c = pipe_check(cmd);
        assert!(c.runner && c.piped && c.remote && !c.guarded, "{cmd}");
    }
}

#[test]
fn failure_and_pass_markers() {
    assert!(shows_failure("test result: FAILED. 1 passed; 2 failed"));
    assert!(shows_failure("thread 'x' panicked at src/lib.rs:3"));
    assert!(!shows_failure("0 failed"));
    assert!(!shows_failure("test result: ok. 4 passed; 0 failed"));
    assert!(shows_pass("test result: ok. 4 passed"));
}

#[test]
fn hook_labels() {
    assert_eq!(
        hl(r#""C:\Users\x\.claude\hooks\guard.exe" --ccd-pr"#),
        "guard.exe"
    );
    assert_eq!(
        hl("node C:/hub/.scripts/hub-digest.js --codex"),
        "hub-digest.js"
    );
    assert_eq!(hl("rtk hook claude"), "rtk");
    assert_eq!(hl("node x.js --config=C:/secret/dir"), "x.js");
    assert_eq!(hl(""), "(empty)");
    // An interpreter with no inline-code option, such as `uv` or `cmd`, runs its
    // script argument.
    assert_eq!(hl("uv run -q hooks/check.py --fast"), "check.py");
    assert_eq!(hl("cmd /c guard.cmd"), "guard.cmd");
}

#[test]
fn hook_labels_hide_assignments_and_arguments() {
    assert_eq!(hl("API_KEY=sk-SECRET rtk hook claude"), "rtk");
    assert_eq!(hl("cd /x && node h.js"), "h.js");
    assert_eq!(hl("curl https://example.test/SECRET"), "curl");
    assert_eq!(hl("TOKEN=abc"), "(empty)");
    assert_eq!(hl("command hook 12"), "command hook 12");
    assert_eq!(hl("Loading puritanical mode..."), "Loading");
    assert_eq!(hl("echo /abs/private.js"), "echo");
    assert_eq!(hl("cat notes.py"), "cat");
    assert_eq!(hl("node a.js b.py"), "a.js");
    assert_eq!(hl("node --eval 'console.log(1)' private.py"), "node");
    assert_eq!(hl("python -m pytest t.py"), "python");
    assert_eq!(hl("pwsh -NoProfile -Command x.ps1"), "pwsh");
    assert_eq!(hl("node -r dotenv/config x.js"), "x.js");
    assert_eq!(hl("node -e 'x' a.js"), "node");
    assert_eq!(hl("bash -e hooks/guard.sh"), "guard.sh");
    assert_eq!(hl("bash -lc 'x' run.sh"), "bash");
    assert_eq!(hl("python -E guard.py"), "guard.py");
    assert_eq!(hl("pwsh -File x.ps1"), "x.ps1");
}

#[test]
fn hook_labels_keep_only_plain_names() {
    assert_eq!(hl(r#"bash -c "TOKEN=sentinel node x.js""#), "bash");
    assert_eq!(hl("$env:K='sentinel'; node h.js"), "h.js");
    assert_eq!(hl(r#""echo sentinel""#), "(other)");
    assert_eq!(hl("node 'a sentinel/x.js'"), "x.js");
    assert_eq!(hl("node x.js --a$b"), "x.js");
}

#[test]
fn codex_cells() {
    let input = r#"const r = await tools.exec_command({cmd: "Get-Content -Raw 'C:\\hub\\a.md'"});
const s = readFile('C:\\hub\\b.md'); await tools.apply_patch(p);"#;
    assert_eq!(
        codex_steps(input),
        vec![
            Step::Command(r"Get-Content -Raw 'C:\hub\a.md'".to_owned()),
            Step::Edit
        ]
    );
    assert_eq!(codex_read_calls(input), vec![r"C:\hub\b.md"]);
    assert!(codex_read_calls("readFile(`${dir}/x.md`)").is_empty());
    assert_eq!(
        codex_steps(r#"tools.exec_command({"cmd": `git status`})"#),
        vec![Step::Command("git status".to_owned())]
    );
    let append = "fs.appendFile('a.rs', x); fs.appendFileSync('b.rs', y);";
    assert_eq!(codex_steps(append), vec![Step::Edit, Step::Edit]);
    assert_eq!(codex_edit_targets(append).1, ["a.rs", "b.rs"]);
}

#[test]
fn values_built_from_other_values_are_not_commands_or_reads() {
    for cell in [
        "tools.exec_command({cmd: 'cargo test ' + name});",
        "tools.exec_command({cmd: `cargo test ${name}`});",
        "tools.exec_command({cmd: 'git log -'.concat(n)});",
        "tools.exec_command({cmd:\n  \"rg \"\n  + pattern, yield_time_ms: 1000});",
        "readFile('docs/' + name); readFileSync(`${dir}`, 'utf8');",
    ] {
        assert!(codex_steps(cell).is_empty(), "{cell}");
        assert!(codex_read_calls(cell).is_empty(), "{cell}");
    }
    // A literal that is the whole value still counts, before a comma, a closing
    // bracket, a comment or the end of the cell; an escaped `${` is text.
    let whole = "x({cmd: `echo \\${HOME}`, yield_time_ms: 5}); y({cmd: 'ls' /* c */});\n\
            z({cmd: 'pwd' // c\n}); readFile('a.md', 'utf8'); w({cmd: 'git status'";
    assert_eq!(
        codex_steps(whole),
        ["echo ${HOME}", "ls", "pwd", "git status"]
            .map(|c| Step::Command(c.to_owned()))
            .to_vec()
    );
    assert_eq!(codex_read_calls(whole), vec!["a.md"]);
}

#[test]
fn codex_steps_keep_source_order() {
    let input = r#"await tools.apply_patch(p); await tools.exec_command({cmd: "git status"}); writeFile('x', y);"#;
    assert_eq!(
        codex_steps(input),
        vec![
            Step::Edit,
            Step::Command("git status".to_owned()),
            Step::Edit
        ]
    );
}

#[test]
fn patch_bodies_hold_no_calls() {
    let input = "await tools.apply_patch(`*** Begin Patch\n*** Add File: a.js\n\
            +const c = readFileSync('cfg.json'); writeFile('b', c);\n\
            +await tools.exec_command({cmd: 'git status'});\n*** End Patch`);\n\
            await tools.exec_command({cmd: 'cargo test'}); readFile('real.md');\n\
            writeFile('real_w.rs', 'x'); writeFileSync('real_ws.rs', 'y');\n\
            writeFile('dyn/' + name, 'z'); writeFileSync(`${dir}/dyn.rs`, 'z');";
    assert_eq!(
        codex_steps(input),
        vec![
            Step::Edit,
            Step::Command("cargo test".to_owned()),
            Step::Edit,
            Step::Edit,
            Step::Edit,
            Step::Edit,
        ]
    );
    assert_eq!(codex_read_calls(input), vec!["real.md".to_owned()]);
    let (patches, writes) = codex_edit_targets(input);
    assert_eq!(patches.len(), 1);
    assert!(patches[0].contains("*** Add File: a.js"));
    assert_eq!(writes, vec!["real_w.rs", "real_ws.rs"]);
    // Markers outside a string open no patch body.
    let commented =
        "// *** Begin Patch\nawait tools.exec_command({cmd: 'git status'});\n// *** End Patch";
    assert_eq!(
        codex_steps(commented),
        vec![Step::Command("git status".to_owned())]
    );
    let quoted =
        "// \"*** Begin Patch\nawait tools.exec_command({cmd: 'git status'});\n// *** End Patch";
    assert_eq!(
        codex_steps(quoted),
        vec![Step::Command("git status".to_owned())]
    );
    let after_url = "await fetch('https://x.test'); await tools.apply_patch(`*** Begin Patch\n\
            +readFileSync('cfg.json');\n*** End Patch`);";
    assert_eq!(codex_read_calls(after_url), Vec::<String>::new());
}

#[test]
fn codex_edit_targets_skips_comments_strings_and_nested_patches() {
    let input = concat!(
        "// writeFile('ghost_line.rs', 'x');\n",
        "// apply_patch('*** Begin Patch\\n*** Add File: ghost_line_p.rs\\n*** End Patch');\n",
        "/* writeFileSync('ghost_block.rs', 'x'); apply_patch(`*** Begin Patch\n*** Add File: ghost_block_p.rs\n*** End Patch`); */\n",
        "const note = \"writeFile('ghost_str.rs', 'x')\";\n",
        "const tpl = `apply_patch('*** Begin Patch\\n*** Add File: ghost_tpl.rs\\n*** End Patch')`;\n",
        "writeFile('real_outer.rs', `*** Begin Patch\n+apply_patch('*** Begin Patch\\n*** Add File: ghost_nested.rs\\n*** End Patch')\n*** End Patch`);\n",
        "await tools.apply_patch(\"*** Begin Patch\\n*** Update File: outer.rs\\n+writeFile('ghost_in_patch.rs', 'x')\\n+apply_patch('*** Begin Patch\\\\n*** Add File: inner.rs\\\\n*** End Patch')\\n*** End Patch\");\n",
        "fs.writeFileSync('escaped\\'quote.rs', 'ok');\n",
        "my_writeFile('ignored_ident.rs', 'x');\n",
        "const f = writeFile; writeFile(dynamicPath, 'x');\n",
        "writeFile('dyn/' + part, 'x'); writeFileSync(`${dir}/v.rs`, 'x');\n",
        "writeFile('unterminated",
    );
    let (patches, writes) = codex_edit_targets(input);
    assert_eq!(patches.len(), 1);
    assert!(patches[0].contains("*** Update File: outer.rs"));
    assert_eq!(writes, vec!["real_outer.rs", "escaped'quote.rs"]);
    assert_eq!(
        codex_edit_targets("const broken = 'eof"),
        (Vec::new(), Vec::new())
    );
    assert_eq!(
        codex_edit_targets("/* unterminated comment"),
        (Vec::new(), Vec::new())
    );
    assert_eq!(
        codex_edit_targets("// trailing line comment without newline"),
        (Vec::new(), Vec::new())
    );
    // Executable edits inside `${...}` template interpolations (including nested braces
    // and nested template literals) count, whilst literal template text and `\${...}` do not.
    let tpl_exec = concat!(
        "const a = `${writeFile('interp.rs', 'ok')} writeFile('tpl_lit.rs', 'no') \\${writeFile('esc.rs', 'no')}`;\n",
        "const b = `${(() => { /* writeFile('c.rs', 'no') */ return `${writeFileSync('nested_interp.rs', 'ok')}`; })()} writeFile('after.rs', 'no')`;\n",
        "const c = { k: 1 };\n",
        "const d = `unterminated template",
    );
    let (tpl_patches, tpl_writes) = codex_edit_targets(tpl_exec);
    assert!(tpl_patches.is_empty());
    assert_eq!(tpl_writes, vec!["interp.rs", "nested_interp.rs"]);
    assert_eq!(
        codex_edit_targets("writeFile(`${writeFile('unterm_inner.rs', 'x')}"),
        (Vec::new(), vec!["unterm_inner.rs".to_owned()])
    );
}

#[test]
fn js_unescape_handles_escapes() {
    assert_eq!(
        js_unescape(r#""a\"b\\c\n\u0041\u{42}\x43""#),
        "a\"b\\c\nABC"
    );
    assert_eq!(js_unescape("''"), "");
    // Tab, carriage return and NUL escapes, a line continuation, an unknown escape
    // read as its character, and a lone backslash at the end kept as written.
    assert_eq!(js_unescape("'a\\tb\\rc\\0d\\\ne\\qf\\'"), "a\tb\rc\0deqf\\");
}

#[test]
fn labels_name_only_known_programs() {
    let mut known = |w: &str| ["node", "git", "gh", "ssh", "whoami"].contains(&program(w).as_str());
    for cmd in [
        "ARR=(\n  sentinel\n)\nprintf x",
        "$params = @{\n  sentinel = 'v'\n}\nInvoke-RestMethod @params",
        r"'C:\clients\sentinel.pdf' | Remove-Item",
        "\"owner/sentinel\" | Set-Clipboard",
        r#"TOKEN="ab\" ; sentinel rest" cmd"#,
        "'sentinel' | gh auth login --with-token",
    ] {
        assert_eq!(verb_class(cmd, &mut known), "(other)", "{cmd}");
    }
    assert_eq!(
        verb_class("sudo --user sentinel whoami", &mut known),
        "whoami"
    );
    assert_eq!(
        verb_class("ssh build-box 'ARR=(\n sentinel\n)'", &mut known),
        "ssh (other)"
    );
    assert_eq!(verb_class("git status", &mut known), "git");
    assert_eq!(hook_label("node 'C:/a b/sentinel.js'", &mut known), "node");
    assert_eq!(
        hook_label("'sentinel' | gh auth login --with-token", &mut known),
        "(other)"
    );
    assert_eq!(
        hook_label("curl -s https://x.test/a/sentinel.sh", &mut known),
        "(other)"
    );
    assert_eq!(
        hook_label("Loading sentinel mode...", &mut known),
        "(other)"
    );
}

#[test]
fn normalise_path_folds_case_and_slashes() {
    assert_eq!(normalise_path(r"'C:\Hub\A.md'"), "c:/hub/a.md");
    assert_eq!(normalise_path("C:/Hub/A.md"), "c:/hub/a.md");
    assert_eq!(normalise_path("/c/Hub/A.md"), "c:/hub/a.md");
    assert_eq!(normalise_path(r"src\A.rs"), "src/a.rs");
    assert_eq!(normalise_path("C:"), "c:");
    assert_eq!(normalise_path("X"), "X");
    assert_eq!(normalise_path("1:Foo"), "1:Foo");
    assert_eq!(normalise_path("C/Foo"), "C/Foo");
    assert_eq!(normalise_path("README.md"), "README.md");
    assert_eq!(normalise_path("readme.md"), "readme.md");
    assert_eq!(normalise_path("./src/A.rs"), "src/A.rs");
    assert_eq!(normalise_path("././src/A.rs"), "src/A.rs");
    assert_eq!(normalise_path("/a"), "/a");
    assert_eq!(normalise_path("//a/B"), "//a/B");
    assert_eq!(normalise_path("/ab/C"), "/ab/C");
    assert_eq!(normalise_path("a/b/C"), "a/b/C");
}

#[test]
fn build_and_lint_runs_and_other_filters() {
    for run in [
        "cargo clippy 2>&1 | tail -5",
        "cargo build --release | head",
        "go vet ./... | tail",
        "npx tsc --noEmit | head -20",
        "make check | tail",
        "npm run build | tail",
        "eslint src | head",
        "npx eslint . | tail",
        "ruff check . | tail",
        "uv run mypy src | head",
        "gradle test | tail",
    ] {
        assert!(pipe_check(run).piped, "{run}");
    }
    for non_runner in [
        "./make-release.sh | tail",
        "tsc-watch | head",
        "make-docs | tail",
    ] {
        assert!(!pipe_check(non_runner).runner, "{non_runner}");
    }
    let filtered = pipe_check("go test ./... 2>&1 | grep -v '^ok'");
    assert!(filtered.runner && filtered.filtered && !filtered.piped);
    assert!(pipe_check("cargo test | sort | tail").filtered);
    for filter_cmd in [
        "cargo test | Select-String FAIL",
        "cargo test | findstr error",
        "cargo test | less",
        "cargo test --message-format=json | jq .",
    ] {
        let c = pipe_check(filter_cmd);
        assert!(c.runner && c.filtered && !c.piped, "{filter_cmd}");
    }
    assert!(!pipe_check("git log | grep fix").runner);
    let remote = pipe_check("ssh build-box 'cargo build | grep error'");
    assert!(remote.filtered && remote.remote && !remote.piped);
    let local = pipe_check("ssh build-box 'cargo build' | grep error");
    assert!(local.filtered && !local.remote);
}

#[test]
fn exit_masks_are_commands_in_shell_context() {
    for cmd in [
        "make lint || true; make build",
        "make lint || echo skipped",
        "make || true || exit 1",
        "make || rm -f build.lock || true",
        "make && set -e || true",
        "make||echo skipped; make build",
        "make || echo 'failed' >&2",
        "make || :\nmake build",
        "make; exit 0; echo ignored",
        "ssh -p 2222 build-box 'make || true'",
        "ssh build-box 'bash -lc \"make || echo failed\"'",
        "bash -c 'make || true'",
        "bash --norc -cx 'make || true'",
        "bash -c -- 'make || true'",
        "bash -c -x 'make || true'",
        "bash -o pipefail -c 'make || true'",
        "bash -euo pipefail -c 'make || true'",
        "bash +e -c 'make || true'",
        "bash +o errexit -c 'make || true'",
        "bash --rcfile config -c 'make || true'",
        "bash -c -o pipefail 'make || true'",
        "sh -ec 'make || :'",
        "set +e; make lint; make build",
        "set -o pipefail; set +e; make | cat; echo done",
        "set +e; make; echo $?",
        "set +e; make; rc=$?; echo $rc",
        "set +o errexit; make; echo done",
        "set +e\nmake\nset -e",
        "git branch -D stale && make clean || true",
        "git branch --list || true",
        "git branch feature || true",
        "git branch -- -D name || true",
        "git branch -D || true",
        "git branch -D --quiet || true",
        "git branch -D --list || true",
        "git branch -D '' || true",
        "git branch -D -- || true",
        "git branch -- --delete branch || true",
        "git status || true",
        "cargo test && git branch -D tmp || true",
        "make | grep ok || true",
    ] {
        assert!(masks_exit(cmd), "{cmd}");
    }
}

#[test]
fn exit_masks_ignore_literals_and_standalone_cleanups() {
    for cmd in [
        "echo 'make || true'",
        "echo 'make || echo ignored'",
        "bash script.sh 'make || true'",
        "bash --norc 'make || true'",
        "bash --restricted 'make || true'",
        "bash -- 'make || true'",
        "bash -c -- 'echo ok'; echo done",
        "bash +c 'make || true'",
        "bash -- -c 'make || true'",
        "bash -c; echo ok",
        "CI=1; echo ok",
        "ssh -p 2222; echo ok",
        r#"ssh host "ssh next 'sh -c \"make || true\"'""#,
        "sh -c 'echo ok' 'make || true'",
        "make # || true",
        "make && true",
        "make | true",
        "make & true",
        "make || echo failure; exit 1",
        "make || echo failure && exit 1",
        "make || true; false",
        "make || true; return 1",
        "git branch -d old || true",
        "git branch -D old || true",
        "git branch -D v || true",
        "git branch --delete old || true",
        "git branch --quiet -D old || true",
        "git branch -D --quiet old || true",
        "git branch -qD old || true",
        "git branch --delete -- old || true",
        "/usr/bin/git branch -d old || true",
        "ssh build-box 'rm tmp || true'",
        "echo ok; rm tmp || true",
        "grep x file || echo absent",
        "ssh build-box",
    ] {
        assert!(!masks_exit(cmd), "{cmd}");
    }
}

#[test]
fn exit_masks_need_a_replacement_status_in_the_same_shell() {
    for cmd in [
        "set +e",
        "set +e; make |",
        "set +e; make",
        "set +e; make; rc=$?; exit $rc",
        "set +e; make | cat; exit ${PIPESTATUS[0]}",
        "set +e; make | cat",
        "set +e; make | cat || recover",
        "set +e; make & echo done",
        "set +e; make; exit $?",
        "set +e; make; exit 1",
        "set +e; make; false",
        "set +e; make && echo done",
        "set +e; echo ok; make",
        "set +e | cat; make; echo ok",
        "true | set +e; make; echo ok",
        "set +e & make; echo ok",
        "(set +e); make; echo ok",
        "true || set +e; make; echo ok",
        "set +e; make || exit 1; echo ok",
        "set +e; make || recover",
        "set +e; grep x file; echo ok",
        "set -e; make; echo done",
        "set +e; set -e; make; echo done",
    ] {
        assert!(!masks_exit(cmd), "{cmd}");
    }
}

#[test]
fn exit_masks_and_error_lines() {
    for masked in [
        "./scripts/migrate.sh || true",
        "./scripts/seed.sh; true",
        "npm run lint || :",
        "make clean || exit 0 ",
        "make check; :",
        "cargo test; exit 0",
    ] {
        assert!(masks_exit(masked), "{masked}");
    }
    assert!(!masks_exit("test -f a || touch a"));
    assert!(!masks_exit("rm -f a.lock; true"));
    // No command, or one of assignments only, has no program to expect a failure of.
    assert!(!failure_expected("", 1));
    assert!(!failure_expected("CI=1", 1));
    assert!(failure_expected("git branch -D tmp || true", 2));
    assert!(!masks_exit("echo 'a || true'"));
    for text in [
        "error[E0308]: mismatched types",
        "src/index.ts(4,7): error TS2322: bad",
        "ERROR: relation \"ledger\" does not exist",
        "--- FAIL: TestPost (0.00s)",
        "Traceback (most recent call last):",
        "ValueError: invalid literal",
        "ModuleNotFoundError: No module named 'foo'",
        "RuntimeException: boom",
        "fatal: not a git repository",
        "bash: foo: command not found",
        "npm ERR! code ELIFECYCLE",
    ] {
        assert!(shows_error(text), "{text}");
    }
    assert!(!shows_error("test parse_error_messages ... ok\n0 errors"));
    assert!(!shows_error(
        "# ERROR: 0\nno_error: 0\nhas_exception: false"
    ));
    assert!(!shows_error("Exit code 1"));
}

#[test]
fn waits_are_written_as_n() {
    assert_eq!(
        without_waits("sleep 15; cat job.status"),
        "sleep N; cat job.status"
    );
    assert_eq!(
        without_waits("timeout 1.5m gh run watch && sleep 30s"),
        "timeout N gh run watch && sleep N"
    );
    assert_eq!(
        without_waits("ssh build-box 'sleep 30; cat job.status'"),
        "ssh build-box 'sleep N; cat job.status'"
    );
    assert_eq!(
        without_waits(r#"ssh build-box "timeout 10s check""#),
        r#"ssh build-box "timeout N check""#
    );
    assert_eq!(without_waits("echo `sleep 5`"), "echo `sleep N`");
    assert_eq!(
        without_waits("tail --sleep-interval 5 log"),
        "tail --sleep-interval 5 log"
    );
    assert_eq!(
        without_waits("pytest --timeout 30 tests"),
        "pytest --timeout 30 tests"
    );
}

#[test]
fn commands_that_may_write() {
    for read_only in [
        "ls src",
        "wc -l src/a.rs && git log -1 --oneline",
        "cat a.rs 2>&1",
        "sed -n 1,20p a.rs",
        "sed -n 1,5p file_i.rs",
        "sed --info a.rs",
        "grep -rn TODO src 2>/dev/null",
        "X=1 git status --short",
        "",
    ] {
        assert!(!may_write(read_only), "{read_only}");
    }
    for writes in [
        "cd ../other",
        "cd src; cat a.rs 2>&1",
        "sed -i 's/a/b/' a.rs",
        "sed -Ei 's/a/b/' a.rs",
        "sed --in-place 's/a/b/' a.rs",
        "python3 tools/gen.py",
        "cat a.md > b.md",
        "git status *> report.txt",
        "echo x >>b.md",
        "git checkout a.rs",
        "git",
    ] {
        assert!(may_write(writes), "{writes}");
    }
}

#[test]
fn a_status_read_search_stops_after_its_limit() {
    // Each runner saves its status in a variable no later command replaces, so
    // without the limit each search runs on to the end: about 6 million segments.
    let runs = 2000;
    let cmd: String = (0..runs)
        .map(|i| format!("cargo test | tail; r{i}=${{PIPESTATUS[0]}}; "))
        .collect();
    pipes::SCANNED.with(|n| n.set(0));
    let started = std::time::Instant::now();
    assert!(!pipe_check(&cmd).guarded);
    eprintln!("{runs} runners checked in {:?}", started.elapsed());
    // Runner `i`'s search starts at segment 3i + 2 of 3 * runs.
    let expected: usize = (0..runs)
        .map(|i| (3 * runs - 3 * i - 2).min(pipes::STATUS_SEARCH_LIMIT))
        .sum();
    assert_eq!(pipes::SCANNED.with(std::cell::Cell::get), expected);
    assert!(expected <= runs * pipes::STATUS_SEARCH_LIMIT);
}
