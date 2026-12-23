use serde_json::json;

use super::*;
use crate::detectors::{claude_tool_result, claude_tool_use, replay};

#[test]
fn a_reused_claude_tool_use_id_pairs_with_neither_read() {
    let read = |path: &str| json!({"file_path": path});
    let boundary = json!({"type": "system", "subtype": "compact_boundary"});
    let lines: Vec<(bool, String)> = [
        claude_tool_use("a", "Read", &read("/work/y.md")),
        boundary.to_string(),
        // The re-read and a block reusing its id: the result may be either's.
        claude_tool_use("b", "Read", &read("/work/y.md")),
        claude_tool_use("b", "Bash", &json!({"command": "ls"})),
        claude_tool_result("b", "12345"),
    ]
    .into_iter()
    .map(|l| (true, l))
    .collect();
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Rereads::default();
    replay(&mut d, &s, &lines);
    let c = d.totals[&(Agent::Claude, "main")];
    assert_eq!((c.rereads, c.reread_chars), (1, 0));
}

/// The rows of `rereads`' table titled `title`, each with the values of `keys`.
fn table_cells(d: &Rereads, title: &str, keys: &[&str]) -> Value {
    let opts = Opts {
        limit: 100,
        ..Opts::default()
    };
    let section = d.section(&opts);
    let table = section
        .tables
        .iter()
        .find(|t| t.title == title)
        .unwrap_or_else(|| panic!("no table {title}"));
    let at = |k: &&str| table.columns.iter().position(|c| c == k).expect("a column");
    table
        .rows
        .iter()
        .map(|row| keys.iter().map(|k| row[at(k)].clone()).collect::<Value>())
        .collect()
}

/// A Claude session that compacts by hand twice, automatically once and once
/// without metadata, reading the same file again after each.
fn trigger_session() -> Vec<(bool, String)> {
    let read = |id| claude_tool_use(id, "Read", &json!({"file_path": "/work/a.md"}));
    let boundary = |trigger: &str, tokens: u64| {
        json!({"type": "system", "subtype": "compact_boundary",
               "compactMetadata": {"trigger": trigger, "preTokens": tokens}})
        .to_string()
    };
    vec![
        (true, read("a")),
        // Out of the window: sets the trigger but counts no compaction.
        (false, boundary("manual", 1)),
        (true, boundary("manual", 5000)),
        (true, read("b")),
        (true, claude_tool_result("b", "12345678")),
        (true, boundary("auto", 9000)),
        (true, read("c")),
        (true, boundary("manual", 7000)),
        (true, read("d")),
        // No metadata, as pi's, OpenCode's and Qwen's boundaries have.
        (
            true,
            json!({"type": "system", "subtype": "compact_boundary"}).to_string(),
        ),
        (true, read("e")),
    ]
}

#[test]
fn a_result_counts_toward_the_trigger_before_its_call() {
    let boundary = |trigger: &str| {
        json!({"type": "system", "subtype": "compact_boundary",
               "compactMetadata": {"trigger": trigger}})
        .to_string()
    };
    let read = |id| claude_tool_use(id, "Read", &json!({"file_path": "/work/a.md"}));
    let lines: Vec<(bool, String)> = [
        read("a"),
        boundary("manual"),
        read("b"),
        // A compaction between the re-read and its result.
        boundary("auto"),
        claude_tool_result("b", "1234"),
    ]
    .into_iter()
    .map(|l| (true, l))
    .collect();
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Rereads::default();
    replay(&mut d, &s, &lines);
    let keys = ["trigger", "rereads", "reread_chars"];
    assert_eq!(
        table_cells(&d, "By compaction trigger", &keys),
        json!([["auto", 0, 0], ["manual", 1, 4]])
    );
}

#[test]
fn a_trigger_prints_only_as_a_label() {
    let boundary = json!({"type": "system", "subtype": "compact_boundary",
                          "compactMetadata": {"trigger": "secret: do not print"}});
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Rereads::default();
    replay(&mut d, &s, &[(true, boundary.to_string())]);
    assert_eq!(
        table_cells(&d, "By compaction trigger", &["trigger", "compactions"]),
        json!([["(other)", 1]])
    );
}

#[test]
fn rereads_count_toward_the_trigger_of_the_latest_compaction() {
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Rereads::default();
    replay(&mut d, &s, &trigger_session());
    let keys = [
        "trigger",
        "compactions",
        "median_pre_compaction_tokens",
        "max_pre_compaction_tokens",
        "rereads",
        "reread_chars",
        "rereads_per_compaction",
    ];
    // The median of 2 values is the lower, by nearest rank.
    assert_eq!(
        table_cells(&d, "By compaction trigger", &keys),
        json!([
            ["manual", 2, 5000, 7000, 2, 8, 1.0],
            ["auto", 1, 9000, 9000, 1, 0, 1.0],
            ["not recorded", 1, null, null, 1, 0, 1.0]
        ])
    );
}

#[test]
fn reads_with_no_path_are_not_reads() {
    let read = |id| claude_tool_use(id, "Read", &json!({"file_path": ""}));
    let boundary = json!({"type": "system", "subtype": "compact_boundary"});
    let lines: Vec<(bool, String)> = [read("a"), boundary.to_string(), read("b")]
        .into_iter()
        .map(|l| (true, l))
        .collect();
    let s = Session {
        agent: Agent::Claude,
        subagent: false,
    };
    let mut d = Rereads::default();
    replay(&mut d, &s, &lines);
    let counts = d.totals.get(&(Agent::Claude, "main"));
    assert_eq!(counts.map_or((0, 0), |c| (c.reads, c.rereads)), (0, 0));
}

/// `rereads` and `unchanged_rereads` after one Claude session of `steps`, all in the
/// window: a step is `read <path>`, `page <path> <offset>`, `pdf <path> <pages>`,
/// `edit <path>`, `write <path>`, `tool <name> <command>`, `compact` or a shell
/// command.
fn unchanged(steps: &[&str]) -> Value {
    unchanged_for(Agent::Claude, steps)
}

fn unchanged_for(agent: Agent, steps: &[&str]) -> Value {
    let lines: Vec<(bool, String)> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let id = format!("t{i}");
            let words: Vec<&str> = step.split(' ').collect();
            let line = match words[..] {
                ["read", path] => claude_tool_use(&id, "Read", &json!({"file_path": path})),
                ["page", path, offset] => claude_tool_use(
                    &id,
                    "Read",
                    &json!({"file_path": path, "offset": offset.parse::<u64>().expect("a number"), "limit": 50}),
                ),
                ["pdf", path, pages] => {
                    claude_tool_use(&id, "Read", &json!({"file_path": path, "pages": pages}))
                }
                ["tool", name, ref command @ ..] => {
                    claude_tool_use(&id, name, &json!({"command": command.join(" ")}))
                }
                ["edit", path] => claude_tool_use(&id, "Edit", &json!({"file_path": path})),
                ["write", path] => claude_tool_use(&id, "Write", &json!({"file_path": path})),
                ["compact"] => json!({"type": "system", "subtype": "compact_boundary"}).to_string(),
                _ => claude_tool_use(&id, "Bash", &json!({"command": step})),
            };
            (true, line)
        })
        .collect();
    let s = Session {
        agent,
        subagent: false,
    };
    let mut d = Rereads::default();
    replay(&mut d, &s, &lines);
    table_cells(&d, "By agent and scope", &["rereads", "unchanged_rereads"])
}

#[test]
fn a_path_and_range_read_again_with_no_write_between_is_an_unchanged_reread() {
    let a = "read /home/dev/ledger-kit/src/ledger.rs";
    // Read 3 times in a row.
    assert_eq!(unchanged(&[a, a, a]), json!([[0, 2]]));
    // Commands that change no file, and an edit to another file, come between.
    assert_eq!(
        unchanged(&[
            a,
            "ls src",
            a,
            "wc -l src/ledger.rs && git log -1 --oneline",
            a,
            "edit /home/dev/ledger-kit/src/b.rs",
            a,
        ]),
        json!([[0, 3]])
    );
    // The same page twice, and a file printed twice by a shell reader.
    let page = "page /home/dev/ledger-kit/src/big.rs 100";
    assert_eq!(unchanged(&[page, "git status", page]), json!([[0, 1]]));
    let cat = "cat src/notes.md";
    assert_eq!(unchanged(&[cat, cat]), json!([[0, 1]]));
}

#[test]
fn a_read_after_a_write_or_of_another_range_or_file_is_not_an_unchanged_reread() {
    let a = "read /home/dev/ledger-kit/src/names.rs";
    for between in [
        "edit /home/dev/ledger-kit/src/names.rs",
        "write /home/dev/ledger-kit/src/names.rs",
        "sed -i 's/old_name/new_name/g' src/names.rs",
        "python3 tools/gen_names.py",
        "cat src/a.md > src/names.rs",
    ] {
        assert_eq!(unchanged(&[a, between, a]), json!([[0, 0]]), "{between}");
    }
    assert_eq!(
        unchanged(&[
            "page /home/dev/ledger-kit/src/big.rs 1",
            "page /home/dev/ledger-kit/src/big.rs 51",
            "sed -n 1,50p src/big.rs",
            "sed -n 51,100p src/big.rs",
            "read /home/dev/ledger-kit/src/alpha/mod.rs",
            "read /home/dev/ledger-kit/src/beta/mod.rs",
        ]),
        json!([[0, 0]])
    );
}

#[test]
fn a_read_after_a_compaction_counts_as_a_reread_and_later_ones_as_unchanged() {
    let a = "read /home/dev/ledger-kit/config/app.toml";
    assert_eq!(unchanged(&[a, a, "compact", a, a]), json!([[1, 2]]));
}

#[test]
fn pages_of_a_pdf_are_different_ranges() {
    assert_eq!(
        unchanged(&[
            "pdf /home/dev/ledger-kit/docs/spec.pdf 1-5",
            "pdf /home/dev/ledger-kit/docs/spec.pdf 6-10",
            "pdf /home/dev/ledger-kit/docs/spec.pdf 1-5",
        ]),
        json!([[0, 1]])
    );
}

#[test]
fn a_read_after_a_tool_that_may_write_is_not_an_unchanged_reread() {
    let a = "read /home/dev/ledger-kit/src/names.rs";
    for between in [
        "tool PowerShell cargo fmt",
        "tool Task rename old_name across src",
        "tool Agent rename old_name across src",
        "tool mcp__files__write_file src/names.rs",
    ] {
        assert_eq!(unchanged(&[a, between, a]), json!([[0, 0]]), "{between}");
    }
    // Tools that only read, and a PowerShell command that only reads, change nothing.
    assert_eq!(
        unchanged(&[
            a,
            "tool Grep old_name",
            "tool Glob src/**/*.rs",
            a,
            "tool PowerShell git status",
            a,
        ]),
        json!([[0, 2]])
    );
}

#[test]
fn read_only_tools_preserve_prior_reads_only_for_their_agent() {
    let read = "read /repo/src/names.rs";
    for (agent, tool) in [
        (Agent::Claude, "TaskGet"),
        (Agent::Claude, "TaskList"),
        (Agent::Claude, "ToolSearch"),
        (Agent::Claude, "EnterPlanMode"),
        (Agent::Claude, "ExitPlanMode"),
        (Agent::OpenCode, "list"),
        (Agent::Qwen, "list_directory"),
        (Agent::Qwen, "read_many_files"),
        (Agent::Qwen, "web_fetch"),
        (Agent::Qwen, "web_search"),
    ] {
        let call = format!("tool {tool}");
        let steps = [read, &call, read];
        assert_eq!(unchanged_for(agent, &steps), json!([[0, 1]]), "{tool}");
        assert_eq!(unchanged_for(Agent::Pi, &steps), json!([[0, 0]]), "{tool}");
    }
}

#[test]
fn a_codex_read_after_another_tool_call_is_not_an_unchanged_reread() {
    use crate::detectors::codex_tests::{function_call, in_window, replay};
    let other = json!({"type": "response_item", "payload": {"type": "function_call",
        "name": "mcp__files__write_file", "arguments": "{}", "call_id": "m"}})
    .to_string();
    let plan = json!({"type": "response_item", "payload": {"type": "function_call",
        "name": "update_plan", "arguments": "{}", "call_id": "p"}})
    .to_string();
    let cat = |id| function_call(id, "cat src/names.rs");
    for (between, n) in [(&other, 0), (&plan, 1)] {
        let mut d = Rereads::default();
        replay(&mut d, &in_window(&[cat("a"), between.clone(), cat("b")]));
        assert_eq!(
            table_cells(&d, "By agent and scope", &["unchanged_rereads"]),
            json!([[n]]),
            "{between}"
        );
    }
}

#[test]
fn codex_patch_calls_keep_unrelated_reads_only_for_known_targets() {
    use crate::detectors::codex_tests::{function_call, in_window, replay};
    let read = |id| function_call(id, "cat a.rs");
    for (patch, n) in [
        ("*** Update File: a.rs", 0),
        ("*** Update File: b.rs", 1),
        ("unresolved", 0),
    ] {
        let edit = json!({"type":"response_item","payload":{"type":"function_call",
            "name":"apply_patch","call_id":"b","arguments":json!({"input":patch}).to_string()}});
        let mut d = Rereads::default();
        replay(
            &mut d,
            &in_window(&[read("a"), edit.to_string(), read("c")]),
        );
        assert_eq!(
            table_cells(&d, "By agent and scope", &["reads", "unchanged_rereads"]),
            json!([[2, n]]),
            "{patch}"
        );
    }
}

#[test]
fn codex_cells_forget_reads_only_when_an_edit_may_touch_the_file() {
    for (cell, n) in [
        (r#"tools.exec_command({cmd: "touch " + filename})"#, 0),
        ("tools.exec_command(opts)", 0),
        ("tools.exec_command\u{feff}(opts)", 0),
        ("const kind = typeof tools\ntext(kind)", 1),
        ("tools?.[name](opts)", 0),
        ("tools.exec_command({cmd})", 0),
        ("tools.exec_command({cmd: command})", 0),
        ("tools.exec_command({cmd: `touch ${filename}`})", 0),
        ("await tools.example_tool({})", 0),
        ("await tools . custom_write ({})", 0),
        ("tools[name]({})", 0),
        ("tools[\n name /* from args[0] */\n]({})", 0),
        ("const f = tools[name]", 0),
        ("const run = tools.exec_command; await run(opts)", 0),
        ("const patch = tools?.apply_patch; patch(text)", 0),
        ("tools.writeFile.call(null, target, s)", 0),
        ("const plan = tools.update_plan; plan(opts)", 1),
        ("tools?.other({})", 0),
        ("tools.other?.({})", 0),
        ("tools.exec_command?.(opts)", 0),
        ("tools.other /* note */ ({})", 0),
        ("tools /* x */ . /* y */ other // z\n ({})", 0),
        ("tools.exec_command /* note */ (opts)", 0),
        ("tools.update_plan /* note */ ({})", 1),
        ("const x = tools.other", 1),
        ("tools.other /*", 1),
        ("tools.other // trailing", 1),
        ("const result = `${tools.other({})}`", 0),
        ("tools.apply_patch(patch)", 0),
        ("tools.apply_patch('unresolved')", 0),
        ("tools.apply_patch('*** Add File: other.rs')", 1),
        ("tools.writeFileSync('src/other.rs', text)", 1),
        ("tools.writeFile('src/other.rs', text)", 1),
        ("tools.writeFile('src/names.rs', text)", 0),
        ("tools.writeFileSync(target, text)", 0),
        ("fs.writeFile(path, text)", 0),
        ("fs.writeFile('$target', text)", 0),
        ("fs.writeFileSync('src/' + name, text)", 0),
        ("fs.writeFileSync('src/names.rs', text)", 0),
        ("fs.writeFileSync('src/other.rs', text)", 1),
        ("fs.writeFile /* note */ ( /* x */ 'src/other.rs', text)", 1),
        ("tools.view_image({path: 'image.png'})", 1),
        ("tools.update_plan({})", 1),
        ("const s = 'tools.example_tool({})'", 1),
        ("// tools.example_tool({})", 1),
        ("/* tools.example_tool({}) */", 1),
        ("const s = `tools.example_tool({})`", 1),
        ("tools.exec_command({cmd: 'cat other.rs'})", 1),
        ("tools.exec_command({workdir: 'src', cmd: 'ls'})", 1),
        (r#"tools.exec_command({"cmd": "pwd"})"#, 1),
        ("tools.exec_command({cmd: 'pwd'}); tools.other({})", 0),
        (
            "tools.exec_command(opts); tools.exec_command({cmd: 'pwd'})",
            0,
        ),
    ] {
        assert_cell_rereads(cell, n);
    }
}

fn assert_cell_rereads(cell: &str, n: u32) {
    use crate::detectors::codex_tests::{exec, function_call, in_window, replay};
    let cat = |id| function_call(id, "cat src/names.rs");
    let mut d = Rereads::default();
    replay(&mut d, &in_window(&[cat("a"), exec("b", cell), cat("c")]));
    assert_eq!(
        table_cells(&d, "By agent and scope", &["unchanged_rereads"]),
        json!([[n]]),
        "{cell}"
    );
}

#[test]
fn codex_keeps_reads_and_edits_in_source_order() {
    use crate::detectors::codex_tests::{exec, in_window, replay};
    let read = "await fs.readFile('a.rs')";
    let cat = "await tools.exec_command({cmd: 'cat a.rs'})";
    for (reader, writer, before, after) in [
        (read, "fs.writeFileSync('a.rs', v)", 0, 1),
        (cat, "fs.writeFile('a.rs', v)", 0, 1),
        (read, "tools.apply_patch('*** Update File: a.rs')", 0, 1),
        (read, "tools.exec_command({cmd: 'touch a.rs'})", 0, 1),
        (read, "fs.writeFileSync('b.rs', v)", 1, 1),
        (cat, "fs.writeFile(target, v)", 0, 0),
        (read, "fs.appendFile('a.rs', v)", 0, 1),
        (cat, "fs.appendFileSync('b.rs', v)", 1, 1),
        (read, "fs.appendFileSync(target, v)", 0, 0),
    ] {
        for (first, second, n) in [(reader, writer, before), (writer, reader, after)] {
            let mut d = Rereads::default();
            let cell = format!("{first}; {second}");
            replay(&mut d, &in_window(&[exec("a", &cell), exec("b", reader)]));
            assert_eq!(
                table_cells(&d, "By agent and scope", &["reads", "unchanged_rereads"]),
                json!([[2, n]]),
                "{cell}"
            );
        }
    }

    let mut d = Rereads::default();
    let cell = format!("{read}; fs.writeFileSync('a.rs', v); {read}; {read}");
    replay(&mut d, &in_window(&[exec("a", &cell)]));
    assert_eq!(
        table_cells(&d, "By agent and scope", &["reads", "unchanged_rereads"]),
        json!([[3, 1]])
    );
}

#[test]
fn a_read_inside_the_writing_call_runs_before_the_write() {
    use crate::detectors::codex_tests::{exec, in_window, replay};
    let read = "fs.readFileSync('a.rs', 'utf8')";
    for (cell, n) in [
        (
            format!("fs.writeFileSync('a.rs', {read}.replace('(', `)`))"),
            0,
        ),
        (
            format!("fs.writeFileSync('b.rs', (v)); fs.writeFileSync('a.rs', f({read}))"),
            0,
        ),
        (format!("fs.writeFileSync('a.rs', (v) + {read})"), 0),
        (format!("fs.writeFileSync('b.rs', f({read}))"), 1),
        (format!("fs.writeFileSync('a.rs', v), {read}"), 1),
    ] {
        let mut d = Rereads::default();
        replay(&mut d, &in_window(&[exec("a", &cell), exec("b", read)]));
        assert_eq!(
            table_cells(&d, "By agent and scope", &["reads", "unchanged_rereads"]),
            json!([[2, n]]),
            "{cell}"
        );
    }
}

#[test]
fn a_read_before_an_edit_counts_as_a_revert_only_in_that_order() {
    use crate::detectors::codex_tests::{exec, in_window, replay};
    let read = "await tools.exec_command({cmd: 'cat a.rs'})";
    let edit = "await fs.appendFile('a.rs', text)";
    for (first, second, cycles) in [(read, edit, 1), (edit, read, 0)] {
        let mut d = Rereads::default();
        let lines = [
            exec("a", &format!("{edit}; {read}")),
            json!({"type": "compacted"}).to_string(),
            exec("b", &format!("{first}; {second}")),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output",
                "call_id":"b", "output":"abcde"}})
            .to_string(),
        ];
        replay(&mut d, &in_window(&lines));
        assert_eq!(
            table_cells(
                &d,
                "Compaction health",
                &["churn_rereads", "churn_reedits", "revert_cycles"]
            ),
            json!([[1, 1, cycles]])
        );
        assert_eq!(
            table_cells(
                &d,
                "By agent and scope",
                &["reads", "rereads", "reread_chars"]
            ),
            json!([[2, 1, 5]])
        );
    }
}

#[test]
fn tools_must_be_a_whole_js_identifier() {
    for cell in [
        "_tools.other({})",
        "$tools.other({})",
        "mytools.other({})",
        "πtools.other({})",
        "a\u{301}tools.other({})",
        "a\u{200c}tools.other({})",
        "a\u{200d}tools.other({})",
        "πexec_command(opts)",
        "toolsπ.other({})",
        "result.tools.map(x => x.name)",
        "result?.tools.map(x => x.name)",
        "result. /* member */ tools.map(x => x.name)",
        "result.toolstools.map(x => x.name)",
    ] {
        assert_cell_rereads(cell, 1);
    }
    assert_cell_rereads("tools.π({})", 0);
    assert_cell_rereads("[...tools.other({})]", 0);
    assert_cell_rereads("\u{feff}tools.other({})", 0);
    assert_cell_rereads("tools.exec_command({π: 1, cmd: 'pwd'})", 1);
    assert_cell_rereads("tools.other({})", 0);
}

#[test]
fn command_options_end_at_the_argument_boundary() {
    assert_cell_rereads("tools.exec_command({cmd: 'pwd'} && opts)", 0);
    assert_cell_rereads("exec_command({cmd: 'pwd', workdir} /* note */ || opts)", 0);
    assert_cell_rereads("exec_command({cmd: 'pwd'} /* note */, signal)", 1);
}

#[test]
fn only_the_command_needs_a_single_literal() {
    assert_cell_rereads(
        "tools.exec_command({cmd:'pwd', yield_time_ms: limits['shell']})",
        1,
    );
    assert_cell_rereads("exec_command({dir: dirs[index], cmd:'pwd'})", 1);
    assert_cell_rereads("exec_command({cmd:'pwd', n: limits['}'], ...opts})", 0);
    assert_cell_rereads(
        "tools.exec_command({cmd: 'pwd', yield_time_ms: (60000 / 2)})",
        1,
    );
    assert_cell_rereads("exec_command({n: ((a, b) / 2), cmd: 'pwd'})", 1);
    assert_cell_rereads("exec_command({cmd:'pwd', n: (a, b), ...opts})", 0);
    assert_cell_rereads("exec_command({cmd:'pwd', n: (1})", 0);
    assert_cell_rereads("exec_command({cmd:'pwd', n: 1)})", 0);
    assert_cell_rereads("tools.exec_command({cmd: 'pwd', workdir: dir ?? '.'})", 1);
    assert_cell_rereads("exec_command({workdir: 'src/' + dir, cmd: 'pwd'})", 1);
    assert_cell_rereads("exec_command({cmd: 'pwd', dir: base ?? '})', ...opts})", 0);
    assert_cell_rereads("exec_command({cmd: 'pwd', dir: 'broken})", 0);
    assert_cell_rereads("exec_command({cmd: dir ?? 'pwd'})", 0);
}

#[test]
fn comments_in_command_options_are_not_delimiters() {
    assert_cell_rereads(
        "tools.exec_command({cmd:'pwd', yield_time_ms: 1000 / 2})",
        1,
    );
    assert_cell_rereads("tools.exec_command({cmd:'pwd', n: 10 /* } */})", 1);
    assert_cell_rereads(
        "tools.exec_command({cmd:'pwd', yield_time_ms: 60000 /* ms */ / 2})",
        1,
    );
    assert_cell_rereads(
        "tools.exec_command({cmd:'pwd', n: 12 / /* , } */ 2, ...opts})",
        0,
    );
    assert_cell_rereads(
        "tools.exec_command({cmd: 'pwd', yield_time_ms: 10 /* } */, ...opts})",
        0,
    );
    assert_cell_rereads(
        "tools.exec_command({cmd: 'pwd', workdir: /* root */ 'src'})",
        1,
    );
    assert_cell_rereads("exec_command({n: 1 // },\n, cmd: 'pwd'})", 1);
}

#[test]
fn quoted_keys_cannot_hide_command_overrides() {
    assert_cell_rereads("tools.exec_command({cmd:'pwd', 'x})':0, ...opts})", 0);
    assert_cell_rereads("tools.exec_command({cmd:'pwd', 'x})':0})", 1);
    assert_cell_rereads(r"exec_command({cmd:'pwd', '\x63md': other})", 0);
    assert_cell_rereads("exec_command({cmd:'pwd', 'broken})", 0);
}

#[test]
fn line_comments_end_at_js_line_terminators() {
    for sep in ["\r", "\n", "\r\n", "\u{2028}", "\u{2029}"] {
        assert_cell_rereads(
            &format!("tools.exec_command({{cmd:'pwd', n:1 // }}{sep}, ...opts\n}})"),
            0,
        );
        assert_cell_rereads(&format!("// note{sep}tools.other({{}})"), 0);
        assert_cell_rereads(
            &format!("exec_command({{cmd:'pwd', n:1 // ignored{sep}}})"),
            1,
        );
    }
}

#[test]
fn only_a_single_whole_literal_resolves_a_codex_command() {
    for cmd in [
        "{cmd: 'pwd', cmd: 'ls'}",
        "{cmd: 'pwd', ...options}",
        "{cmd: 'pwd', [field]: replacement}",
        "{cmd: 'pwd', env: {a: 1}, cmd: other}",
        "{cmd: 'pwd' + flags}",
        "{cmd: 'pwd'.trim()}",
        "{cmd: 'pwd'",
        "{cmd: 'pwd",
        "{cmd: 'pwd', n: 1",
        "{cmd: 'pwd', n: }",
        "{cmd: 'pwd', incomplete",
        "{cmd: 'pwd', invalid + 1}",
        "{cmd: 'pwd', cmd}",
        "{n: 1}",
        "{}",
    ] {
        assert_cell_rereads(&format!("exec_command({cmd})"), 0);
    }
    assert_cell_rereads("exec_command({cmd: 'pwd', yield_time_ms: 10,})", 1);
    assert_cell_rereads("exec_command({n: 1, cmd: 'pwd'})", 1);
    assert_cell_rereads("tools.exec_command({cmd: 'pwd', yield_time_ms})", 1);
    assert_cell_rereads("tools.exec_command({workdir, cmd: 'pwd'})", 1);
    assert_cell_rereads(
        "tools.exec_command({cmd: 'pwd', workdir /* repo root */})",
        1,
    );
    assert_cell_rereads("tools.exec_command({cmd /* x */: 'touch x'})", 0);
    assert_cell_rereads("tools.exec_command(/* note */ {cmd: 'pwd'})", 1);
    assert_cell_rereads("tools.exec_command({/*a*/cmd: 'pwd' /*b*/, /*c*/})", 1);
    assert_cell_rereads("tools.exec_command({cmd: /* note */ 'touch f'})", 0);
    assert_cell_rereads(&"tools.exec_command({cmd});".repeat(2_000), 0);
}

#[test]
fn an_uncertain_cell_still_counts_reads_but_cannot_establish_unchanged_ones() {
    use crate::detectors::codex_tests::{exec, in_window, replay};
    let mut d = Rereads::default();
    let cat = "tools.exec_command({cmd: 'cat src/names.rs'}); fs.readFile('other.rs')";
    let mixed = format!("{cat}; tools.other({{}}); {cat}");
    replay(
        &mut d,
        &in_window(&[exec("a", cat), exec("b", &mixed), exec("c", cat)]),
    );
    assert_eq!(
        table_cells(&d, "By agent and scope", &["reads", "unchanged_rereads"]),
        json!([[8, 0]])
    );
}

#[test]
fn cd_sed_ei_case_and_dot_slash_normalisation_govern_unchanged_rereads() {
    // Changing directory clears prior relative reads; sed -Ei clears state.
    assert_eq!(
        unchanged(&["cat a.rs", "cd ../other", "cat a.rs"]),
        json!([[0, 0]])
    );
    assert_eq!(
        unchanged(&["cat a.rs", "sed -Ei 's/a/b/' a.rs", "cat a.rs"]),
        json!([[0, 0]])
    );
    // POSIX paths stay case-sensitive whilst leading ./ normalises away.
    assert_eq!(
        unchanged(&["read /repo/README.md", "read /repo/readme.md"]),
        json!([[0, 0]])
    );
    assert_eq!(
        unchanged(&["read ./src/A.rs", "read src/A.rs"]),
        json!([[0, 1]])
    );
    // Windows drive and MSYS /c/ forms match case-insensitively.
    assert_eq!(
        unchanged(&[r"read C:\Repo\A.rs", "read /c/repo/a.rs"]),
        json!([[0, 1]])
    );
}
