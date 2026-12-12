//! Integration tests for sub-TTL cache busts, compaction health, truncation re-runs and diff.

mod forensics {
    mod cache_bust;
    mod compaction;
    mod diff;
    mod diff_edges;
    mod truncation;

    use std::borrow::Borrow;
    use std::ffi::OsStr;
    use std::fs;
    use std::ops::Deref;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use serde_json::Value;

    /// A temporary test directory removed automatically when dropped.
    pub(super) struct TestDir(PathBuf);

    impl Deref for TestDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for TestDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<OsStr> for TestDir {
        fn as_ref(&self) -> &OsStr {
            self.0.as_os_str()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            if let Err(err) = fs::remove_dir_all(&self.0)
                && err.kind() != std::io::ErrorKind::NotFound
                && !std::thread::panicking()
            {
                panic!("failed to remove test temp dir {}: {err}", self.0.display());
            }
        }
    }

    pub(super) fn temp_dir(prefix: &str, name: &str) -> TestDir {
        let dir =
            std::env::temp_dir().join(format!("bigsister-{prefix}-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        TestDir(dir)
    }

    pub(super) fn write_jsonl(dir: &Path, rel: &str, lines: &[String]) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, format!("{}\n", lines.join("\n"))).expect("write fixture");
    }

    /// The binary with an empty home folder, so that no default folder of the machine
    /// running the tests is read, kept prices included; a test can give its own.
    pub(super) fn bigsister() -> Command {
        let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("home-empty-forensics");
        fs::create_dir_all(&home).expect("home folder");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigsister"));
        cmd.env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("LOCALAPPDATA", &home)
            .env_remove("APPDATA")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_CACHE_HOME");
        cmd
    }

    pub(super) fn run(args: &[&str]) -> (i32, String, String) {
        let out = bigsister().args(args).output().expect("run bigsister");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    pub(super) fn run_json(cmd: &str, extra: &[&str]) -> Value {
        let mut args = vec![cmd, "--since", "2026-11-01", "--json"];
        args.extend(extra);
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "{stderr}");
        serde_json::from_str(&stdout).expect("valid JSON")
    }

    pub(super) fn table_rows<'a>(doc: &'a Value, section: &str, title: &str) -> &'a [Value] {
        doc["detectors"][section]["tables"]
            .as_array()
            .expect("tables")
            .iter()
            .find(|t| t["title"] == title)
            .and_then(|t| t["rows"].as_array())
            .map(Vec::as_slice)
            .expect("table by title")
    }

    pub(super) fn find_row<'a>(rows: &'a [Value], pairs: &[(&str, Value)]) -> &'a Value {
        rows.iter()
            .find(|r| pairs.iter().all(|(k, v)| r.get(*k) == Some(v)))
            .unwrap_or_else(|| panic!("no row matching {pairs:?} in {rows:?}"))
    }

    pub(super) fn reply(
        ts: &str,
        id: &str,
        model: &str,
        input: u64,
        write: u64,
        read: u64,
        content: impl Borrow<Value>,
    ) -> String {
        let content = content.borrow();
        format!(
            r#"{{"type":"assistant","uuid":"u-{id}","timestamp":"{ts}","message":{{"model":"{model}","id":"{id}","role":"assistant","content":{content},"usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"cache_read_input_tokens":{read},"cache_creation":{{"ephemeral_5m_input_tokens":{write},"ephemeral_1h_input_tokens":0}}}}}}}}"#
        )
    }

    pub(super) fn read_use(id: &str, path: &str) -> Value {
        serde_json::json!([{"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": path}}])
    }

    pub(super) fn codex_agent_msg(ts: &str, id: Option<&str>) -> String {
        let mut p = serde_json::json!({"type": "agent_message", "message": "ok"});
        if let Some(id) = id {
            p["id"] = serde_json::json!(id);
        }
        serde_json::json!({"type": "event_msg", "timestamp": ts, "payload": p}).to_string()
    }

    pub(super) fn codex_asst_msg(ts: &str, id: Option<&str>) -> String {
        let mut p = serde_json::json!({"type": "message", "role": "assistant"});
        if let Some(id) = id {
            p["id"] = serde_json::json!(id);
        }
        serde_json::json!({"type": "response_item", "timestamp": ts, "payload": p}).to_string()
    }
}
