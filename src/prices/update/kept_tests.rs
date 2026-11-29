//! Which kept prices are used, which fetched entries are skipped, and which part files are
//! swept.

use std::time::{Duration, SystemTime};

use serde_json::json;

use super::tests::{NO_FETCH, bundled_with, fetched, folder};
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
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH);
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
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH);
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
    keep(&dir.join("prices.json"), &fetched(), now).expect("kept");
    assert!(!old.exists());
    assert!(fresh.exists() && other.exists());
}
