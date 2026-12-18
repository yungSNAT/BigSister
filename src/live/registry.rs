//! Claude Code's session registry (`~/.claude/sessions/<pid>.json`), naming `sessionId`,
//! `pid` and `procStart` (a Windows FILETIME).

use std::fs;
use std::io;
use std::path::Path;

use serde_json::Value;

/// Entry point seen to register every running Claude Code process.
pub const REGISTERED_ENTRYPOINT: &str = "claude-desktop";

/// Whether a live OS process currently owns a Claude Code session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Process {
    Running,
    None,
    Unknown,
}

impl Process {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Process::Running => "running",
            Process::None => "none",
            Process::Unknown => "unknown",
        }
    }
}

struct Entry {
    session: String,
    pid: u32,
    start: u64,
}

/// Parsed Claude Code session registry.
pub struct Registry {
    entries: Vec<Entry>,
    complete: bool,
}

/// Reads the registry in `dir`. Missing directories are silent and mark the registry
/// incomplete; unreadable or invalid JSON files record a warning.
pub fn read(dir: &Path, warnings: &mut Vec<String>) -> Registry {
    let mut registry = Registry {
        entries: Vec::new(),
        complete: true,
    };
    let Ok(names) = fs::read_dir(dir) else {
        registry.complete = false;
        return registry;
    };
    for path in names.flatten().map(|e| e.path()) {
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        match fs::read_to_string(&path).ok().map(|t| entry(&t)) {
            Some(ParsedEntry::Valid(parsed)) => registry.entries.push(parsed),
            Some(ParsedEntry::NoStart) => {}
            Some(ParsedEntry::Invalid) | None => {
                warnings.push("unreadable or invalid Claude session registry entry".to_owned());
                registry.complete = false;
            }
        }
    }
    registry
}

enum ParsedEntry {
    Valid(Entry),
    NoStart,
    Invalid,
}

fn entry(text: &str) -> ParsedEntry {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return ParsedEntry::Invalid;
    };
    let Some(session) = value.get("sessionId").and_then(Value::as_str) else {
        return ParsedEntry::Invalid;
    };
    let Some(pid) = value
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
    else {
        return ParsedEntry::Invalid;
    };
    let Some(raw_start) = value.get("procStart") else {
        return ParsedEntry::NoStart;
    };
    let Some(start) = raw_start.as_str().and_then(|s| s.parse().ok()) else {
        return ParsedEntry::Invalid;
    };
    ParsedEntry::Valid(Entry {
        session: session.to_owned(),
        pid,
        start,
    })
}

impl Registry {
    /// Whether an active process owns `session`.
    #[must_use]
    pub fn process(&self, session: &str) -> Process {
        self.process_with(session, started)
    }

    fn process_with<F>(&self, session: &str, check: F) -> Process
    where
        F: Fn(u32) -> io::Result<Option<u64>>,
    {
        if cfg!(not(windows)) {
            return Process::Unknown;
        }
        let mut unchecked = !self.complete;
        for e in self.entries.iter().filter(|e| e.session == session) {
            match check(e.pid) {
                Ok(Some(start)) if start == e.start => return Process::Running,
                Ok(_) => {}
                Err(_) => unchecked = true,
            }
        }
        if unchecked {
            Process::Unknown
        } else {
            Process::None
        }
    }
}

#[cfg(windows)]
struct ProcessHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- RAII closes non-null Win32 process handle from OpenProcess
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Creation time of running process `pid` as a Windows FILETIME, or `None` when no
/// active process owns `pid`.
///
/// # Errors
/// Returns an I/O error if process metadata cannot be queried or off Windows.
#[cfg(windows)]
pub fn started(pid: u32) -> io::Result<Option<u64>> {
    use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- read-only Win32 OpenProcess with PROCESS_QUERY_LIMITED_INFORMATION
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        let err = io::Error::last_os_error();
        let missing = err.raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed());
        return if missing { Ok(None) } else { Err(err) };
    }
    let handle = ProcessHandle(raw);
    query_process(
        || {
            let mut code = 0;
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- queries exit status on owned Win32 process handle into stack u32
            let ok = unsafe { GetExitCodeProcess(handle.0, &raw mut code) };
            (ok != 0)
                .then_some(code)
                .ok_or_else(io::Error::last_os_error)
        },
        || {
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let [mut created, mut exited, mut kernel, mut user] = [zero; 4];
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- queries process FILETIME structs on owned Win32 process handle
            let ok = unsafe {
                GetProcessTimes(
                    handle.0,
                    &raw mut created,
                    &raw mut exited,
                    &raw mut kernel,
                    &raw mut user,
                )
            };
            (ok != 0)
                .then_some(created)
                .ok_or_else(io::Error::last_os_error)
        },
    )
}

#[cfg(windows)]
fn query_process(
    exit_code: impl FnOnce() -> io::Result<u32>,
    created_time: impl FnOnce() -> io::Result<windows_sys::Win32::Foundation::FILETIME>,
) -> io::Result<Option<u64>> {
    if exit_code()? != windows_sys::Win32::Foundation::STILL_ACTIVE.cast_unsigned() {
        return Ok(None);
    }
    let created = created_time()?;
    Ok(Some(
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
    ))
}

/// Not supported off Windows: `procStart` is a Windows FILETIME.
///
/// # Errors
/// Always returns `ErrorKind::Unsupported`.
#[cfg(not(windows))]
pub fn started(_pid: u32) -> io::Result<Option<u64>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process start times are read on Windows only",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_registry_and_handles_missing_and_invalid_entries() {
        let dir = std::env::temp_dir().join(format!("bigsister-reg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut warnings = Vec::new();
        let missing = read(&dir, &mut warnings);
        assert!(!missing.complete);
        assert!(warnings.is_empty());

        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("note.txt"), "ignored").expect("write");
        fs::write(
            dir.join("1.json"),
            r#"{"pid": 7, "sessionId": "s1", "procStart": "134389978843071341"}"#,
        )
        .expect("write");
        fs::write(dir.join("2.json"), r#"{"pid": 8, "sessionId": "s2"}"#).expect("write");
        fs::write(dir.join("bad.json"), "not json").expect("write");

        let reg = read(&dir, &mut warnings);
        assert_eq!(reg.entries.len(), 1);
        assert!(!reg.complete);
        assert_eq!(warnings.len(), 1);
        assert_eq!(Process::Running.name(), "running");
        assert_eq!(Process::None.name(), "none");
        assert_eq!(Process::Unknown.name(), "unknown");

        assert!(matches!(
            entry(r#"{"pid": 7, "sessionId": "s"}"#),
            ParsedEntry::NoStart
        ));
        assert!(matches!(entry(r#"{"pid": 7}"#), ParsedEntry::Invalid));
        assert!(matches!(
            entry(r#"{"pid": -1, "sessionId": "s", "procStart": "1"}"#),
            ParsedEntry::Invalid
        ));
        assert!(matches!(
            entry(r#"{"pid": 7, "sessionId": "s", "procStart": "abc"}"#),
            ParsedEntry::Invalid
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_checks_cover_live_missing_error_and_incomplete_paths() {
        use windows_sys::Win32::Foundation::{FILETIME, STILL_ACTIVE};
        let pid = std::process::id();
        let start = started(pid).expect("current pid").expect("running");
        assert!(start > 0);
        assert_eq!(started(u32::MAX).expect("missing pid"), None);

        let ft = FILETIME {
            dwLowDateTime: 5,
            dwHighDateTime: 1,
        };
        let active = STILL_ACTIVE.cast_unsigned();
        let times_calls = std::cell::Cell::new(0);
        let on_times = || {
            times_calls.set(times_calls.get() + 1);
            Ok(ft)
        };
        assert!(query_process(|| Err(io::Error::other("exit")), on_times).is_err());
        assert_eq!(query_process(|| Ok(0), on_times).unwrap(), None);
        assert_eq!(times_calls.get(), 0);
        assert!(query_process(|| Ok(active), || Err(io::Error::other("times"))).is_err());
        assert_eq!(
            query_process(|| Ok(active), on_times).unwrap(),
            Some((1_u64 << 32) | 5)
        );
        assert_eq!(times_calls.get(), 1);

        let reg = Registry {
            entries: vec![Entry {
                session: "s1".to_owned(),
                pid,
                start,
            }],
            complete: true,
        };
        assert_eq!(reg.process("s1"), Process::Running);
        assert_eq!(reg.process("other"), Process::None);
        assert_eq!(
            reg.process_with("s1", |_| Ok(Some(start + 1))),
            Process::None
        );
        assert_eq!(
            reg.process_with("s1", |_| Err(io::Error::other("denied"))),
            Process::Unknown
        );
        let incomplete = Registry {
            entries: Vec::new(),
            complete: false,
        };
        assert_eq!(incomplete.process("s1"), Process::Unknown);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_reports_unknown_and_unsupported() {
        let reg = Registry {
            entries: Vec::new(),
            complete: true,
        };
        assert_eq!(reg.process("s1"), Process::Unknown);
        assert_eq!(started(1).unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
