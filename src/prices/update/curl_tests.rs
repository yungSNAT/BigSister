//! The `curl` run: its fixed arguments, where `curl` is found and how its output is read.

#[cfg(unix)]
use super::tests::folder;
use super::*;

/// A command run by the platform's shell.
fn shell(script: &str) -> Command {
    let (program, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let mut cmd = Command::new(program);
    cmd.args([flag, script]);
    cmd
}

#[test]
fn curl_runs_with_no_config_file_https_only_and_a_size_cap() {
    let args = args();
    assert_eq!(args[0], "-q", "-q must come first to skip .curlrc");
    let text = args.join(" ");
    for part in [
        "--fail",
        "--max-redirs 2",
        "--proto =https",
        "--proto-redir =https",
        "--max-time 60",
        "--max-filesize 16777216",
        &format!("--user-agent bigsister/{}", env!("CARGO_PKG_VERSION")),
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert_eq!(args.last().map(String::as_str), Some(URL));
    assert!(URL.starts_with("https://"));
}

/// On a machine without `curl`, only Unix can find none.
#[test]
fn curl_comes_from_system32_on_windows_and_path_elsewhere() {
    let program = match program() {
        Err(e) if cfg!(unix) => return assert_eq!(e, "curl not found"),
        found => found.expect("curl from System32"),
    };
    assert!(program.is_absolute(), "{}", program.display());
    let name = if cfg!(windows) {
        r"System32\curl.exe"
    } else {
        "curl"
    };
    assert!(program.ends_with(name), "{}", program.display());
}

/// Only absolute `PATH` folders are searched: a stray `:`, `.` or a relative entry would
/// search from the current folder, and the relative one here holds a runnable `curl`.
#[cfg(unix)]
#[test]
fn curl_is_found_only_in_absolute_path_folders() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("path");
    let program = |name: &str, mode: u32| {
        let curl = dir.join(name).join("curl");
        std::fs::create_dir_all(dir.join(name)).expect("folder");
        std::fs::write(&curl, "#!/bin/sh\n").expect("stand-in curl");
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(mode)).expect("mode");
        curl
    };
    program("bin", 0o755);
    program("plain", 0o644);
    let good = program("good", 0o755);
    // `bin` as reached from the current folder: up to `/`, then down.
    let ups = std::env::current_dir()
        .expect("current folder")
        .components()
        .count()
        - 1;
    let relative = std::iter::repeat_n("..", ups)
        .collect::<PathBuf>()
        .join(dir.strip_prefix("/").expect("absolute"))
        .join("bin");
    assert!(relative.join("curl").is_file(), "{}", relative.display());
    let mut entries = vec![
        PathBuf::new(),
        PathBuf::from("."),
        relative,
        dir.join("plain"),
        dir.join("missing"),
    ];
    let path = |entries: &[PathBuf]| std::env::join_paths(entries).expect("PATH");
    assert_eq!(path_curl(&path(&entries)), Err("curl not found".to_owned()));
    entries.push(dir.join("good"));
    assert_eq!(path_curl(&path(&entries)), Ok(good));
}

#[test]
fn a_run_gives_its_output_only_on_success_and_under_the_cap() {
    let out = run(shell("echo 0123456789"), 100).expect("echo runs");
    assert!(out.starts_with(b"0123456789"), "{out:?}");
    assert_eq!(
        run(shell("echo 0123456789"), 4),
        Err("more than 4 bytes".to_owned())
    );
    let failed = run(shell("exit 22"), 100).expect_err("exit 22 fails");
    assert!(
        failed.starts_with("curl failed (") && failed.contains("22"),
        "{failed}"
    );
    let missing = run(Command::new("bigsister-no-such-program"), 100).expect_err("missing");
    assert!(
        missing.starts_with("cannot run bigsister-no-such-program: "),
        "{missing}"
    );
}

#[test]
fn windows_curl_never_comes_from_a_relative_folder() {
    let fallback = Path::new(r"C:\Windows").join(r"System32\curl.exe");
    for root in [None, Some(""), Some("relative")] {
        assert_eq!(
            windows_curl(root.map(std::ffi::OsStr::new)),
            fallback,
            "{root:?}"
        );
    }
    let root = Path::new(if cfg!(windows) { r"D:\Win" } else { "/win" });
    assert_eq!(
        windows_curl(Some(root.as_os_str())),
        root.join(r"System32\curl.exe")
    );
}
