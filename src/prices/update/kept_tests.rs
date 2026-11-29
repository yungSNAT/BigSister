//! Where prices are kept, which kept prices are used, which fetched entries are skipped,
//! and which part files are swept.

use std::time::{Duration, SystemTime};

use serde_json::json;

use super::tests::{ALL_DAYS, NO_FETCH, bundled_with, fetched, folder};
use super::*;

/// Sets `file`'s modification time to `secs` seconds after 1970.
fn dated(file: &Path, secs: u64) {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    File::options()
        .write(true)
        .open(file)
        .and_then(|f| f.set_modified(at))
        .expect("set the time");
}

/// A kept file dated 1 January 2099, as `touch -d 2099-01-01` leaves it, would outrank
/// every later release's bundled prices.
#[test]
fn kept_prices_dated_after_today_are_not_used() {
    let dir = folder("future");
    let file = dir.join("prices.json");
    std::fs::write(&file, fetched()).expect("kept");
    dated(&file, 4_070_908_800);
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH, usable_days, None);
    assert_eq!(prices.basis(), "bundled");
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// A fetch on the day the bundled prices were read (here at noon UTC on 24 November
/// 2026) is used, so a run on a release's own day does not fall back to them silently.
#[test]
fn kept_prices_dated_the_day_the_bundled_prices_were_read_are_used() {
    let dir = folder("read-on");
    let file = dir.join("prices.json");
    std::fs::write(&file, fetched()).expect("kept");
    dated(&file, 1_795_521_600);
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH, usable_days, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(prices.basis(), "prices_update");
}

/// One malformed entry amongst thousands of other models' does not fail a fetch; a
/// malformed bundled model's still does.
#[test]
fn a_malformed_entry_is_skipped_unless_its_model_is_bundled() {
    let bytes = bundled_with(|d| {
        d.insert("null".into(), json!({"input_cost_per_token": null}));
        d.insert(
            "million".into(),
            json!({"input_cost_per_token": 1e-6, "input_cost_per_token_above_1m_tokens": 2e-6}),
        );
    });
    let models = checked(&bytes).expect("valid");
    assert!(!models.contains_key("null") && !models.contains_key("million"));
    assert_eq!(models["claude-opus-5-5"].usd_per_mtok, 4.0);
    let bad = bundled_with(|d| {
        d["claude-opus-5-5"]["input_cost_per_token"] = json!(null);
    });
    assert_eq!(
        checked(&bad).err().as_deref(),
        Some("claude-opus-5-5: input_cost_per_token: not a number of at least 0")
    );
}

/// A fetch removes the part files a killed run left over a day ago; a newer one may be
/// another run's, and other files are not touched.
#[test]
fn part_files_left_over_a_day_ago_are_swept() {
    let dir = folder("sweep");
    let now = jiff::Timestamp::now();
    let secs = u64::try_from(now.as_second()).expect("after 1970");
    let old = dir.join("prices.json.1.2.part");
    let fresh = dir.join("prices.json.3.4.part");
    let other = dir.join("other.json.5.6.part");
    for file in [&old, &fresh, &other] {
        std::fs::write(file, "part").expect("part file");
        dated(file, secs - 2 * 86_400);
    }
    dated(&fresh, secs - 3_600);
    keep(&dir.join("prices.json"), &fetched(), now, || ALL_DAYS, None).expect("kept");
    assert!(!old.exists());
    assert!(fresh.exists() && other.exists());
}

/// A fetch later runs would not use, as with a clock behind the bundled prices' day, is
/// refused with its day, and the earlier kept prices stay.
#[test]
fn a_fetch_dated_outside_the_usable_days_is_refused_with_its_day() {
    let dir = folder("outside");
    let file = dir.join("prices.json");
    std::fs::write(&file, "earlier").expect("earlier prices");
    let later = jiff::civil::date(2999, 1, 1)..=jiff::civil::date(2999, 12, 31);
    let now = jiff::Timestamp::now();
    let err = keep(&file, &fetched(), now, || later.clone(), None).expect_err("refused");
    let day = err
        .strip_prefix("prices dated ")
        .and_then(|e| {
            e.strip_suffix(
                " (UTC) are not used, only those dated 1 January 2999 to 31 December 2999",
            )
        })
        .expect(&err);
    assert!(Date::strptime("%d %B %Y", day).is_ok(), "{err}");
    assert_eq!(std::fs::read_to_string(&file).expect("kept"), "earlier");
    assert_eq!(
        std::fs::read_dir(&dir).expect("folder").count(),
        1,
        "no part file is left"
    );
}

/// When the rename fails, here onto a folder, the part file goes and the warnings show
/// the cache folder from `~`.
#[test]
fn a_failed_rename_leaves_no_part_file_and_paths_show_from_home() {
    let dir = folder("rename");
    let cache = dir.join("cache");
    std::fs::create_dir_all(cache.join("prices.json")).expect("a folder in the way");
    let home = crate::report::display_path(&dir.display().to_string(), None);
    let fetch = Some(|| Ok(fetched()));
    let (prices, warnings) = current(Some(cache.as_path()), fetch, || ALL_DAYS, Some(&home));
    assert_eq!(prices.basis(), "bundled");
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].starts_with("--prices-update failed: cannot keep prices in ~/cache: "),
        "{warnings:?}"
    );
    assert!(
        warnings[1].starts_with("kept prices ~/cache/prices.json not used: "),
        "{warnings:?}"
    );
    assert_eq!(
        std::fs::read_dir(&cache).expect("folder").count(),
        1,
        "no part file is left"
    );
}

/// An empty or relative `XDG_CACHE_HOME` gives way to `~/.cache`.
#[test]
fn a_relative_or_empty_xdg_cache_home_is_not_used() {
    let home = PathBuf::from(if cfg!(windows) { r"C:\home" } else { "/home/u" });
    let xdg = home.join("xdg");
    let fallback = Some(home.join(".cache"));
    for value in ["", "cache", "./cache"] {
        let got = xdg_cache(Some(std::ffi::OsStr::new(value)), Some(home.clone()));
        assert_eq!(got, fallback, "{value:?}");
    }
    assert_eq!(xdg_cache(None, Some(home.clone())), fallback);
    assert_eq!(xdg_cache(Some(xdg.as_os_str()), Some(home)), Some(xdg));
    assert_eq!(xdg_cache(None, None), None);
}

/// A key repeated inside the entry of a model not bundled skips that entry; inside a
/// bundled model's entry it still refuses the file.
#[test]
fn a_repeated_key_inside_an_entry_is_skipped_unless_its_model_is_bundled() {
    let bundled = String::from_utf8(bundled_with(|_| {})).expect("UTF-8");
    let dup = r#"{"dup": {"input_cost_per_token": 1e-6, "input_cost_per_token": 2e-6}, "#;
    let models = checked(bundled.replacen('{', dup, 1).as_bytes()).expect("valid");
    assert!(!models.contains_key("dup"));
    let opus = r#""claude-opus-5-5":{"#;
    let bad = bundled.replacen(opus, &format!("{opus}\"input_cost_per_token\":4e-6,"), 1);
    assert_ne!(bad, bundled);
    // No line and column: serde counts them from the entry's start, not the file's.
    let err = checked(bad.as_bytes()).expect_err("a bundled entry stays strict");
    assert_eq!(
        err,
        "claude-opus-5-5: input_cost_per_token appears twice in one object"
    );
}

/// The usable days are read after the fetch, so a fetch that ends past UTC midnight is
/// judged by the day it ends on: here no day is usable until the fetch is done.
#[test]
fn the_usable_days_are_read_after_the_fetch() {
    let dir = folder("midnight");
    let done = std::cell::Cell::new(false);
    let fetch = || {
        done.set(true);
        Ok(fetched())
    };
    let days = || {
        if done.get() {
            ALL_DAYS
        } else {
            Date::MIN..=Date::MIN
        }
    };
    let (prices, warnings) = current(Some(dir.as_path()), Some(fetch), days, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(prices.basis(), "prices_update");
}

/// The usable days are read once the fetch is written, so a fetch whose file is dated
/// just past UTC midnight is judged by that day: here no day is usable until a part file
/// exists.
#[test]
fn the_usable_days_are_read_once_the_fetch_is_written() {
    let dir = folder("written");
    let days = || {
        let parts = std::fs::read_dir(&dir).into_iter().flatten().flatten();
        if parts
            .map(|e| e.file_name())
            .any(|name| name.to_string_lossy().ends_with(".part"))
        {
            ALL_DAYS
        } else {
            Date::MIN..=Date::MIN
        }
    };
    let fetch = Some(|| Ok(fetched()));
    let (prices, warnings) = current(Some(dir.as_path()), fetch, days, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(prices.basis(), "prices_update");
}
