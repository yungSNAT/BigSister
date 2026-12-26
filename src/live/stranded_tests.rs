use super::*;

#[test]
fn parses_porcelain_v2_and_path_containment() {
    let raw = [
        "# branch.head feature/test",
        "# branch.upstream origin/feature/test",
        "# branch.ab +2 -0",
        "1 M. N... 100644 100644 100644 a b src/a.rs",
        "? untracked.txt",
        "u UU N... 100644 100644 100644 100644 a b c conflict.rs",
        "",
    ]
    .join("\0")
    .into_bytes();
    let status = parse_status(&raw);
    assert_eq!(status.branch.as_deref(), Some("feature/test"));
    assert!(!status.unborn);
    assert!(status.has_upstream);
    assert_eq!(status.ahead, 2);
    assert_eq!(status.dirty, ["src/a.rs", "untracked.txt", "conflict.rs"]);

    let detached = b"# branch.head (detached)\0";
    assert_eq!(parse_status(detached).branch, None);
    let unborn = b"# branch.oid (initial)\0# branch.head main\0";
    assert!(parse_status(unborn).unborn);
    let gone = b"# branch.head feat\0# branch.upstream origin/feat\0";
    assert!(!parse_status(gone).has_upstream);
    let bad_ab = b"# branch.head feat\0# branch.upstream origin/feat\0# branch.ab +x -0\0";
    assert!(!parse_status(bad_ab).has_upstream);
    assert!(dirty_entry("# branch.oid 123").is_none());

    assert!(path_inside("/work/repo/sub", "/work/repo"));
    assert!(path_inside("/work/repo", "/work/repo"));
    assert!(!path_inside("/work/repo2", "/work/repo"));
    assert_eq!(clean_path(Path::new("./a/b/../d")), PathBuf::from("a/d"));
    assert_eq!(
        clean_path(Path::new("../../a/../b")),
        PathBuf::from("../../b")
    );
    assert_eq!(clean_path(Path::new("a/../../b")), PathBuf::from("../b"));
    assert_eq!(clean_path(Path::new("/../a")), PathBuf::from("/a"));
}

#[test]
fn walk_and_table_cover_depth_skip_broken_git_and_detached_branch() {
    let dir = std::env::temp_dir().join(format!("bigsister-str-u-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("target/nested")).unwrap();
    fs::create_dir_all(dir.join("a/b/c/d")).unwrap();
    fs::create_dir_all(dir.join("fake-repo/.git/worktrees/broken")).unwrap();
    fs::create_dir_all(dir.join("fake-repo/.git/worktrees/rel")).unwrap();
    fs::create_dir_all(dir.join("fake-repo/.git/worktrees/stale")).unwrap();
    fs::create_dir_all(dir.join("rel-wt")).unwrap();
    fs::write(
        dir.join("fake-repo/.git/worktrees/rel/gitdir"),
        "../../../../rel-wt/.git\n",
    )
    .unwrap();
    fs::write(
        dir.join("fake-repo/.git/worktrees/stale/gitdir"),
        "../../../../missing-wt/.git\n",
    )
    .unwrap();
    let reg = dir.join("not-a-dir");
    fs::write(&reg, "x").unwrap();

    let mut found = BTreeSet::new();
    walk(&reg, 0, &mut found);
    assert!(found.is_empty());

    let trees = discover(&[dir.join("missing-root"), dir.clone()]);
    assert_eq!(trees.len(), 2);
    assert!(inspect_tree(&trees[0], &[]).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn newest_dirty_time_handles_deleted_files_and_missing_parents() {
    let dir = std::env::temp_dir().join(format!("bigsister-str-dt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    assert!(newest_dirty_time(&dir, &["deleted.txt".to_owned()]).is_some());
    assert!(newest_dirty_time(&dir, &["gone-sub/deleted.txt".to_owned()]).is_none());
    let _ = fs::remove_dir_all(&dir);
}

fn sample_tree(name: &str, branch: Option<&str>, dirty: usize, push_status: PushStatus) -> Tree {
    Tree {
        path: PathBuf::from("work").join(name),
        branch: branch.map(str::to_owned),
        dirty,
        push_status,
        newest_change: None,
        attended: false,
    }
}

#[test]
fn unattended_table_renders_known_and_unknown_push_status() {
    let t = sample_tree("detached", None, 1, PushStatus::Known(0));
    let unknown = sample_tree("no-remote", Some("feat/bad+name"), 0, PushStatus::NoRemote);
    let failed = sample_tree("broken-ref", Some("main"), 0, PushStatus::Unknown);
    let mut opts = Opts {
        limit: 10,
        paths: true,
        by_branch: true,
        ..Opts::default()
    };
    let tbl = unattended_table(&[&t, &unknown, &failed], Timestamp::now(), &opts);
    assert_eq!(
        (
            &tbl.rows[0][1],
            &tbl.rows[0][3],
            &tbl.rows[0][4],
            &tbl.rows[0][5]
        ),
        (&Value::Null, &json!(0), &json!("known"), &json!(false))
    );
    assert_eq!(
        (
            &tbl.rows[1][1],
            &tbl.rows[1][3],
            &tbl.rows[1][4],
            &tbl.rows[1][5]
        ),
        (
            &json!("(other)"),
            &Value::Null,
            &json!("unknown"),
            &json!(true)
        )
    );
    assert_eq!(
        (&tbl.rows[2][3], &tbl.rows[2][4], &tbl.rows[2][5]),
        (&Value::Null, &json!("unknown"), &json!(false))
    );
    opts.by_branch = false;
    assert_eq!(
        unattended_table(&[&t], Timestamp::now(), &opts).rows[0].len(),
        7
    );
}

fn run_git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
}

fn init_committed(dir: &Path, branch: &str) {
    fs::create_dir_all(dir).unwrap();
    run_git_ok(dir, &["init", "-b", branch]);
    run_git_ok(dir, &["config", "user.name", "Test"]);
    run_git_ok(dir, &["config", "user.email", "test@example.com"]);
    run_git_ok(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("file.txt"), "data\n").unwrap();
    run_git_ok(dir, &["add", "file.txt"]);
    run_git_ok(dir, &["commit", "-m", "first"]);
}

#[test]
fn push_status_distinguishes_no_remote_broken_refs_unborn_and_synced() {
    let dir = std::env::temp_dir().join(format!("bigsister-str-ps-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);

    let unborn = dir.join("unborn");
    fs::create_dir_all(&unborn).unwrap();
    run_git_ok(&unborn, &["init"]);
    let t_unborn = inspect_tree(&unborn, &[]).unwrap();
    assert_eq!(t_unborn.push_status, PushStatus::Known(0));
    assert_eq!(t_unborn.dirty, 0);
    let mut unborn_newest = None;
    assert_eq!(
        check_unpushed(&unborn, &mut unborn_newest),
        PushStatus::NoRemote
    );
    assert!(unborn_newest.is_none());

    let local = dir.join("clean-local");
    init_committed(&local, "main");
    let t_local = inspect_tree(&local, &[]).unwrap();
    assert_eq!(t_local.push_status, PushStatus::NoRemote);
    assert_eq!(t_local.dirty, 0);
    assert!(t_local.newest_change.is_some());

    let sha = String::from_utf8(run_git(&local, &["rev-parse", "HEAD"]).unwrap()).unwrap();
    let refs_dir = local.join(".git/refs/remotes/origin");
    fs::create_dir_all(&refs_dir).unwrap();
    fs::write(
        refs_dir.join("broken"),
        "0000000000000000000000000000000000000001\n",
    )
    .unwrap();
    let t_fer_err = inspect_tree(&local, &[]).unwrap();
    assert_eq!(t_fer_err.push_status, PushStatus::Unknown);
    assert!(t_fer_err.newest_change.is_some());

    fs::remove_file(refs_dir.join("broken")).unwrap();
    fs::write(refs_dir.join("main"), &sha).unwrap();
    fs::write(
        refs_dir.join("zzz-broken"),
        "0000000000000000000000000000000000000001\n",
    )
    .unwrap();
    let t_rl_err = inspect_tree(&local, &[]).unwrap();
    assert_eq!(t_rl_err.push_status, PushStatus::Unknown);
    assert!(t_rl_err.newest_change.is_some());

    fs::remove_file(refs_dir.join("zzz-broken")).unwrap();
    let t_synced = inspect_tree(&local, &[]).unwrap();
    assert_eq!(t_synced.push_status, PushStatus::Known(0));

    // Level with an upstream on a remote, whatever another remote-tracking ref holds.
    run_git_ok(&local, &["config", "remote.origin.url", "elsewhere"]);
    let refspec = "+refs/heads/*:refs/remotes/origin/*";
    run_git_ok(&local, &["config", "remote.origin.fetch", refspec]);
    run_git_ok(&local, &["branch", "--set-upstream-to=origin/main"]);
    fs::write(refs_dir.join("empty"), "").unwrap();
    let t_level = inspect_tree(&local, &[]).unwrap();
    assert_eq!(t_level.push_status, PushStatus::Known(0));
    fs::remove_file(refs_dir.join("empty")).unwrap();

    // Level with a local upstream branch, but its commit is on no remote.
    run_git_ok(&local, &["commit", "--allow-empty", "-m", "second"]);
    run_git_ok(&local, &["checkout", "-b", "topic", "--track", "main"]);
    let t_topic = inspect_tree(&local, &[]).unwrap();
    assert_eq!(t_topic.push_status, PushStatus::Known(1));

    let _ = fs::remove_dir_all(&dir);
}

/// `log.showSignature` in a repository's config would have `log` run the program its
/// `gpg.program` names, here one that leaves a file behind.
#[test]
fn a_repository_s_signature_program_is_not_run() {
    let dir = std::env::temp_dir().join(format!("bigsister-str-sig-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    init_committed(&dir, "main");
    let signed = String::from_utf8(run_git(&dir, &["cat-file", "commit", "HEAD"]).unwrap())
        .unwrap()
        .replacen(
            "\n\n",
            "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n eA==\n -----END PGP SIGNATURE-----\n\n",
            1,
        );
    fs::write(dir.join("signed"), signed).unwrap();
    let id = run_git(&dir, &["hash-object", "-t", "commit", "-w", "signed"]).unwrap();
    let id = String::from_utf8(id).unwrap();
    run_git_ok(&dir, &["reset", "--soft", id.trim()]);
    let ran = dir.join("ran");
    let program = dir.join("gpg.sh");
    fs::write(
        &program,
        "#!/bin/sh\n: > \"$(dirname \"$0\")/ran\"\nexit 1\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let program = program.to_string_lossy().replace('\\', "/");
    run_git_ok(&dir, &["config", "gpg.program", &program]);
    run_git_ok(&dir, &["config", "log.showSignature", "true"]);
    run_git_ok(&dir, &["log", "-1"]);
    assert!(ran.exists(), "the fixture's program runs in a plain log");

    fs::remove_file(&ran).unwrap();
    let tree = inspect_tree(&dir, &[]).unwrap();
    assert!(tree.newest_change.is_some());
    assert!(!ran.exists(), "the signature program is not run");
    let _ = fs::remove_dir_all(&dir);
}

/// Git fetches an object a partial clone lacks once it needs one, as to tell whether a
/// staged deletion and addition are a rename, or how a changed file's lines should end.
#[test]
fn a_partial_clone_s_missing_objects_are_not_fetched() {
    let dir = std::env::temp_dir().join(format!("bigsister-str-lazy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let source = dir.join("source");
    init_committed(&source, "main");
    run_git_ok(&source, &["config", "uploadpack.allowFilter", "true"]);
    run_git_ok(
        &source,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    let path = source.to_string_lossy().replace('\\', "/");
    let url = format!("file:///{}", path.trim_start_matches('/'));
    let clone = ["clone", "--filter=blob:none", "--no-checkout", &url, "part"];
    run_git_ok(&dir, &clone);
    let part = dir.join("part");
    fs::write(part.join("moved.txt"), "data\nmore\n").unwrap();
    run_git_ok(&part, &["add", "moved.txt"]);
    let missing = || {
        let args = ["rev-list", "--objects", "--missing=print", "HEAD"];
        let objects = String::from_utf8(run_git(&part, &args).unwrap()).unwrap();
        objects.lines().filter(|line| line.starts_with('?')).count()
    };
    assert_eq!(missing(), 1, "the clone lacks file.txt's content");
    let tree = inspect_tree(&part, &[]).expect("the tree is still read");
    assert_eq!((tree.dirty, tree.push_status), (2, PushStatus::Known(0)));
    assert_eq!(missing(), 1, "nothing is fetched");

    run_git_ok(&part, &["reset"]);
    run_git_ok(&part, &["config", "core.autocrlf", "true"]);
    fs::write(part.join("file.txt"), "changed\r\n").unwrap();
    let _ = inspect_tree(&part, &[]);
    assert_eq!(missing(), 1, "nothing is fetched to compare line endings");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn has_unc_or_device_prefix_rejects_mixed_and_nt_prefixes() {
    for bad in [
        r"\\nonexistent.invalid\share\repo\.git",
        "//nonexistent.invalid/share/repo/.git",
        r"\/nonexistent.invalid\share\repo\.git",
        r"/\nonexistent.invalid/share/repo/.git",
        r"\\?\C:\nonexistent\repo\.git",
        r"\\.\pipe\nonexistent\.git",
        r"\??\C:\nonexistent\repo\.git",
        "/??/C:/nonexistent/repo/.git",
    ] {
        assert!(has_unc_or_device_prefix(bad), "{bad}");
    }
    assert!(!has_unc_or_device_prefix("../../../../rel-wt/.git"));
}

#[test]
fn linked_worktrees_skips_unc_device_and_external_gitdir_targets() {
    let dir = std::env::temp_dir().join(format!("bigsister-str-ext-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("root");
    let repo1 = root.join("repo1");
    let repo2 = dir.join("outside").join("repo2");
    init_committed(&repo1, "main");
    init_committed(&repo2, "secret");

    let wt = repo1.join(".git/worktrees");
    for (name, target) in [
        ("ext", repo2.join(".git").display().to_string()),
        ("unc", r"\\nonexistent.invalid\share\repo\.git".to_owned()),
        (
            "unc_slash",
            "//nonexistent.invalid/share/repo/.git".to_owned(),
        ),
        ("verbatim", r"\\?\C:\nonexistent\repo\.git".to_owned()),
        ("device", r"\\.\pipe\nonexistent\.git".to_owned()),
        (
            "mixed_bs",
            r"\/nonexistent.invalid\share\repo\.git".to_owned(),
        ),
        (
            "mixed_fs",
            r"/\nonexistent.invalid/share/repo/.git".to_owned(),
        ),
        ("nt_bs", r"\??\C:\nonexistent\repo\.git".to_owned()),
        ("nt_fs", "/??/C:/nonexistent/repo/.git".to_owned()),
        ("dup_dot", format!("{}/../repo1/.git", repo1.display())),
        ("empty", String::new()),
    ] {
        fs::create_dir_all(wt.join(name)).unwrap();
        fs::write(wt.join(name).join("gitdir"), format!("{target}\n")).unwrap();
    }

    let discovered = discover(&[root]);
    assert_eq!(discovered, vec![repo1]);
    let _ = fs::remove_dir_all(&dir);
}
