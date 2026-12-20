//! The waits that make the runs of a polling loop one command: PowerShell's
//! `Start-Sleep` beside `sleep`, and the `timeout` limit a retry raises.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::shell::without_waits;

/// PowerShell's `Start-Sleep` with its duration, named (`-Seconds`, `-s`,
/// `-Milliseconds`, `-m`) or by position, in any case.
static START_SLEEP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(^|[\s;&|({])start-sleep(?:\s+-(?:seconds|s|milliseconds|m))?\s+\d+(?:\.\d+)?\b",
    )
    .expect("valid regex")
});

/// A `timeout` limit, as [`without_waits`] reads one, with its unit.
static TIMEOUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s;&|(])timeout\s+(\d+(?:\.\d+)?)([smhd]?)\b").expect("valid regex")
});

/// `cmd` with each `Start-Sleep` written as `sleep N`, and each `sleep` and `timeout`
/// duration as `N`.
pub(super) fn key(cmd: &str) -> Cow<'_, str> {
    match START_SLEEP.replace_all(cmd, "${1}sleep N") {
        Cow::Borrowed(c) => without_waits(c),
        Cow::Owned(c) => Cow::Owned(without_waits(&c).into_owned()),
    }
}

/// The longest `timeout` limit in `cmd`, in seconds.
pub(super) fn timeout_limit(cmd: &str) -> Option<f64> {
    TIMEOUT
        .captures_iter(cmd)
        .filter_map(|c| {
            let n: f64 = c.get(1)?.as_str().parse().ok()?;
            let unit = match c.get(2).map_or("", |u| u.as_str()) {
                "m" => 60.0,
                "h" => 3600.0,
                "d" => 86400.0,
                _ => 1.0,
            };
            Some(n * unit)
        })
        .reduce(f64::max)
}
