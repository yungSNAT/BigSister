use super::feed::*;
use super::files::*;
use super::pipeline::*;
use super::prep::*;
use super::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde_json::Value;

use crate::gemini::Gemini;
use crate::prices::Prices;
use crate::report::{Opts, Section};
use crate::time::parse_ts;

/// Counts the records it is given, and reports the count.
#[derive(Default)]
struct Count(u64);

impl Detector for Count {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Claude, Agent::Codex]
    }
    fn wants(&self, _s: &Session, _line: &str) -> bool {
        true
    }
    fn record(&mut self, _s: &Session, _r: &Record<'_>) {
        self.0 += 1;
    }
    fn section(&self, _opts: &Opts) -> Section {
        Section {
            summary: vec![("records".to_owned(), self.0.into())],
            ..Section::default()
        }
    }
}

/// The records `Count`, the first of `dets`, reports.
fn counted(dets: &[Box<dyn Detector>]) -> Value {
    dets[0].section(&Opts::default()).summary.swap_remove(0).1
}

#[test]
fn unselected_agents_are_absent_from_disk_and_sample_reports() {
    let prices = Prices::bundled();
    let since = Some(Timestamp::MIN);
    let mut dets: Vec<Box<dyn Detector>> = vec![Box::new(Count::default())];
    let root = PathBuf::from("unselected-gemini-root");
    let roots = [(Agent::Gemini, root)];
    assert!(scan(&roots, since, &prices, &mut dets).is_empty());

    let files = [Memory {
        agent: Agent::Gemini,
        path: "session.jsonl",
        text: "{}",
    }];
    assert!(scan_memory(&files, "sample", since, &prices, &mut dets).is_empty());
    assert_eq!(counted(&dets), 0);
}

#[test]
fn antigravity_lists_only_conversation_logs_in_the_window() {
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- a test fixture folder; no security decision rests on it
    let dir = std::env::temp_dir().join(format!("bigsister-agy-{}", std::process::id()));
    let logs = dir.join("b").join(".system_generated").join("logs");
    fs::create_dir_all(dir.join("a")).expect("a conversation with no log");
    fs::create_dir_all(&logs).expect("a conversation with a log");
    fs::write(logs.join("transcript_full.jsonl"), b"{}\n").expect("write log");
    let mut st = RootStats::new(Agent::Antigravity, dir.clone());
    let later = SystemTime::now() + Duration::from_secs(3600);
    assert!(antigravity_logs(&dir, later, &mut st).is_empty());
    let found = antigravity_logs(&dir, SystemTime::UNIX_EPOCH, &mut st);
    assert_eq!(found, [logs.join("transcript_full.jsonl")]);
    assert!(antigravity_logs(&dir.join("missing"), later, &mut st).is_empty());
    assert_eq!(st.unreadable, 1);
    fs::remove_dir_all(&dir).expect("remove test directory");
}

#[test]
fn cline_lists_only_transcripts_in_the_window() {
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- a test fixture folder; no security decision rests on it
    let dir = std::env::temp_dir().join(format!("bigsister-cline-scan-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let sess = dir.join("sess");
    let task = dir.join("task");
    fs::create_dir_all(&sess).expect("sess folder");
    fs::create_dir_all(&task).expect("task folder");
    fs::write(sess.join("s1.messages.json"), b"{}").expect("sdk log");
    fs::write(task.join("api_conversation_history.json"), b"[]").expect("legacy log");
    fs::write(task.join("secrets.json"), b"{}").expect("ignored secrets");
    let mut st = RootStats::new(Agent::Cline, dir.clone());
    let later = SystemTime::now() + Duration::from_secs(3600);
    assert!(cline_logs(&dir, later, &mut st).is_empty());
    let found = cline_logs(&dir, SystemTime::UNIX_EPOCH, &mut st);
    assert_eq!(
        found,
        [
            sess.join("s1.messages.json"),
            task.join("api_conversation_history.json"),
        ]
    );
    assert!(cline_logs(&dir.join("missing"), later, &mut st).is_empty());
    assert_eq!(st.unreadable, 1);
    fs::remove_dir_all(&dir).expect("remove test directory");
}

#[derive(Default)]
struct ClineCount(u64);

impl Detector for ClineCount {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Cline]
    }
    fn wants(&self, _s: &Session, _line: &str) -> bool {
        true
    }
    fn record(&mut self, _s: &Session, r: &Record<'_>) {
        if r.in_window {
            self.0 += 1;
        }
    }
    fn section(&self, _opts: &Opts) -> Section {
        Section {
            summary: vec![("records".to_owned(), self.0.into())],
            ..Section::default()
        }
    }
}

#[test]
fn scan_memory_rewrites_cline_transcripts() {
    let prices = Prices::bundled();
    let mut dets: Vec<Box<dyn Detector>> = vec![Box::new(ClineCount::default())];
    let since = parse_ts("2026-11-01T00:00:00Z");
    let dated = [Memory {
        agent: Agent::Cline,
        path: "s.messages.json",
        text: r#"{"updated_at":"2026-11-09T06:00:00Z","messages":[{"role":"assistant","ts":1794204001000,"content":[{"type":"tool_use","id":"c1","name":"run_commands","input":{"commands":["git status"]}}]}]}"#,
    }];
    let stats = scan_memory(&dated, "mem", since, &prices, &mut dets);
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].files_with_records, 1);
    assert_eq!(counted(&dets), serde_json::json!(1));

    let mut undated_dets: Vec<Box<dyn Detector>> = vec![Box::new(ClineCount::default())];
    let undated = [Memory {
        agent: Agent::Cline,
        path: "old.messages.json",
        text: r#"{"updated_at":"2026-11-09T06:00:00Z","messages":[{"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"run_commands","input":{"commands":["git status"]}}]}]}"#,
    }];
    let undated_stats = scan_memory(&undated, "mem", since, &prices, &mut undated_dets);
    assert_eq!(undated_stats[0].files_with_records, 0);
    assert_eq!(counted(&undated_dets), serde_json::json!(0));
}

#[test]
fn scan_file_cline_window_excludes_undated_and_keeps_until_exclusive() {
    let doc = r#"{
        "updated_at": "2026-11-09T06:00:08Z",
        "messages": [
            {"role": "assistant", "content": [{"type": "tool_use", "id": "u0", "name": "execute_command", "input": {"command": "echo before"}}]},
            {"role": "assistant", "ts": 1794204005000, "content": [{"type": "tool_use", "id": "u1", "name": "execute_command", "input": {"command": "echo in"}}]},
            {"role": "assistant", "ts": 1794204010000, "content": [{"type": "tool_use", "id": "u2", "name": "execute_command", "input": {"command": "echo at_until"}}]}
        ]
    }"#;
    let reader = crate::cline::memory_reader(doc.as_bytes());
    let prices = Prices::bundled();
    let mut dets: Vec<Box<dyn Detector>> = vec![Box::new(ClineCount::default())];
    let mut refs: Vec<&mut (dyn Detector + 'static)> = dets.iter_mut().map(Box::as_mut).collect();
    let mut st = RootStats::new(Agent::Cline, PathBuf::new());
    scan_file(
        Transcript::new(reader, None),
        Path::new("w.messages.json"),
        &Window {
            since: parse_ts("2026-11-09T06:00:00Z"),
            until: parse_ts("2026-11-09T06:00:10Z"),
            prices: &prices,
        },
        &mut refs,
        &[0],
        &mut st,
        &mut Earlier::default(),
    )
    .expect("scan");
    assert_eq!(st.files_with_records, 1);
    assert_eq!(counted(&dets), serde_json::json!(1));
}

struct SubagentCapture(bool);
impl Detector for SubagentCapture {
    fn agents(&self) -> &'static [Agent] {
        &[Agent::Antigravity]
    }
    fn begin(&mut self, session: &Session) {
        self.0 = session.subagent;
    }
    fn wants(&self, _s: &Session, _line: &str) -> bool {
        false
    }
    fn record(&mut self, _s: &Session, _r: &Record<'_>) {}
    fn section(&self, _opts: &Opts) -> Section {
        Section::default()
    }
}

#[test]
fn scan_file_uses_antigravity_hierarchy_subagent_flag() {
    let prices = Prices::bundled();
    let mut det = SubagentCapture(false);
    let mut st = RootStats::new(Agent::Antigravity, PathBuf::from("brain"));
    let mut hierarchy = crate::antigravity::summary::AntigravityRootHierarchy::default();
    hierarchy.nodes.insert(
        "c1".into(),
        crate::antigravity::hierarchy::SessionNode {
            conversation_id: "c1".into(),
            parent_id: Some("p1".into()),
            status: crate::antigravity::hierarchy::HierarchyStatus::Subagent,
            depth: 1,
            subagent_type: None,
            subagent_role: None,
            direct_usage: crate::antigravity::hierarchy::UsageCount::default(),
            inclusive_usage: crate::antigravity::hierarchy::UsageCount::default(),
            descendants: 0,
            conflict: None,
        },
    );
    st.antigravity_hierarchy = Some(hierarchy);
    let reader = Box::new(std::io::Cursor::new(
        b"{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-09T06:00:05Z\"}\n".to_vec(),
    ));
    let mut refs: [&mut (dyn Detector + 'static); 1] = [&mut det];
    scan_file(
        Transcript::new(reader, None),
        Path::new("brain/c1/.system_generated/logs/transcript.jsonl"),
        &Window {
            since: None,
            until: None,
            prices: &prices,
        },
        &mut refs,
        &[0],
        &mut st,
        &mut Earlier::default(),
    )
    .expect("scan");
    assert!(det.0, "detector must receive subagent=true from hierarchy");
}

#[cfg(unix)]
#[test]
fn cline_unreadable_file_counts_in_unreadable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("bigsister-cline-perm-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let bad = dir.join("bad.messages.json");
    fs::write(
        &bad,
        r#"[{"role":"user","ts":1794204001000,"content":"ok"}]"#,
    )
    .expect("write");
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o000)).expect("chmod 000");
    if fs::File::open(&bad).is_ok() {
        let _ = fs::set_permissions(&bad, fs::Permissions::from_mode(0o644));
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    let prices = std::rc::Rc::new(Prices::bundled());
    let mut dets = crate::detectors::build(
        crate::cli::Command::Tools,
        &std::rc::Rc::new(crate::programs::Programs::default()),
        &prices,
    );
    let stats = scan(
        &[(Agent::Cline, dir.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut dets,
    );
    let _ = fs::set_permissions(&bad, fs::Permissions::from_mode(0o644));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(stats[0].unreadable, 1);
}

#[cfg(unix)]
#[test]
fn cline_rejects_symlinks_dir_links_and_fifos_without_opening_targets() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("bigsister-cline-sec-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("root");
    let sub_real = root.join("sub_real");
    let outside = dir.join("outside");
    fs::create_dir_all(&sub_real).expect("mkdir sub");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let secret = outside.join("secret.messages.json");
    fs::write(
        &secret,
        r#"{"updated_at":"2026-11-09T06:00:00Z","messages":[{"role":"assistant","ts":1794204001000,"content":[{"type":"tool_use","id":"s1","name":"execute_command","input":{"command":"must_not_read"}}]}]}"#,
    )
    .expect("secret");
    std::os::unix::fs::symlink(&secret, root.join("bad_file.messages.json")).expect("file symlink");
    std::os::unix::fs::symlink(&outside, root.join("sub_link")).expect("dir symlink");
    let fifo = root.join("pipe.messages.json");
    let mk = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(mk.success(), "mkfifo failed");
    std::os::unix::fs::symlink(&fifo, root.join("fifo_link.messages.json")).expect("fifo symlink");

    let prices = std::rc::Rc::new(Prices::bundled());
    let mut dets = crate::detectors::build(
        crate::cli::Command::Tools,
        &std::rc::Rc::new(crate::programs::Programs::default()),
        &prices,
    );
    let stats = scan(
        &[(Agent::Cline, root.clone())],
        Some(Timestamp::MIN),
        &prices,
        &mut dets,
    );
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(stats[0].files, 0);
    assert_eq!(stats[0].files_with_records, 0);
    assert_eq!(stats[0].unreadable, 3);
}

fn setup_cline_open_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("bigsister-cline-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("root");
    let sub = root.join("sub");
    let outside = dir.join("outside");
    fs::create_dir_all(&sub).expect("mkdir sub");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let regular = sub.join("good.messages.json");
    let out_file = outside.join("good.messages.json");
    fs::write(&regular, b"{\"messages\":[]}").expect("write good");
    fs::write(&out_file, b"{\"messages\":[]}").expect("write outside");
    (dir, root, sub, outside, regular, out_file)
}

#[test]
fn open_cline_rejects_outside_traversal_and_regular_toctou() {
    let (dir, root, sub, _outside, regular, out_file) = setup_cline_open_fixture("open");
    assert!(open_cline(&root, &out_file).is_err());
    assert!(open_cline(&root, &root.join("../outside/good.messages.json")).is_err());
    assert!(open_cline(&root, &root).is_err());
    assert!(open_cline(&dir.join("missing"), &dir.join("missing/a.messages.json")).is_err());
    assert!(open_cline(&root, &root.join("no_such_dir/a.messages.json")).is_err());
    assert!(open_cline(&root, &root.join("missing.messages.json")).is_err());
    assert!(open_cline(&root, &sub).is_err());
    assert!(open_cline(&root, &regular).is_ok());
    assert!(open_cline(&root, &root.join("./sub/good.messages.json")).is_ok());

    let swap_target = sub.join("swap.messages.json");
    fs::write(&swap_target, b"{\"messages\":[]}").expect("write swap");
    let res = open_cline_with(&root, &swap_target, || {
        fs::write(
            &swap_target,
            b"{\"messages\":[{\"role\":\"user\",\"content\":\"longer\"}]}",
        )
        .expect("overwrite");
    });
    assert!(res.is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn open_no_follow_rejects_symlink_and_fifo_without_blocking() {
    use std::process::Command;
    let (dir, root, _sub, _outside, _regular, out_file) = setup_cline_open_fixture("unix-direct");
    let file_link = root.join("link.messages.json");
    std::os::unix::fs::symlink(&out_file, &file_link).expect("symlink");
    assert!(open_no_follow(&file_link).is_err());

    let direct_fifo = root.join("direct_fifo.messages.json");
    assert!(
        Command::new("mkfifo")
            .arg(&direct_fifo)
            .status()
            .expect("mkfifo")
            .success()
    );
    let fifo_handle = open_no_follow(&direct_fifo)
        .ok()
        .expect("non-blocking open on FIFO");
    assert!(!is_regular_file(
        &fifo_handle.metadata().expect("fifo meta")
    ));
    drop(fifo_handle);
    assert!(open_cline(&root, &direct_fifo).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn open_cline_rejects_unix_links_and_toctou() {
    use std::process::Command;
    let (dir, root, sub, outside, _regular, out_file) = setup_cline_open_fixture("unix");
    let file_link = root.join("link.messages.json");
    std::os::unix::fs::symlink(&out_file, &file_link).expect("symlink");
    assert!(open_cline(&root, &file_link).is_err());
    let dir_link = root.join("dir_link");
    std::os::unix::fs::symlink(&outside, &dir_link).expect("dir link");
    assert!(open_cline(&root, &dir_link.join("good.messages.json")).is_err());

    let sym_race = sub.join("sym_race.messages.json");
    fs::write(&sym_race, b"{\"messages\":[]}").expect("write sym_race");
    assert!(
        open_cline_with(&root, &sym_race, || {
            fs::remove_file(&sym_race).expect("rm");
            std::os::unix::fs::symlink(&out_file, &sym_race).expect("symlink");
        })
        .is_err()
    );

    let fifo_race = sub.join("fifo_race.messages.json");
    fs::write(&fifo_race, b"{\"messages\":[]}").expect("write fifo_race");
    assert!(
        open_cline_with(&root, &fifo_race, || {
            fs::remove_file(&fifo_race).expect("rm");
            assert!(
                Command::new("mkfifo")
                    .arg(&fifo_race)
                    .status()
                    .expect("mkfifo")
                    .success()
            );
        })
        .is_err()
    );

    let race_dir = root.join("race_dir");
    fs::create_dir_all(&race_dir).expect("race_dir");
    let race_file = race_dir.join("good.messages.json");
    fs::write(&race_file, b"{\"messages\":[]}").expect("race_file");
    assert!(
        open_cline_with(&root, &race_file, || {
            fs::remove_dir_all(&race_dir).expect("rm race_dir");
            std::os::unix::fs::symlink(&outside, &race_dir).expect("dir symlink");
        })
        .is_err()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn set_matching_win_times(path: &Path) {
    use std::os::windows::fs::FileTimesExt;
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let times = fs::FileTimes::new()
        .set_created(t)
        .set_modified(t)
        .set_accessed(t);
    let f = fs::OpenOptions::new().write(true).open(path).expect("open");
    f.set_times(times).expect("set_times");
}

#[cfg(windows)]
fn make_junction(link: &Path, target: &Path) {
    let mk = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("run mklink /J");
    assert!(mk.success(), "mklink /J failed");
}

#[cfg(windows)]
fn swap_dir_to_junction(dir: &Path, stash: &Path, target: &Path) {
    fs::rename(dir, stash).expect("stash dir");
    make_junction(dir, target);
}

#[cfg(windows)]
fn restore_junction_dir(dir: &Path, stash: &Path) {
    if stash.exists() {
        let _ = fs::remove_dir(dir);
        fs::rename(stash, dir).expect("restore dir");
    }
}

#[cfg(windows)]
struct JunctionRestore<'a> {
    dir: &'a Path,
    stash: &'a Path,
}

#[cfg(windows)]
impl Drop for JunctionRestore<'_> {
    fn drop(&mut self) {
        restore_junction_dir(self.dir, self.stash);
    }
}

#[cfg(windows)]
#[test]
fn open_cline_rejects_windows_junction_and_toctou() {
    use std::ffi::OsStr;
    use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};

    // SAFETY: Passing null explicitly exercises the `GetFileInformationByHandle` error path.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- unit test for invalid raw handle error handling
    assert!(unsafe { identity_from_raw_handle(core::ptr::null_mut()) }.is_none());
    // SAFETY: Passing null explicitly exercises the `Open` error mapping path.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- unit test for invalid raw handle error mapping
    assert!(unsafe { identity_from_raw_handle_err(core::ptr::null_mut()) }.is_err());

    let (dir, root, sub, outside, regular, _out_file) = setup_cline_open_fixture("win");
    let reg_file = fs::File::open(&regular).expect("open regular");
    // SAFETY: `reg_file` holds a live open Windows handle for the duration of the call.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- unit test verifying `FileId` extraction from an open file handle
    assert!(unsafe { identity_from_raw_handle(reg_file.as_raw_handle()) }.is_some());
    assert!(validate_leaf_handle(&OwnedHandle::from(reg_file)).is_ok());

    let dir_h = open_anchored_root(&root).ok().expect("root dir");
    assert!(validate_leaf_handle(&dir_h).is_err());
    let nul = fs::File::open("NUL").expect("open NUL");
    assert!(validate_leaf_handle(&OwnedHandle::from(nul)).is_err());
    assert!(nt_open_component(dir_h.as_handle(), &vec![b'a' as u16; 33_000], 0x80, 0).is_err());
    drop(dir_h);

    for bad in ["", "a:b", "a/b", r"a\b", "a\0b"] {
        assert!(validate_nt_component(OsStr::new(bad)).is_err(), "{bad:?}");
    }
    assert!(open_cline(&root, &root.join("note.messages.json:stream")).is_err());
    assert!(open_cline(&regular, &regular.join("x.messages.json")).is_err());

    let root_leaf = root.join("top.messages.json");
    fs::write(&root_leaf, b"{\"messages\":[]}").expect("write top");
    assert!(open_cline(&root, &root_leaf).is_ok());

    let deep_dir = sub.join("nested");
    fs::create_dir_all(&deep_dir).expect("mkdir nested");
    let deep_leaf = deep_dir.join("deep.messages.json");
    fs::write(&deep_leaf, b"{\"messages\":[]}").expect("write deep");
    assert!(open_cline(&root, &deep_leaf).is_ok());

    let junction = root.join("junction_dir");
    make_junction(&junction, &outside);
    let mut st = RootStats::new(Agent::Cline, root.clone());
    let found = cline_logs(&root, SystemTime::UNIX_EPOCH, &mut st);
    assert!(found.iter().all(|p| !p.starts_with(&junction)), "{found:?}");
    assert!(open_cline(&root, &junction.join("good.messages.json")).is_err());
    assert!(open_cline(&root, &junction).is_err());

    let gone = sub.join("gone.messages.json");
    fs::write(&gone, b"{\"messages\":[]}").expect("write gone");
    assert!(open_cline_with(&root, &gone, || fs::remove_file(&gone).expect("rm")).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn matching_metadata_race_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    use std::os::windows::fs::MetadataExt;
    let (dir, root, _sub, outside, _regular, _out_file) = setup_cline_open_fixture(tag);
    let race_dir = root.join("race_dir");
    let race_stash = dir.join("race_stash");
    fs::create_dir_all(&race_dir).expect("mkdir race_dir");
    let race_file = race_dir.join("same.messages.json");
    let decoy_file = outside.join("same.messages.json");
    fs::write(&race_file, br#"{"messages":[],"src":"in"}"#).expect("write in");
    fs::write(&decoy_file, br#"{"messages":[],"src":"ex"}"#).expect("write out");
    set_matching_win_times(&race_file);
    set_matching_win_times(&decoy_file);
    let in_meta = fs::symlink_metadata(&race_file).expect("in meta");
    let out_meta = fs::symlink_metadata(&decoy_file).expect("out meta");
    assert_eq!(in_meta.creation_time(), out_meta.creation_time());
    assert_eq!(in_meta.last_write_time(), out_meta.last_write_time());
    assert_eq!(in_meta.file_size(), out_meta.file_size());
    assert_eq!(in_meta.file_attributes(), out_meta.file_attributes());
    (dir, root, outside, race_dir, race_stash)
}

#[cfg(windows)]
#[test]
fn open_cline_rejects_windows_ancestor_junction_toctou_with_matching_metadata() {
    use std::os::windows::fs::MetadataExt;
    let (dir, root, outside, race_dir, race_stash) = matching_metadata_race_fixture("win-id");
    let race_file = race_dir.join("same.messages.json");
    let decoy_file = outside.join("same.messages.json");
    let swapped_old = dir.join("swapped_old.messages.json");
    let decoy_stage = dir.join("decoy_stage.messages.json");
    fs::copy(&decoy_file, &decoy_stage).expect("copy decoy");
    set_matching_win_times(&decoy_stage);
    assert_eq!(
        fs::symlink_metadata(&decoy_stage)
            .expect("stage")
            .file_size(),
        fs::symlink_metadata(&race_file).expect("race").file_size()
    );

    {
        let _restore = JunctionRestore {
            dir: &race_dir,
            stash: &race_stash,
        };
        let raced = open_cline_with_after(
            &root,
            &race_file,
            || swap_dir_to_junction(&race_dir, &race_stash, &outside),
            || restore_junction_dir(&race_dir, &race_stash),
        );
        assert!(raced.is_err());
    }

    assert!(
        open_cline_with_after(
            &root,
            &race_file,
            || {},
            || {
                fs::rename(&race_file, &swapped_old).expect("move open leaf aside");
                fs::rename(&decoy_stage, &race_file).expect("replace leaf with decoy");
            },
        )
        .is_err()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn open_leaf_from_root_stays_anchored_on_mid_walk_junction_swap() {
    use std::ffi::OsStr;
    use std::os::windows::io::AsHandle;
    let (dir, root, outside, race_dir, race_stash) = matching_metadata_race_fixture("win-anc");
    let root_h = open_anchored_root(&root).ok().expect("root");
    let dir_u = [validate_nt_component(OsStr::new("race_dir"))
        .ok()
        .expect("dir u16")];
    let leaf_u = validate_nt_component(OsStr::new("same.messages.json"))
        .ok()
        .expect("leaf u16");
    let attrs = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let (_, pre_id) = open_leaf_from_root(root_h.as_handle(), &dir_u, &leaf_u, attrs, || {})
        .ok()
        .expect("pre leaf");
    {
        let _restore = JunctionRestore {
            dir: &race_dir,
            stash: &race_stash,
        };
        let (leaf, opened_id) = open_leaf_from_root(
            root_h.as_handle(),
            &dir_u,
            &leaf_u,
            FILE_READ_DATA | attrs,
            || swap_dir_to_junction(&race_dir, &race_stash, &outside),
        )
        .ok()
        .expect("anchored dir handle stays on inside file");
        assert!(opened_id == pre_id);
        let mut content = String::new();
        fs::File::from(leaf)
            .read_to_string(&mut content)
            .expect("read");
        assert_eq!(content, r#"{"messages":[],"src":"in"}"#);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn open_cline_mid_walk_swaps_are_rejected() {
    let (dir, root, outside, race_dir, race_stash) = matching_metadata_race_fixture("win-mid");
    let race_file = race_dir.join("same.messages.json");
    let decoy_stage = dir.join("decoy_mid.messages.json");
    let old_mid = dir.join("old_mid.messages.json");
    fs::copy(outside.join("same.messages.json"), &decoy_stage).expect("copy decoy");
    set_matching_win_times(&decoy_stage);

    let mut after_ran = false;
    {
        let _restore = JunctionRestore {
            dir: &race_dir,
            stash: &race_stash,
        };
        let res = open_cline_with_hooks(
            &root,
            &race_file,
            || {},
            || swap_dir_to_junction(&race_dir, &race_stash, &outside),
            || after_ran = true,
        );
        assert!(res.is_err());
    }
    assert!(after_ran);

    assert!(
        open_cline_with_hooks(
            &root,
            &race_file,
            || {},
            || {
                fs::rename(&race_file, &old_mid).expect("move leaf aside mid-walk");
                fs::rename(&decoy_stage, &race_file).expect("swap matching-metadata leaf");
            },
            || {},
        )
        .is_err()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn open_cline_root_pins_handle_and_rejects_root_junction() {
    let tag = format!("win-root-pin-{}", std::process::id());
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- test fixture directory
    let dir = std::env::temp_dir().join(format!("bigsister-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("root");
    let root_stash = dir.join("root-stash");
    let root_link = dir.join("root-link");
    let outside = dir.join("outside");
    fs::create_dir_all(&root).expect("create root");
    fs::create_dir_all(&outside).expect("create outside");
    let root_leaf = root.join("leaf.messages.json");
    let outside_leaf = outside.join("leaf.messages.json");
    fs::write(&root_leaf, r#"{"messages":[],"src":"in"}"#).expect("write in");
    fs::write(&outside_leaf, r#"{"messages":[],"src":"out"}"#).expect("write out");

    // A root that already resolves through a Windows junction must be rejected directly.
    make_junction(&root_link, &outside);
    let link_res = open_cline_with_hooks(
        &root_link,
        &root_link.join("leaf.messages.json"),
        || {},
        || {},
        || {},
    );
    assert!(link_res.is_err());

    // Once root is opened directly, swapping the root path to a junction cannot hijack reads.
    let _restore = JunctionRestore {
        dir: &root,
        stash: &root_stash,
    };
    let (mut reader, _) = match open_cline_with_hooks(
        &root,
        &root_leaf,
        || swap_dir_to_junction(&root, &root_stash, &outside),
        || {},
        || {},
    ) {
        Ok(res) => res,
        Err(_) => panic!("pinned root handle must read original root"),
    };
    let mut content = String::new();
    reader.read_to_string(&mut content).expect("read");
    assert_eq!(content, r#"{"messages":[],"src":"in"}"#);
    drop(reader);
    drop(_restore);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_gemini_transcript_that_changes_between_passes_is_reported() {
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- a test fixture folder; no security decision rests on it
    let dir = std::env::temp_dir().join(format!("bigsister-reopen-{}", std::process::id()));
    fs::create_dir(&dir).expect("create test directory");
    let path = dir.join("transcript.jsonl.zst");
    let first_pass = || Box::new(io::Cursor::new(b"{}\n")) as Box<dyn BufRead>;
    fs::write(&path, b"replacement").expect("write changed transcript");
    let changed = indexed(first_pass(), &path, Gemini::index)
        .err()
        .expect("reject the replacement");
    fs::remove_file(&path).expect("remove transcript");
    let removed = indexed(first_pass(), &path, Gemini::index)
        .err()
        .expect("report a missing transcript");
    fs::remove_dir(&dir).expect("remove test directory");
    assert_eq!(changed, "it changed whilst it was read");
    assert!(removed.starts_with("a file cannot be opened:"), "{removed}");
}

#[test]
fn a_claude_record_written_again_with_its_uuid_is_read_once() {
    let lines = [
        r#"{"type":"assistant","uuid":"u1","message":{}}"#,
        r#"{"type":"user","uuid":"u2","message":{}}"#,
        r#"{"type":"assistant","uuid":"u1","slug":"s","message":{}}"#,
        r#"{"type":"summary"}"#,
        r#"{"type":"summary"}"#,
    ]
    .join("\n");
    // Claude reads u1 once; Codex records carry no such uuid, so all count.
    for (agent, want) in [(Agent::Claude, 4), (Agent::Codex, 5)] {
        let reader = Box::new(io::Cursor::new(lines.clone().into_bytes()));
        assert_eq!(scan_one(agent, reader).0, want, "{agent:?}");
    }
}

/// Scans one transcript with `Count`, and gives the records it was given and the
/// lines skipped.
fn scan_one(agent: Agent, reader: Box<dyn BufRead>) -> (u64, u64) {
    let mut st = RootStats::new(agent, PathBuf::new());
    let mut dets: Vec<Box<dyn Detector>> = vec![Box::new(Count::default())];
    let mut refs: Vec<&mut (dyn Detector + 'static)> = dets.iter_mut().map(Box::as_mut).collect();
    scan_file(
        Transcript::new(reader, None),
        Path::new("s.jsonl"),
        &Window {
            until: None,
            since: Some(Timestamp::MIN),
            prices: &Prices::bundled(),
        },
        &mut refs,
        &[0],
        &mut st,
        &mut Earlier::default(),
    )
    .expect("read");
    let n = counted(&dets).as_u64().expect("a count");
    (n, st.bad_lines)
}

#[test]
fn blank_lines_are_passed_over_and_a_record_that_does_not_parse_is_skipped() {
    let lines = [
        r#"{"type":"user","uuid":"u1","message":{}}"#,
        "",
        r#"{"type":"user","uuid":"u2" "message":{}}"#,
        "   ",
        r#"{"type":"summary"}"#,
    ]
    .join("\n");
    let reader = Box::new(io::Cursor::new(lines.into_bytes()));
    assert_eq!(scan_one(Agent::Claude, reader), (2, 1));
}

#[test]
fn blank_lines_in_a_pi_session_are_passed_over() {
    let lines = [
            r#"{"type":"session","id":"s","timestamp":"2026-11-09T06:00:00.000Z"}"#,
            "",
            r#"{"type":"message","id":"a","parentId":null,"timestamp":"2026-11-09T06:00:01.000Z","message":{"role":"user","content":"hi"}}"#,
        ]
        .join("\n");
    let reader = Box::new(io::Cursor::new(lines.into_bytes()));
    let (records, skipped) = scan_one(Agent::Pi, reader);
    assert_eq!(skipped, 0);
    assert!(records > 0);
}

#[test]
fn a_file_s_first_time_is_its_first_record_with_a_valid_timestamp() {
    let lines = [
        "not json",
        r#"{"type":"summary"}"#,
        r#"{"timestamp":"yesterday"}"#,
        r#"{"timestamp":"2026-11-08T01:00:00Z"}"#,
        r#"{"timestamp":"2026-11-08T02:00:00Z"}"#,
    ]
    .join("\n");
    let reader = Box::new(io::Cursor::new(lines.into_bytes()));
    assert_eq!(first_time_in(reader), parse_ts("2026-11-08T01:00:00Z"));
    assert_eq!(
        first_time_in(Box::new(io::Cursor::new(b"{}\n".to_vec()))),
        None
    );
}

#[test]
fn a_transcript_of_one_over_long_line_counts_it_as_skipped() {
    let long = io::repeat(b'a').take(MAX_LINE + 10);
    assert_eq!(
        scan_one(Agent::Claude, Box::new(BufReader::new(long))),
        (0, 1)
    );
}

#[test]
fn only_jsonl_and_compressed_jsonl_files_are_listed() {
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- a test fixture folder; no security decision rests on it
    let dir = std::env::temp_dir().join(format!("bigsister-list-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("sub")).expect("temp folder");
    for name in [
        "a.jsonl",
        "sub/b.jsonl.zst",
        "notes.txt",
        "c.json",
        "d.zst",
        "jsonl",
    ] {
        fs::write(dir.join(name), "{}\n").expect("stub");
    }
    let mut st = RootStats::new(Agent::Claude, dir.clone());
    let mut got = list_files(&dir, SystemTime::UNIX_EPOCH, false, &mut st);
    got.sort();
    let otlp = list_files(&dir, SystemTime::UNIX_EPOCH, true, &mut st);
    fs::remove_dir_all(&dir).expect("clean up");
    assert_eq!(
        got,
        [dir.join("a.jsonl"), dir.join("sub").join("b.jsonl.zst")]
    );
    assert_eq!(
        otlp,
        [
            dir.join("a.jsonl"),
            dir.join("c.json"),
            dir.join("sub").join("b.jsonl.zst")
        ]
    );
    assert_eq!(st.unreadable, 0);
}

#[cfg(unix)]
#[test]
fn fifo_and_dev_zero_symlink_are_counted_unreadable_without_hanging() {
    use std::process::Command;
    use std::sync::mpsc;

    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- test fixture folder for FIFO and device symlink
    let dir = std::env::temp_dir().join(format!("bigsister-special-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp folder");
    let mk = Command::new("mkfifo")
        .arg(dir.join("s.jsonl"))
        .status()
        .expect("run mkfifo");
    assert!(mk.success(), "mkfifo failed");
    std::os::unix::fs::symlink("/dev/zero", dir.join("t.jsonl")).expect("symlink /dev/zero");

    let (tx, rx) = mpsc::channel();
    let root = dir.clone();
    let handle = std::thread::spawn(move || {
        let prices = Prices::bundled();
        let mut dets: Vec<Box<dyn Detector>> = vec![Box::new(Count::default())];
        let stats = scan(
            &[(Agent::Claude, root)],
            Some(Timestamp::UNIX_EPOCH),
            &prices,
            &mut dets,
        );
        let _ = tx.send(stats);
    });
    let stats = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("scan hung on FIFO or /dev/zero symlink");
    handle.join().expect("scan thread panicked");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(stats[0].unreadable, 2);
}

#[test]
fn a_json_file_after_a_byte_order_mark_reads_as_one_compact_line() {
    let text = b"\xEF\xBB\xBF{\n  \"resourceSpans\": [\n    {}\n  ]\n}\n";
    let mut lines = Lines::new(one_line(Box::new(&text[..])));
    let first = lines.next_line().expect("read").map(Cow::into_owned);
    assert_eq!(first.as_deref(), Some(r#"{"resourceSpans":[{}]}"#));
    assert!(lines.next_line().expect("read").is_none());
}

#[test]
fn raw_timestamps_for_both_agents() {
    let codex = r#"{"timestamp":"2026-11-08T01:00:00Z","type":"x","payload":{"timestamp":"2020-01-01T00:00:00Z"}}"#;
    assert_eq!(raw_timestamp(codex), parse_ts("2026-11-08T01:00:00Z"));
    let claude = r#"{"type":"user","message":{"content":"a \"timestamp\":\"x\""},"timestamp":"2026-11-08T02:00:00Z"}"#;
    assert_eq!(raw_timestamp(claude), parse_ts("2026-11-08T02:00:00Z"));
    assert_eq!(raw_timestamp(r#"{"type":"summary"}"#), None);
}

#[test]
fn a_line_of_exactly_the_cap_is_read() {
    let record = format!("{{\"a\":\"{}\"}}", "a".repeat(MAX_LINE as usize - 8));
    assert_eq!(record.len() as u64, MAX_LINE);
    // At the end of the file, and before a newline and another line.
    for rest in [&b""[..], b"\n{}"] {
        let bytes = [record.as_bytes(), rest].concat();
        let mut lines = Lines::new(Box::new(io::Cursor::new(bytes)));
        let first = lines.next_line().expect("read").map(|l| l.len() as u64);
        assert_eq!((first, lines.over_long), (Some(MAX_LINE), 0), "{rest:?}");
        let next = lines.next_line().expect("read").map(Cow::into_owned);
        assert_eq!(next.as_deref(), (!rest.is_empty()).then_some("{}"));
    }
}

#[test]
fn a_line_over_the_cap_is_skipped_and_counted() {
    let long = io::repeat(b'a').take(MAX_LINE + 10);
    let rest: &[u8] = b"\n{\"a\":1}\n";
    let mut lines = Lines::new(Box::new(BufReader::new(long.chain(rest))));
    let next = lines.next_line().expect("read").map(Cow::into_owned);
    assert_eq!(next.as_deref(), Some("{\"a\":1}\n"));
    assert_eq!(lines.over_long, 1);
    assert!(lines.next_line().expect("read").is_none());
}

mod parallel;
mod pipeline_edges;
mod prune_scan;
mod traces;
