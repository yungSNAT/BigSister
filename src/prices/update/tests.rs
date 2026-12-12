use std::ffi::OsStr;
use std::ops::Deref;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::*;
use crate::prices::BUNDLED;

/// A temporary test folder removed automatically when dropped.
pub(super) struct TestDir(PathBuf);

impl TestDir {
    pub(super) fn as_path(&self) -> &Path {
        &self.0
    }
}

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
        if let Err(err) = std::fs::remove_dir_all(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
            && !std::thread::panicking()
        {
            panic!("failed to remove test temp dir {}: {err}", self.0.display());
        }
    }
}

/// A fresh, empty folder for one test.
pub(super) fn folder(name: &str) -> TestDir {
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- a test fixture folder; no security decision rests on it
    let dir = std::env::temp_dir().join(format!("bigsister-update-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("test folder");
    TestDir(dir)
}

/// The bundled price file with `change` made to it, as bytes.
pub(super) fn bundled_with(change: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Vec<u8> {
    let mut doc: Value = serde_json::from_str(BUNDLED).expect("bundled JSON");
    change(doc.as_object_mut().expect("an object"));
    doc.to_string().into_bytes()
}

/// The bundled price file with claude-opus-5-5 at US$5 per million tokens.
pub(super) fn fetched() -> Vec<u8> {
    bundled_with(|d| {
        d["claude-opus-5-5"]["input_cost_per_token"] = json!(5e-06);
    })
}

/// What a fetch gives.
pub(super) type Fetch = Result<Vec<u8>, String>;

/// No fetch, as without `--prices-update`.
pub(super) const NO_FETCH: Option<fn() -> Fetch> = None;

/// Every day, so that a test of something else holds on any day the suite runs.
pub(super) const ALL_DAYS: RangeInclusive<Date> = Date::MIN..=Date::MAX;

fn opus(prices: &Prices) -> Option<f64> {
    prices.base_usd_per_mtok("claude-opus-5-5")
}

#[test]
fn the_cache_folder_is_absolute_and_bigsister_s_own() {
    if let Some(dir) = cache_dir() {
        assert!(
            dir.is_absolute() && dir.ends_with("bigsister"),
            "{}",
            dir.display()
        );
    }
}

#[test]
fn fetched_prices_pass_whole_or_not_at_all() {
    let models = checked(&fetched()).expect("valid");
    assert_eq!(models["claude-opus-5-5"].usd_per_mtok, Some(5.0));
    for (bytes, err) in [
        (b"\xff".to_vec(), "not UTF-8 text"),
        (b"{\"a\": ".to_vec(), "not valid JSON"),
        (b"[]".to_vec(), "not a JSON object"),
        (
            bundled_with(|d| {
                d["claude-opus-5-5"]["input_cost_per_token"] = json!(-4e-06);
            }),
            "claude-opus-5-5: input_cost_per_token: not a number of at least 0",
        ),
        (
            bundled_with(|d| {
                d.remove("claude-opus-5-5");
            }),
            "claude-opus-5-5, a bundled model, has no usable price",
        ),
        (
            bundled_with(|d| {
                d["claude-opus-5-5"]["input_cost_per_token"] = json!(0);
            }),
            "claude-opus-5-5, a bundled model, has no usable price",
        ),
        (
            bundled_with(|d| {
                d["claude-opus-5-5"]["input_cost_per_token"] = json!(4.1e-05);
            }),
            "claude-opus-5-5 is priced at US$41 per million tokens, over 10 times off the bundled US$4",
        ),
        (
            bundled_with(|d| {
                d["claude-opus-5-5"]["input_cost_per_token"] = json!(3.9e-07);
            }),
            "claude-opus-5-5 is priced at US$0.39 per million tokens, over 10 times off the bundled US$4",
        ),
    ] {
        let got = checked(&bytes).expect_err(err);
        assert!(got.starts_with(err), "{got}");
    }
}

#[test]
fn bundled_prompt_size_tiers_must_keep_their_price_too() {
    let off = bundled_with(|d| {
        d["gpt-6.2-astra"]["input_cost_per_token_above_272k_tokens"] = json!(1.61e-04);
    });
    assert_eq!(
        checked(&off).err().as_deref(),
        Some(
            "gpt-6.2-astra is priced above 272000 tokens at US$161 per million tokens, over 10 times off the bundled US$16"
        )
    );
}

#[test]
fn bundled_models_keep_exactly_their_prompt_size_tiers() {
    let tier = |d: &mut serde_json::Map<String, Value>| {
        d["gpt-6.2-astra"]
            .as_object_mut()
            .expect("an entry")
            .remove("input_cost_per_token_above_272k_tokens")
            .expect("a tier")
    };
    for (bytes, err) in [
        // The review's input: a tier on a model with none, at the US$1,000 cap, would
        // price every Opus 5.5 read at 250 times the bundled price.
        (
            bundled_with(|d| {
                d["claude-opus-5-5"]["input_cost_per_token_above_0k_tokens"] = json!(1e-3);
            }),
            "claude-opus-5-5 has prompt-size tiers above [0] tokens, not the bundled []",
        ),
        (
            bundled_with(|d| {
                d["gpt-6.2-astra"]["input_cost_per_token_above_1000k_tokens"] = json!(1.6e-05);
            }),
            "gpt-6.2-astra has prompt-size tiers above [272000, 1000000] tokens, not the bundled [272000]",
        ),
        (
            bundled_with(|d| {
                tier(d);
            }),
            "gpt-6.2-astra has prompt-size tiers above [] tokens, not the bundled [272000]",
        ),
        (
            bundled_with(|d| {
                let usd = tier(d);
                d["gpt-6.2-astra"]["input_cost_per_token_above_200k_tokens"] = usd;
            }),
            "gpt-6.2-astra has prompt-size tiers above [200000] tokens, not the bundled [272000]",
        ),
    ] {
        assert_eq!(checked(&bytes).err().as_deref(), Some(err));
    }
}

#[test]
fn other_models_priced_0_or_above_1000_dollars_are_dropped() {
    let bytes = bundled_with(|d| {
        d.insert("free".into(), json!({"input_cost_per_token": 0}));
        d.insert("dear".into(), json!({"input_cost_per_token": 1.001e-3}));
        d.insert("top".into(), json!({"input_cost_per_token": 1e-3}));
        d.insert(
            "tiered".into(),
            json!({"input_cost_per_token": 1e-6, "input_cost_per_token_above_200k_tokens": 0}),
        );
    });
    let models = checked(&bytes).expect("valid");
    assert!(!models.contains_key("free"));
    assert!(!models.contains_key("dear"));
    assert!(!models.contains_key("tiered"));
    assert_eq!(models["top"].usd_per_mtok, Some(1000.0));
}

/// A price written as `1e400` in a fetched file is skipped for another model and
/// refused for a bundled one, keeping any earlier fetch.
#[test]
fn a_fetched_1e400_price_is_skipped_unless_its_model_is_bundled() {
    let dir = folder("huge-price");
    let huge = concat!(
        r#"{"huge":{"input_cost_per_token":1e400},"#,
        r#""huge-tier":{"input_cost_per_token":1e-6,"input_cost_per_token_above_200k_tokens":1e400},"#,
    );
    let ok = String::from_utf8(fetched())
        .expect("UTF-8")
        .replacen('{', huge, 1);
    let models = checked(ok.as_bytes()).expect("valid");
    assert!(!models.contains_key("huge") && !models.contains_key("huge-tier"));
    let run = |s: String| {
        current(
            Some(dir.as_path()),
            Some(move || Ok(s.into_bytes())),
            || ALL_DAYS,
            None,
        )
    };
    let kept_ok = |p: &Prices| {
        assert_eq!(p.basis(), "prices_update");
        assert_eq!(opus(p), Some(5.0));
        assert_eq!(p.usd_per_mtok("huge", Default::default), None);
        assert_eq!(p.usd_per_mtok("huge-tier", Default::default), None);
    };
    let (prices, warnings) = run(ok);
    assert!(warnings.is_empty(), "{warnings:?}");
    kept_ok(&prices);
    let saved = std::fs::read(dir.join("prices.json")).expect("cached prices");
    let cached: Value = serde_json::from_slice(&saved).expect("cached JSON");
    let map = cached.as_object().expect("cached object");
    assert!(!map.contains_key("huge") && !map.contains_key("huge-tier"));
    let bad = String::from_utf8(bundled_with(|d| {
        d["claude-opus-5-5"]["input_cost_per_token"] = json!("__HUGE__");
    }))
    .expect("UTF-8")
    .replacen(r#""__HUGE__""#, "1e400", 1);
    let err = "claude-opus-5-5: input_cost_per_token: not a number of at least 0";
    assert_eq!(checked(bad.as_bytes()).expect_err("bundled overflow"), err);
    let (fallback, warnings) = run(bad);
    kept_ok(&fallback);
    assert_eq!(
        std::fs::read(dir.join("prices.json")).expect("preserved"),
        saved
    );
    assert_eq!(
        warnings,
        [format!(
            "--prices-update failed: {err}; using the prices an earlier fetch kept"
        )]
    );
}

#[test]
fn a_fetch_is_kept_and_prices_later_runs() {
    let dir = folder("kept");
    let bytes = fetched();
    let (prices, warnings) = current(
        Some(dir.as_path()),
        Some(|| Ok(bytes.clone())),
        || ALL_DAYS,
        None,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(opus(&prices), Some(5.0));
    assert_eq!(prices.basis(), "prices_update");
    let day = modified_day(&File::open(dir.join("prices.json")).expect("kept")).expect("a day");
    let source = prices.source().expect("fetched");
    assert_eq!(
        source,
        format!(
            "prices fetched from {URL} on {} (UTC) with --prices-update",
            shown(day)
        )
    );
    assert!(prices.note().contains(&source), "{}", prices.note());
    assert!(prices.note().contains("those prices leave out"));
    assert_eq!(std::fs::read(dir.join("prices.json")).expect("kept"), bytes);
    let names: Vec<_> = std::fs::read_dir(&dir)
        .expect("folder")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(names, ["prices.json"], "no part file is left");

    // A later run without the flag uses them.
    let (later, warnings) = current(Some(dir.as_path()), NO_FETCH, || ALL_DAYS, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(opus(&later), Some(5.0));
    assert_eq!(later.source(), Some(source));
}

#[test]
fn a_fetch_keeps_only_the_price_fields_of_the_models_it_prices() {
    let dir = folder("only-prices");
    let mut text = String::from_utf8(bundled_with(|d| {
        d["claude-opus-5-5"]["max_input_tokens"] = json!(1_000_000);
        d.insert("unpriced".into(), json!({"mode": "chat"}));
        d.insert("free".into(), json!({"input_cost_per_token": 0}));
        d.insert("odd".into(), json!(5));
    }))
    .expect("UTF-8");
    // A price with more digits than an f64 holds is kept as the fetched file writes it.
    text.pop();
    text.push_str(r#","precise":{"input_cost_per_token":3.0000000000000001e-06,"input_cost_per_token_above_200k_tokens":6e-06,"input_cost_per_token_batches":1e-06}}"#);
    let (prices, warnings) = current(
        Some(dir.as_path()),
        Some(|| Ok(text.clone().into_bytes())),
        || ALL_DAYS,
        None,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    let kept = std::fs::read_to_string(dir.join("prices.json")).expect("kept");
    assert!(
        kept.contains(r#""precise":{"input_cost_per_token":3.0000000000000001e-06,"input_cost_per_token_above_200k_tokens":6e-06}"#),
        "{kept}"
    );
    let doc: Value = serde_json::from_str(&kept).expect("kept JSON");
    let mut want: Vec<_> = Prices::bundled().models.into_keys().collect();
    want.push("precise".to_owned());
    want.sort();
    let got: Vec<_> = doc
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect();
    assert_eq!(got, want);
    assert_eq!(
        doc["claude-opus-5-5"],
        json!({"input_cost_per_token": 4e-06})
    );

    let (later, warnings) = current(Some(dir.as_path()), NO_FETCH, || ALL_DAYS, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(later.models, prices.models);
}

#[test]
fn a_failed_fetch_keeps_and_uses_the_earlier_prices() {
    let dir = folder("failed");
    let bytes = fetched();
    current(
        Some(dir.as_path()),
        Some(|| Ok(bytes.clone())),
        || ALL_DAYS,
        None,
    );
    let fetches: [Box<dyn FnOnce() -> Fetch>; 3] = [
        Box::new(|| Err("curl failed (exit status: 22)".to_owned())),
        Box::new(|| Ok(b"{}".to_vec())),
        Box::new(|| {
            Ok(bundled_with(|d| {
                d["claude-opus-5-5"]["input_cost_per_token"] = json!(-1);
            }))
        }),
    ];
    for fetch in fetches {
        let (prices, warnings) = current(Some(dir.as_path()), Some(fetch), || ALL_DAYS, None);
        assert_eq!(opus(&prices), Some(5.0));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("--prices-update failed: ")
                && warnings[0].ends_with("; using the prices an earlier fetch kept"),
            "{warnings:?}"
        );
        assert_eq!(std::fs::read(dir.join("prices.json")).expect("kept"), bytes);
    }
}

#[test]
fn a_failed_fetch_with_nothing_kept_uses_the_bundled_prices() {
    let dir = folder("nothing");
    let (prices, warnings) = current(
        Some(dir.as_path()),
        Some(|| Err("boom".to_owned())),
        || ALL_DAYS,
        None,
    );
    assert_eq!(prices.basis(), "bundled");
    assert_eq!(
        warnings,
        ["--prices-update failed: boom; using the bundled prices"]
    );
    assert!(!dir.join("prices.json").exists());
}

#[test]
fn with_no_cache_folder_nothing_is_fetched() {
    let (prices, warnings) = current(
        None,
        Some(|| -> Fetch { panic!("fetched") }),
        || ALL_DAYS,
        None,
    );
    assert_eq!(prices.basis(), "bundled");
    assert_eq!(
        warnings,
        ["--prices-update failed: no cache folder to keep prices in; using the bundled prices"]
    );
    let (prices, warnings) = current(None, NO_FETCH, || ALL_DAYS, None);
    assert_eq!(prices.basis(), "bundled");
    assert!(warnings.is_empty());
}

#[test]
fn prices_that_cannot_be_kept_are_not_used() {
    let dir = folder("unwritable");
    let blocker = dir.join("file");
    std::fs::write(&blocker, "").expect("file");
    let (prices, warnings) = current(
        Some(blocker.join("cache").as_path()),
        Some(|| Ok(fetched())),
        || ALL_DAYS,
        None,
    );
    assert_eq!(prices.basis(), "bundled");
    // Unix also warns that the kept file cannot be read through a file; Windows calls it
    // missing.
    assert!(
        warnings[0].starts_with("--prices-update failed: cannot keep prices in "),
        "{warnings:?}"
    );
}

#[test]
fn kept_prices_older_than_the_bundled_ones_are_not_used() {
    let dir = folder("old");
    let file = dir.join("prices.json");
    std::fs::write(&file, fetched()).expect("kept");
    // 1 November 2026, before the bundled prices were read.
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_491_200);
    File::options()
        .write(true)
        .open(&file)
        .and_then(|f| f.set_modified(old))
        .expect("set the time");
    assert_eq!(*usable_days().start(), READ_ON);
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH, usable_days, None);
    assert_eq!(prices.basis(), "bundled");
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn kept_prices_that_fail_the_checks_are_not_used() {
    let dir = folder("bad");
    std::fs::write(dir.join("prices.json"), "{}").expect("kept");
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH, || ALL_DAYS, None);
    assert_eq!(prices.basis(), "bundled");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].starts_with("kept prices "), "{warnings:?}");
    assert!(warnings[0].contains(" not used: "), "{warnings:?}");

    // A folder in its place cannot be read.
    let dir = folder("folder");
    std::fs::create_dir(dir.join("prices.json")).expect("folder");
    let (prices, warnings) = current(Some(dir.as_path()), NO_FETCH, || ALL_DAYS, None);
    assert_eq!(prices.basis(), "bundled");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

/// The fetch day shown is the kept file's modification day, as a later run reads it,
/// not the time the fetch began (here 18 November 2026).
#[test]
fn the_day_shown_is_the_kept_file_s_own() {
    let dir = folder("day");
    let file = dir.join("prices.json");
    let began = jiff::Timestamp::from_second(1_795_000_000).expect("a time");
    let prices = keep(&file, &fetched(), began, || ALL_DAYS, None).expect("kept");
    let day = modified_day(&File::open(&file).expect("kept")).expect("a day");
    assert_eq!(
        prices.source(),
        Some(format!(
            "prices fetched from {URL} on {} (UTC) with --prices-update",
            shown(day)
        ))
    );
    assert_ne!(shown(day), "18 November 2026");
}

#[test]
fn days_show_as_the_report_writes_them() {
    assert_eq!(shown(jiff::civil::date(2026, 11, 9)), "9 November 2026");
    assert_eq!(shown(READ_ON), super::super::READ);
}

#[test]
fn part_files_are_unique_to_the_process_and_the_time() {
    let now = jiff::Timestamp::from_nanosecond(1_795_000_000_123_456_789).expect("a time");
    let later = jiff::Timestamp::from_nanosecond(1_795_000_000_123_456_790).expect("a time");
    let name = part_name(now);
    assert_eq!(
        name,
        format!(
            "prices.json.{}.1795000000123456789.part",
            std::process::id()
        )
    );
    assert_ne!(name, part_name(later));
}

#[test]
fn a_file_left_at_the_part_name_is_replaced() {
    let dir = folder("part");
    let now = jiff::Timestamp::now();
    std::fs::write(dir.join(part_name(now)), "junk").expect("left part file");
    let prices = keep(&dir.join("prices.json"), &fetched(), now, || ALL_DAYS, None).expect("kept");
    assert_eq!(opus(&prices), Some(5.0));
    assert_eq!(
        std::fs::read(dir.join("prices.json")).expect("kept"),
        fetched()
    );
}

#[cfg(unix)]
#[test]
fn a_link_planted_at_the_part_name_is_not_followed() {
    let dir = folder("link");
    let sentinel = dir.join("sentinel");
    std::fs::write(&sentinel, "keep me").expect("sentinel");
    let cache = dir.join("cache");
    std::fs::create_dir(&cache).expect("cache");
    let now = jiff::Timestamp::now();
    std::os::unix::fs::symlink(&sentinel, cache.join(part_name(now))).expect("link");
    let prices = keep(
        &cache.join("prices.json"),
        &fetched(),
        now,
        || ALL_DAYS,
        None,
    )
    .expect("kept");
    assert_eq!(opus(&prices), Some(5.0));
    assert_eq!(
        std::fs::read_to_string(&sentinel).expect("sentinel"),
        "keep me"
    );
    assert_eq!(
        std::fs::read(cache.join("prices.json")).expect("kept"),
        fetched()
    );
}

#[test]
fn effective_schedules_are_validated_and_pruned_by_updater() {
    let dir = folder("effective-update");
    let bytes = bundled_with(|d| {
        d["claude-opus-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 4e-6,
            "extra_meta": "strip-me"
        }]);
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7,
            "input_cost_per_token_above_100k_tokens": 2e-7
        }]);
        d.insert(
            "dated-only-ok".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 2e-6}]}),
        );
        d.insert(
            "dated-only-bad".into(),
            json!({"effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 0.0}]}),
        );
    });
    let (prices, warnings) = current(Some(dir.as_path()), Some(|| Ok(bytes)), || ALL_DAYS, None);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(prices.models.contains_key("dated-only-ok"));
    assert!(!prices.models.contains_key("dated-only-bad"));
    let kept = std::fs::read_to_string(dir.join("prices.json")).expect("kept");
    assert!(!kept.contains("strip-me"), "{kept}");
    assert!(kept.contains("effective_schedules"), "{kept}");
}

#[test]
fn updater_rejects_bundled_models_with_invalid_or_dated_only_schedules() {
    let dated_only_bundled = bundled_with(|d| {
        d["claude-opus-5-5"] = json!({
            "effective_schedules": [{"effective_from": "2026-01-01T00:00:00Z", "input_cost_per_token": 4e-6}]
        });
    });
    assert!(checked(&dated_only_bundled).is_err());

    let extreme_schedule = bundled_with(|d| {
        d["claude-opus-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 9e-4
        }]);
    });
    assert!(checked(&extreme_schedule).is_err());

    let omitted_tier = bundled_with(|d| {
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7
        }]);
    });
    assert!(checked(&omitted_tier).is_err());

    let shifted_tier = bundled_with(|d| {
        d["claude-haiku-5-5"]["effective_schedules"] = json!([{
            "effective_from": "2026-01-01T00:00:00Z",
            "input_cost_per_token": 1e-7,
            "input_cost_per_token_above_200k_tokens": 2e-7
        }]);
    });
    assert!(checked(&shifted_tier).is_err());
}
