use super::*;

#[test]
fn safe_labels_and_branches_reject_unsafe_text() {
    assert_eq!(safe_label("claude-desktop"), "claude-desktop");
    assert_eq!(safe_label("secret value"), "(other)");
    assert_eq!(safe_label(""), "(other)");
    assert_eq!(safe_branch("ryan/live-sessions"), "ryan/live-sessions");
    assert_eq!(safe_branch("bad branch/name"), "(other)");
    assert_eq!(safe_branch("feat/(other)"), "(other)");
    assert_eq!(safe_branch(""), "(other)");
    assert_eq!(State::Live.name(), "live");
    assert_eq!(State::CutOff.name(), "cut off");
    assert_eq!(State::Unknown.name(), "unknown");
    assert_eq!(State::Idle.name(), "idle");
}

#[test]
fn codex_limit_window_formatting() {
    for (mins, expected) in [
        (Some(10080), "7-day"),
        (Some(300), "300-minute"),
        (None, "current"),
    ] {
        let lim = CodexLimit {
            used_percent: 42.0,
            window_minutes: mins,
            resets_at: None,
            at: None,
        };
        let mut sum = Vec::new();
        let mut notes = Vec::new();
        report::add_codex_limit_summary(&mut sum, &mut notes, &lim);
        assert!(notes[0].contains(expected), "{}", notes[0]);
    }
}

#[test]
fn list_jsonl_ts_and_helpers_handle_edges() {
    let dir = std::env::temp_dir().join(format!("bigsister-live-u-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let note = dir.join("note.txt");
    std::fs::write(&note, "x").unwrap();
    std::fs::write(dir.join("old.jsonl"), "{}\n").unwrap();

    let (mut found, mut warnings) = (Vec::new(), Vec::new());
    assert!(
        list_jsonl(
            &dir.join("missing"),
            SystemTime::UNIX_EPOCH,
            &mut found,
            &mut warnings
        )
        .is_empty()
    );
    assert!(warnings.is_empty());
    assert!(list_jsonl(&note, SystemTime::UNIX_EPOCH, &mut found, &mut warnings).is_empty());
    assert_eq!(warnings.len(), 1);
    let future = SystemTime::now() + Duration::from_secs(3600);
    assert!(list_jsonl(&dir, future, &mut found, &mut warnings).is_empty());
    assert!(found.is_empty());
    assert!(list_jsonl(&dir, SystemTime::UNIX_EPOCH, &mut found, &mut warnings).is_empty());
    assert_eq!(found.len(), 1);

    assert_eq!(
        ts_to_sys(Timestamp::from_second(-5).unwrap()),
        SystemTime::UNIX_EPOCH
    );
    let mut sessions = vec![Session::new(
        Agent::Claude,
        Path::new("s1.jsonl"),
        SystemTime::UNIX_EPOCH,
    )];
    annotate_claude_processes(&mut sessions, None, None, &mut warnings);
    assert_eq!(sessions[0].process.is_none(), cfg!(windows));
    annotate_claude_processes(&mut sessions, None, Some(&dir), &mut warnings);
    assert_eq!(sessions[0].process, Some(registry::Process::Unknown));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matches_jsonl_session_handles_subagents_stems_and_rollout_uuids() {
    let cases = [
        (LiveAgent::Claude, "/a/s1.jsonl", "s1", true),
        (LiveAgent::Claude, "/a/agent-s1.jsonl", "s1", true),
        (LiveAgent::Claude, "/a/other-s1.jsonl", "s1", false),
        (LiveAgent::Claude, "/a/s1.txt", "s1", false),
        (
            LiveAgent::Codex,
            "/a/rollout-2026-11-03T07-00-00-01a10000-0001.jsonl",
            "01a10000-0001",
            true,
        ),
        (
            LiveAgent::Codex,
            "/a/rollout-2026-11-03T07-00-00-01a10000-0001.jsonl",
            "rollout-2026-11-03T07-00-00-01a10000-0001",
            true,
        ),
        (
            LiveAgent::Codex,
            "/a/rollout-2026-11-03T07-00-00-01a10000-0001.jsonl",
            "0001",
            false,
        ),
        (LiveAgent::Antigravity, "/a/transcript.jsonl", "any", true),
    ];
    for (agent, p, id, ok) in cases {
        assert_eq!(matches_jsonl_session(agent, Path::new(p), id), ok, "{p}");
    }
}

#[test]
fn resolve_live_roots_handles_defaults_missing_and_home_none() {
    use clap::Parser;
    let home = std::env::temp_dir().join(format!("bigsister-live-h-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let home_str = home.to_string_lossy().into_owned();

    let cli = Cli::parse_from(["bigsister", "live"]);
    assert!(resolve_live_roots(&cli, Some(&home_str), true, true).is_err());
    let (roots, skipped) = resolve_live_roots(&cli, Some(&home_str), false, true).unwrap();
    assert!(roots.is_empty());
    assert_eq!(skipped.len(), 4);
    let (_, skipped_str) = resolve_live_roots(&cli, Some(&home_str), false, false).unwrap();
    assert_eq!(skipped_str.len(), 2);
    let (roots_none, skipped_none) = resolve_live_roots(&cli, None, true, true).unwrap();
    assert!(roots_none.is_empty() && skipped_none.is_empty());

    let one = Cli::parse_from(["bigsister", "--agent", "claude", "live"]);
    assert!(resolve_live_roots(&one, Some(&home_str), true, true).is_err());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn scan_live_preserves_multi_root_and_filtered_antigravity_children() {
    let dir = std::env::temp_dir().join(format!("bigsister-live-agm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (r1, r2) = (dir.join("r1"), dir.join("r2"));
    for rel in [
        "r1/p1/.system_generated/logs",
        "r1/p1/.system_generated/subagents",
        "r1/c1/.system_generated/logs",
        "r2/p2/.system_generated/logs",
    ] {
        std::fs::create_dir_all(dir.join(rel)).unwrap();
    }
    for rel in [
        "r1/p1/.system_generated/logs/transcript.jsonl",
        "r1/c1/.system_generated/logs/transcript.jsonl",
        "r2/p2/.system_generated/logs/transcript.jsonl",
    ] {
        std::fs::write(dir.join(rel), "{}\n").unwrap();
    }
    std::fs::write(
        r1.join("p1/.system_generated/subagents/c1.json"),
        r#"{"conversationId":"c1"}"#,
    )
    .unwrap();

    let roots = vec![(LiveAgent::Antigravity, r1), (LiveAgent::Antigravity, r2)];
    let now = SystemTime::now();
    let (all, _, _) = scan_live(&roots, SystemTime::UNIX_EPOCH, None, None, None, now);
    let c1 = all.iter().find(|s| s.id == "c1").expect("c1");
    assert_eq!(c1.parent.as_deref(), Some("p1"));
    let (one, stats, _) = scan_live(&roots, SystemTime::UNIX_EPOCH, Some("p1"), None, None, now);
    assert_eq!(
        (one.len(), one[0].id.as_str(), stats[0].files),
        (1, "p1", 1)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scan_live_records_unreadable_transcript_warning() {
    let dir = std::env::temp_dir().join(format!("bigsister-live-ur-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let file = proj.join("locked.jsonl");
    std::fs::write(&file, "{}\n").unwrap();

    #[cfg(windows)]
    let _lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let roots = vec![(LiveAgent::Claude, dir.clone())];
    let (sessions, stats, warnings) = scan_live(
        &roots,
        SystemTime::UNIX_EPOCH,
        None,
        None,
        None,
        SystemTime::now(),
    );
    #[cfg(windows)]
    drop(_lock);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(sessions.is_empty());
    assert_eq!(stats[0].unreadable, 1);
    assert!(
        warnings
            .iter()
            .any(|w| w.starts_with("cannot read transcript:"))
    );
}
