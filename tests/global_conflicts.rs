//! Declared conflicts between global options hold wherever the options stand.
//!
//! A global option may come before or after the subcommand, and clap checks a declared
//! conflict only when both options stand on the same side. These tests walk every
//! conflict declared on the command, so a new one is covered without a new test.

use std::process::Command;

use bigsister::cli::{Cli, parse_from};
use clap::error::ErrorKind;
use clap::{Arg, CommandFactory};

/// An example value that every global option that takes one accepts.
fn value_for(arg: &Arg) -> &'static str {
    match arg.get_id().as_str() {
        "usd_per_mtok" | "min_files" => "1",
        "fail_on" => "x=1",
        _ => "x",
    }
}

/// `arg` as it is typed: the flag, and a value if it takes one.
fn typed(arg: &Arg) -> Vec<String> {
    let mut words = vec![format!("--{}", arg.get_long().expect("long flag"))];
    if arg.get_action().takes_values() {
        words.push(value_for(arg).to_owned());
    }
    words
}

/// Every declared conflict as `(arg, other)`, in the order declared.
fn declared_conflicts() -> Vec<(Arg, Arg)> {
    let command = Cli::command();
    let mut pairs = Vec::new();
    for arg in command.get_arguments() {
        for other in command.get_arg_conflicts_with(arg) {
            pairs.push((arg.clone(), other.clone()));
        }
    }
    pairs
}

/// The 4 ways to type `a` and `b` with the subcommand `all`: both before it, both after
/// it, and one on each side in each order.
fn placements(a: &Arg, b: &Arg) -> Vec<(&'static str, Vec<String>)> {
    let (a, b) = (typed(a), typed(b));
    let all = || vec!["all".to_owned()];
    let join = |parts: &[Vec<String>]| {
        let mut words = vec!["bigsister".to_owned()];
        words.extend(parts.iter().flatten().cloned());
        words
    };
    vec![
        ("both before", join(&[a.clone(), b.clone(), all()])),
        ("both after", join(&[all(), a.clone(), b.clone()])),
        ("a before, b after", join(&[a.clone(), all(), b.clone()])),
        ("b before, a after", join(&[b, all(), a])),
    ]
}

#[test]
fn every_declared_conflict_is_refused_on_either_side() {
    let pairs = declared_conflicts();
    assert!(pairs.len() >= 26, "walked only {} conflicts", pairs.len());
    for (a, b) in &pairs {
        for (place, words) in placements(a, b) {
            let refused = parse_from(&words).expect_err(&format!("{place}: {words:?}"));
            assert_eq!(refused.kind(), ErrorKind::ArgumentConflict, "{words:?}");
            assert!(
                refused.to_string().contains("cannot be used with"),
                "{words:?}: {refused}"
            );
        }
    }
}

#[test]
fn every_declared_conflict_involves_a_global_option() {
    for (a, b) in declared_conflicts() {
        assert!(a.is_global_set() && b.is_global_set(), "{a} with {b}");
    }
}

/// `requires`, `required_unless_present` and groups on global options are not walked
/// above, so declaring one needs an enforcement and a test of its own.
#[test]
fn no_group_is_declared_on_the_command() {
    assert_eq!(Cli::command().get_groups().count(), 0);
}

#[test]
fn options_that_do_not_conflict_still_go_together() {
    for args in [
        &["bigsister", "--json", "all", "--json"][..],
        &["bigsister", "--sample", "all"],
        &["bigsister", "--sample", "all", "--json"],
        &["bigsister", "--json", "all", "--sample"],
        &["bigsister", "--since", "1d", "all", "--claude-root", "x"],
        &[
            "bigsister",
            "--claude-root",
            "x",
            "all",
            "--codex-root",
            "y",
        ],
        &["bigsister", "--csv", "all", "--prices", "p.json"],
        &["bigsister", "--prices", "p.json", "all", "--json"],
    ] {
        assert!(parse_from(args).is_ok(), "{args:?}");
    }
}

#[test]
fn a_default_since_does_not_conflict_with_sample() {
    for args in [
        ["bigsister", "--sample", "all"],
        ["bigsister", "all", "--sample"],
    ] {
        assert!(parse_from(args).expect("parses").sample, "{args:?}");
    }
}

#[test]
fn the_binary_exits_2_with_a_usage_error_for_opposite_sides() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigsister"))
        .args(["--json", "all", "--csv"])
        .output()
        .expect("runs");
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("error: the argument '--csv' cannot be used with '--json'"));
}

#[test]
fn zz_probe_clap_alone() {
    let mut missed = std::collections::BTreeMap::<String, Vec<&str>>::new();
    for (a, b) in declared_conflicts() {
        for (place, words) in placements(&a, &b) {
            if Cli::command().try_get_matches_from(&words).is_ok() {
                missed
                    .entry(format!("{} / {}", a.get_id(), b.get_id()))
                    .or_default()
                    .push(place);
            }
        }
    }
    for (pair, places) in &missed {
        println!("MISSED {pair}: {places:?}");
    }
    println!("MISSED-PAIRS {}", missed.len());
}
