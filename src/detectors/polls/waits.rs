//! The waits that make the runs of a polling loop one command: PowerShell's
//! `Start-Sleep` beside `sleep`, and the `timeout` limit a retry raises.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::shell::without_waits;

/// PowerShell's `Start-Sleep` with its duration, named (`-Seconds`, `-s`,
/// `-Milliseconds`, `-m`) or by position, in any case.
static START_SLEEP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)((?:^|[\n;&|({])[ \t]*)start-sleep(?:\s+-(?:seconds|s|milliseconds|m))?\s+\d+(?:\.\d+)?\b",
    )
    .expect("valid regex")
});

/// A `timeout` limit, as [`without_waits`] reads one, with its unit.
static TIMEOUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\n;&|(])[ \t]*timeout\s+(\d+(?:\.\d+)?)([smhd]?)\b").expect("valid regex")
});

/// `cmd` with each `Start-Sleep` written as `sleep N`, and each `sleep` and `timeout`
/// duration as `N`.
pub(super) fn key(cmd: &str) -> Cow<'_, str> {
    // A separator inside quoted text cannot start a command.
    let mut masked = None;
    match START_SLEEP.replace_all(cmd, |c: &Captures<'_>| {
        let visible = masked.get_or_insert_with(|| crate::shell::unquoted(cmd));
        if c.get(1).is_some_and(|prefix| visible[prefix.end()] == b'_') {
            c[0].to_owned()
        } else {
            format!("{}sleep N", &c[1])
        }
    }) {
        Cow::Borrowed(c) => without_waits(c),
        Cow::Owned(c) => Cow::Owned(without_waits(&c).into_owned()),
    }
}

/// Each `timeout` limit in command order, in seconds.
pub(super) fn timeout_limits(cmd: &str) -> Vec<f64> {
    let mut masked = None;
    TIMEOUT
        .captures_iter(cmd)
        .filter_map(|c| {
            let duration = c.get(1)?;
            let visible = masked.get_or_insert_with(|| crate::shell::unquoted(cmd));
            if visible[duration.start()] == b'_' {
                return None;
            }
            let n: f64 = duration.as_str().parse().ok()?;
            let unit = match c.get(2).map_or("", |u| u.as_str()) {
                "m" => 60.0,
                "h" => 3600.0,
                "d" => 86400.0,
                _ => 1.0,
            };
            // A zero duration disables the timeout.
            Some(if n == 0.0 { f64::INFINITY } else { n * unit })
        })
        .collect()
}
