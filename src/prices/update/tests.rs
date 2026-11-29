use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::*;
use crate::prices::BUNDLED;

/// A fresh, empty folder for one test.
pub(super) fn folder(name: &str) -> PathBuf {
    // nosemgrep: rust.lang.security.temp-dir.temp-dir -- a test fixture folder; no security decision rests on it
    let dir = std::env::temp_dir().join(format!("bigsister-update-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("test folder");
    dir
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
fn fetched_prices_pass_whole_or_not_at_all() {
    let models = checked(&fetched()).expect("valid");
    assert_eq!(models["claude-opus-5-5"].usd_per_mtok, 5.0);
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
    assert_eq!(models["top"].usd_per_mtok, 1000.0);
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
    text.push_str(r#","precise":{"input_cost_per_token":3.0000000000000001e-06,"input_cost_per_token_batches":1e-06}}"#);
    let (prices, warnings) = current(
        Some(dir.as_path()),
        Some(|| Ok(text.clone().into_bytes())),
        || ALL_DAYS,
        None,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    let kept = std::fs::read_to_string(dir.join("prices.json")).expect("kept");
    assert!(
        kept.contains(r#""precise":{"input_cost_per_token":3.0000000000000001e-06}"#),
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
    for model in &want {
        assert_eq!(
            later.base_usd_per_mtok(model),
            prices.base_usd_per_mtok(model),
            "{model}"
        );
    }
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
