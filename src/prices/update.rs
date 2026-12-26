//! `--prices-update`: fetches current prices with the system's `curl`, checks them and
//! keeps them in the cache folder, where later runs find them.
//!
//! The binary holds no network or TLS code. `curl` runs without a shell, with fixed
//! arguments and the constant [`URL`]: HTTPS only, redirects included, no config file,
//! a time limit and a size cap. Nothing fetched prices a run, or is written, before it
//! passes [`checked`].

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use jiff::civil::Date;
use serde_json::value::RawValue;

use super::{Price, Prices, Rates, Source, is_price, parse};

/// The only address `--prices-update` fetches: LiteLLM's price file, in the format
/// `--prices` reads.
pub const URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

/// The most bytes a fetched or kept price file may hold.
const CAP: u64 = 16 * 1024 * 1024;

/// The day the bundled prices were read ([`super::READ`]); kept prices fetched before it
/// are older than the bundled ones and not used.
const READ_ON: Date = jiff::civil::date(2026, 12, 22);

/// The most a fetched price may be, in US dollars per million tokens, as for
/// `--usd-per-mtok`.
const MOST_USD_PER_MTOK: f64 = 1000.0;

/// The folder fetched prices are kept in: `bigsister` in `%LOCALAPPDATA%` on Windows,
/// `~/Library/Caches` on macOS and `$XDG_CACHE_HOME` or `~/.cache` elsewhere.
#[must_use]
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let dir = std::env::home_dir().map(|h| h.join("Library/Caches"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let dir = xdg_cache(
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::home_dir(),
    );
    dir.filter(|d| d.is_absolute()).map(|d| d.join("bigsister"))
}

/// The folder `$XDG_CACHE_HOME` names, as `xdg`, unless it is empty or relative; else
/// `.cache` in `home`.
#[cfg(any(not(any(windows, target_os = "macos")), test))]
fn xdg_cache(xdg: Option<&std::ffi::OsStr>, home: Option<PathBuf>) -> Option<PathBuf> {
    xdg.map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .or_else(|| home.map(|h| h.join(".cache")))
}

/// The days, in UTC, kept prices may be dated: from the day the bundled prices were read
/// to today, so a file dated later, as a wrong clock or `touch` can leave it, is not used.
#[must_use]
pub fn usable_days() -> RangeInclusive<Date> {
    let today = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    READ_ON..=today.date()
}

/// The prices to use when neither `--prices` nor `--usd-per-mtok` is given, and a
/// warning for each problem met. With `fetch` (`--prices-update`), the prices it fetches,
/// kept in `dir`; without it, or when it fails, the prices an earlier fetch kept in `dir`
/// if they pass [`checked`] and are dated within `days()`, read once a fetch is written;
/// else the bundled ones. Warnings show paths under the home folder `home` from `~`.
pub fn current<F, D>(
    dir: Option<&Path>,
    fetch: Option<F>,
    days: D,
    home: Option<&str>,
) -> (Prices, Vec<String>)
where
    F: FnOnce() -> Result<Vec<u8>, String>,
    D: Fn() -> RangeInclusive<Date>,
{
    let file = dir.map(|d| d.join("prices.json"));
    let mut failed = None;
    if let Some(fetch) = fetch {
        let fetched = match &file {
            Some(file) => {
                fetch().and_then(|bytes| keep(file, &bytes, jiff::Timestamp::now(), &days, home))
            }
            None => Err("no cache folder to keep prices in".to_owned()),
        };
        match fetched {
            Ok(prices) => return (prices, Vec::new()),
            Err(e) => failed = Some(e),
        }
    }
    let mut warnings = Vec::new();
    let prices = match file.as_deref().map(|f| kept(f, &days(), home)) {
        Some(Ok(Some(prices))) => prices,
        Some(Err(e)) => {
            warnings.push(e);
            Prices::bundled()
        }
        _ => Prices::bundled(),
    };
    if let Some(e) = failed {
        let using = if prices.source == Source::Bundled {
            "the bundled prices"
        } else {
            "the prices an earlier fetch kept"
        };
        warnings.insert(0, format!("--prices-update failed: {e}; using {using}"));
    }
    (prices, warnings)
}

/// Fetches [`URL`] with the system's `curl`.
///
/// # Errors
/// Fails when `curl` is not found, cannot run or exits with an error, or the file is over
/// the cap.
pub fn curl() -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(program()?);
    cmd.args(args());
    run(cmd, CAP)
}

/// `curl` from the System32 folder, never from `PATH` or the current folder: an empty
/// or relative `SystemRoot` gives way to `C:\Windows`.
#[cfg(windows)]
fn program() -> Result<PathBuf, String> {
    Ok(windows_curl(std::env::var_os("SystemRoot").as_deref()))
}

/// `curl.exe` in the System32 folder of `root`, or of `C:\Windows` unless `root` is
/// absolute.
#[cfg(any(windows, test))]
fn windows_curl(root: Option<&std::ffi::OsStr>) -> PathBuf {
    let root = root.map(Path::new).filter(|r| r.is_absolute());
    root.unwrap_or(Path::new(r"C:\Windows"))
        .join(r"System32\curl.exe")
}

/// `curl` from `PATH`.
#[cfg(unix)]
fn program() -> Result<PathBuf, String> {
    path_curl(&std::env::var_os("PATH").unwrap_or_default())
}

/// The first runnable `curl` in the absolute folders of `path`. An empty, `.` or other
/// relative entry would search the current folder, often a cloned repository, so it is
/// skipped, as [`crate::programs`] does.
#[cfg(unix)]
fn path_curl(path: &std::ffi::OsStr) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("curl"))
        .find(|f| {
            std::fs::metadata(f).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| "curl not found".to_owned())
}

/// `curl`'s arguments: no config file (`-q` must come first), HTTPS only, at most 2
/// redirects, an error on an HTTP error status, a time limit and the size cap.
fn args() -> Vec<String> {
    let cap = CAP.to_string();
    let agent = format!("bigsister/{}", env!("CARGO_PKG_VERSION"));
    [
        "-q",
        "--fail",
        "--silent",
        "--location",
        "--max-redirs",
        "2",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "60",
        "--max-filesize",
        &cap,
        "--user-agent",
        &agent,
        URL,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// What `cmd` writes to standard output, if it exits successfully and writes at most
/// `cap` bytes; it is stopped once it writes more.
fn run(mut cmd: Command, cap: u64) -> Result<Vec<u8>, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", Path::new(cmd.get_program()).display()))?;
    let read = read_capped(child.stdout.take().expect("stdout is piped"), cap);
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let bytes = read?;
    if status.success() {
        Ok(bytes)
    } else {
        Err(format!("curl failed ({status})"))
    }
}

/// All of `r`, if it holds at most `cap` bytes.
fn read_capped(r: impl Read, cap: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    r.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > cap {
        Err(format!("more than {cap} bytes"))
    } else {
        Ok(bytes)
    }
}

/// The models a fetched price file prices, all or nothing. It must parse as a `--prices`
/// file does, except that a malformed entry of a model not bundled is skipped; it must
/// price a bundled model, and every one it prices must keep exactly its bundled
/// prompt-size tiers, and a price at each, and its base price, within a factor of 10 of
/// the bundled one, which catches a file of another shape or unit; and an entry
/// whose input is priced 0, or whose input or output is priced above
/// [`MOST_USD_PER_MTOK`], at any prompt size, is dropped, so it reads as unpriced (output
/// can be free, as an embedding model's is).
fn checked(bytes: &[u8]) -> Result<HashMap<String, Price>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_owned())?;
    let bundled = Prices::bundled_file();
    let mut models = parse(text, |model| !bundled.contains_key(model))?;
    let mut compared = false;
    for (model, want) in &bundled {
        if let Some(got) = models.get(model) {
            check_bundled_model(model, want, got)?;
            compared = true;
        }
    }
    if !compared {
        return Err("no bundled model has a price".to_owned());
    }
    models.retain(|_, p| {
        let mut output = p
            .output
            .base
            .into_iter()
            .chain(p.output.above.iter().map(|&(_, usd)| usd))
            .chain(p.effective.iter().flat_map(|s| {
                s.output
                    .base
                    .into_iter()
                    .chain(s.output.above.iter().map(|&(_, usd)| usd))
            }));
        p.usd_per_mtok
            .into_iter()
            .chain(p.above.iter().map(|&(_, usd)| usd))
            .chain(p.effective.iter().flat_map(|s| {
                std::iter::once(s.usd_per_mtok).chain(s.above.iter().map(|&(_, usd)| usd))
            }))
            .all(|usd| usd > 0.0 && usd <= MOST_USD_PER_MTOK)
            && output.all(|usd| usd <= MOST_USD_PER_MTOK)
    });
    Ok(models)
}

/// The [`checked`] prices fetched on `day`, with the bundled price of each bundled model
/// they leave out: LiteLLM's file has some only under a provider's prefix (`xai/grok-4.7`).
fn with_bundled(mut models: HashMap<String, Price>, day: Date) -> Prices {
    for (model, price) in Prices::bundled().models {
        models.entry(model).or_insert(price);
    }
    Prices {
        models,
        source: Source::Fetched(shown(day)),
    }
}

fn check_ratio(model: &str, prompt: &str, want: f64, usd: f64) -> Result<(), String> {
    if usd < want / 10.0 || usd > want * 10.0 {
        return Err(format!(
            "{model} is priced{prompt} at US${usd} per million tokens, over 10 times off the bundled US${want}"
        ));
    }
    Ok(())
}

fn check_output_rates(
    model: &str,
    scope: &str,
    bundled: &Rates,
    got: &Rates,
) -> Result<(), String> {
    let (Some(want), Some(usd)) = (bundled.base, got.base) else {
        return Ok(());
    };
    let tiers = |p: &[(u64, f64)]| p.iter().map(|&(most, _)| most).collect::<Vec<_>>();
    if tiers(&bundled.above) != tiers(&got.above) {
        return Err(format!(
            "{model}{scope} has different output prompt-size tiers from the bundle"
        ));
    }
    check_ratio(model, &format!("{scope} for output"), want, usd)?;
    for (&(most, want), &(_, usd)) in bundled.above.iter().zip(&got.above) {
        check_ratio(
            model,
            &format!("{scope} for output above {most} tokens"),
            want,
            usd,
        )?;
    }
    Ok(())
}

fn check_bundled_model(model: &str, bundled: &Price, got: &Price) -> Result<(), String> {
    let tiers = |p: &[(u64, f64)]| p.iter().map(|&(most, _)| most).collect::<Vec<_>>();
    let Some(got_base) = got.usd_per_mtok else {
        return Err(format!("{model}, a bundled model, has no usable price"));
    };
    let want_tiers = tiers(&bundled.above);
    if tiers(&got.above) != want_tiers {
        return Err(format!(
            "{model} has prompt-size tiers above {:?} tokens, not the bundled {want_tiers:?}",
            tiers(&got.above),
        ));
    }
    let want_base = bundled.usd_per_mtok.unwrap_or(0.0);
    check_ratio(model, "", want_base, got_base)?;
    check_output_rates(model, "", &bundled.output, &got.output)?;
    for (&(most, want), &(_, usd)) in bundled.above.iter().zip(&got.above) {
        check_ratio(model, &format!(" above {most} tokens"), want, usd)?;
    }
    for s in &got.effective {
        let sched_tiers = tiers(&s.above);
        if sched_tiers != want_tiers {
            return Err(format!(
                "{model} effective {} has prompt-size tiers above {sched_tiers:?} tokens, not the bundled {want_tiers:?}",
                s.effective_from
            ));
        }
        let eff = format!(" effective {}", s.effective_from);
        check_ratio(model, &eff, want_base, s.usd_per_mtok)?;
        for (&(most, want), &(_, usd)) in bundled.above.iter().zip(&s.above) {
            check_ratio(model, &format!("{eff} above {most} tokens"), want, usd)?;
        }
        check_output_rates(model, &eff, &bundled.output, &s.output)?;
    }
    Ok(())
}

/// The price file `bytes`, whose checked prices are `models`, cut to the entries of those
/// models and to their price fields, each as `bytes` writes it, in sorted order: a small
/// part of a fetched file, which later runs read and check again.
fn only_prices(bytes: &[u8], models: &HashMap<String, Price>) -> Vec<u8> {
    let written: HashMap<String, Box<RawValue>> =
        serde_json::from_slice(bytes).expect("a checked file is a JSON object");
    let kept: BTreeMap<&str, BTreeMap<String, Box<RawValue>>> = models
        .keys()
        .map(|model| {
            let entry: BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(written[model].get()).expect("a priced entry is an object");
            let fields = entry.into_iter().filter_map(|(f, v)| {
                if is_price(&f) {
                    Some((f, v))
                } else if f == "effective_schedules" {
                    let raw_list: Vec<BTreeMap<String, Box<RawValue>>> =
                        serde_json::from_str(v.get()).expect("a checked schedule list");
                    let pruned: Vec<BTreeMap<String, Box<RawValue>>> = raw_list
                        .into_iter()
                        .map(|sched| {
                            sched
                                .into_iter()
                                .filter(|(k, _)| k == "effective_from" || is_price(k))
                                .collect()
                        })
                        .collect();
                    let json = serde_json::to_string(&pruned).expect("JSON text");
                    Some((f, RawValue::from_string(json).expect("valid JSON")))
                } else {
                    None
                }
            });
            (model.as_str(), fields.collect())
        })
        .collect();
    serde_json::to_vec(&kept).expect("JSON text")
}

/// Keeps the prices in `bytes`, once they pass [`checked`], as `file` ([`only_prices`]):
/// written beside it, under a name unique to this process and time `now`, then renamed
/// over it, so a reader never sees
/// part of a file. The prices are dated by the written file's modification day, which
/// the rename keeps and later runs read; a day outside `days()`, read once the file is
/// written, on which later runs would not use them, is refused before the rename, so the
/// earlier kept prices stay.
fn keep(
    file: &Path,
    bytes: &[u8],
    now: jiff::Timestamp,
    days: impl Fn() -> RangeInclusive<Date>,
    home: Option<&str>,
) -> Result<Prices, String> {
    let models = checked(bytes)?;
    let bytes = &only_prices(bytes, &models);
    let dir = file.parent().expect("a file in the cache folder");
    let part = dir.join(part_name(now));
    let cannot = |e| format!("cannot keep prices in {}: {e}", from_home(dir, home));
    // A file left at the part file's name, or a link planted there, is removed, not
    // followed: the new one is created afresh.
    let _ = std::fs::remove_file(&part);
    let written = std::fs::create_dir_all(dir).and_then(|()| {
        File::options()
            .write(true)
            .create_new(true)
            .open(&part)?
            .write_all(bytes)
    });
    let day = written.map_err(cannot).and_then(|()| {
        let day = modified_day(&File::open(&part).map_err(|e| e.to_string())?)?;
        let days = days();
        if days.contains(&day) {
            return Ok(day);
        }
        let (from, to) = (shown(*days.start()), shown(*days.end()));
        let day = shown(day);
        Err(format!(
            "prices dated {day} (UTC) are not used, only those dated {from} to {to}"
        ))
    });
    let kept = day.and_then(|day| std::fs::rename(&part, file).map(|()| day).map_err(cannot));
    if kept.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    sweep(dir);
    Ok(with_bundled(models, kept?))
}

/// Removes the part files in `dir` last written over a day ago, which a run stopped
/// before its rename left; a newer one may be another run's.
fn sweep(dir: &Path) {
    let day_ago = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let modified = entry.metadata().and_then(|m| m.modified());
        let old = modified.is_ok_and(|t| t < day_ago);
        if old && name.starts_with("prices.json.") && name.ends_with(".part") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The part file's name for this process at time `now`: 2 runs sharing a cache folder and
/// a process id, as containers can, still write apart.
fn part_name(now: jiff::Timestamp) -> String {
    format!(
        "prices.json.{}.{}.part",
        std::process::id(),
        now.as_nanosecond()
    )
}

/// The prices an earlier fetch kept as `file`, if it exists and is dated within `days`.
fn kept(
    file: &Path,
    days: &RangeInclusive<Date>,
    home: Option<&str>,
) -> Result<Option<Prices>, String> {
    let read = match File::open(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        opened => opened.map_err(|e| e.to_string()).and_then(|f| {
            let day = modified_day(&f)?;
            if !days.contains(&day) {
                return Ok(None);
            }
            let models = checked(&read_capped(f, CAP)?)?;
            Ok(Some(with_bundled(models, day)))
        }),
    };
    read.map_err(|e| format!("kept prices {} not used: {e}", from_home(file, home)))
}

/// `path` as the report shows paths: from `~` when it is under the home folder `home`.
fn from_home(path: &Path, home: Option<&str>) -> String {
    crate::report::display_path(&path.display().to_string(), home)
}

/// The day, in UTC, `f` was last written.
fn modified_day(f: &File) -> Result<Date, String> {
    let modified = f.metadata().and_then(|m| m.modified());
    let at = jiff::Timestamp::try_from(modified.map_err(|e| e.to_string())?);
    Ok(at
        .map_err(|e| e.to_string())?
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date())
}

/// A day as the report shows it, such as `29 November 2026`.
fn shown(day: Date) -> String {
    day.strftime("%-d %B %Y").to_string()
}

#[cfg(test)]
mod curl_tests;
#[cfg(test)]
mod kept_tests;
#[cfg(test)]
mod tests;
