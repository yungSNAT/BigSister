use super::*;
use sha2::{Digest, Sha256};

fn want() -> Totals {
    Totals {
        sessions: 100,
        replies: 6_000,
        input: 4_770_000,
        output: 777_000,
        cache_read: 14_850_000,
        cache_creation: 20_000,
        bytes: 25_742_000,
    }
}

#[test]
fn corpus_matches_the_published_recheck_byte_for_byte() {
    let (mut tot, mut hash) = (Totals::default(), Sha256::new());
    let mut first = None;
    for s in 0..SESSIONS {
        let (proj, file, body) = session(s, &mut tot);
        first.get_or_insert((proj, file));
        hash.update(body.as_bytes());
    }
    assert_eq!(tot, want());
    assert_eq!(tot.tokens(), 20_417_000);
    assert_eq!(
        first.unwrap(),
        (
            "-home-bench-proj0".into(),
            "0587591d-764a-50aa-9fb4-e736481b4a51.jsonl".into()
        )
    );
    // SHA-256 of all 100 files in session order, as the 14 December 2026 re-check wrote them.
    let digest: [u8; 32] = hash.finalize().into();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        "5bfef15e799ddaae58f8b5e8403d4f55895b14add839bbbdc411bdf7f7233580"
    );
}

#[test]
fn corpus_writes_every_session_file() {
    let root = env::temp_dir().join(format!("bench-kit-test-{}", std::process::id()));
    assert_eq!(corpus(Some(&root)).unwrap(), want());
    let files: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .flat_map(|d| fs::read_dir(d.unwrap().path()).unwrap())
        .map(|f| f.unwrap().metadata().unwrap().len())
        .collect();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(files.len(), 100);
    assert!(files.iter().all(|&n| n == FILE_BYTES as u64));
    // A file in place of the folder is reported, not a panic.
    let blocked = env::temp_dir().join(format!("bench-kit-file-{}", std::process::id()));
    fs::write(&blocked, "").unwrap();
    assert!(corpus(Some(&blocked)).is_err());
    fs::remove_file(&blocked).unwrap();
}

fn outputs() -> (Value, Value, Value) {
    let bs = json!({"detectors": {
        "cache": {"summary": {"sessions": 100}},
        "models": {"summary": {"replies": 6000, "replies_skipped": 0},
            "tables": [{"rows": [
                {"input_tokens": 4_000_000, "output_tokens": 700_000, "cache_read_tokens": 14_000_000, "cache_write_tokens": 20_000},
                {"input_tokens": 770_000, "output_tokens": 77_000, "cache_read_tokens": 850_000, "cache_write_tokens": 0}]}]}}});
    let at = json!({"summary": {"total_sessions": 100, "total_tokens": 20_417_000},
        "data_health": {"skipped": 0},
        "cost_audit": {"by_provider_model": [{"tokens":
            {"input": 4_770_000, "output": 777_000, "cache_read": 14_850_000, "cache_write": 20_000}}]}});
    let cb = json!({"overview": {"sessions": 100, "calls": 6000, "tokens":
        {"input": 4_770_000, "output": 777_000, "cacheRead": 14_850_000, "cacheWrite": 20_000}}});
    (bs, at, cb)
}

#[test]
fn parity_passes_only_when_every_count_matches() {
    let (mut bs, mut at, cb) = outputs();
    assert_eq!(parity(&bs, &at, &cb, &want()), Vec::<String>::new());
    bs["detectors"]["models"]["summary"]["replies_skipped"] = json!(3);
    at["cost_audit"]["by_provider_model"][0]["tokens"]["output"] = json!("777000");
    assert_eq!(
        parity(&bs, &at, &json!({}), &want()),
        [
            "bigsister replies skipped: got Some(3), want 0",
            "agenttrace output: got None, want 777000",
            "codeburn sessions: got None, want 100",
            "codeburn replies: got None, want 6000",
            "codeburn input: got None, want 4770000",
            "codeburn output: got None, want 777000",
            "codeburn cache read: got None, want 14850000",
            "codeburn cache write: got None, want 20000",
        ]
    );
}

#[test]
fn parity_command_reads_the_three_outputs() {
    let dir = env::temp_dir().join(format!("bench-kit-parity-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (bs, at, cb) = outputs();
    for (name, v) in [("bs", &bs), ("at", &at), ("cb", &cb)] {
        fs::write(dir.join(format!("{name}.json")), v.to_string()).unwrap();
    }
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let d = dir.to_str().unwrap();
    assert_eq!(
        run(&args(&["parity", d])).unwrap(),
        "parity: all 3 tools match the corpus\n"
    );
    fs::write(dir.join("cb.json"), "{}").unwrap();
    assert!(
        run(&args(&["parity", d]))
            .unwrap_err()
            .starts_with("parity failed:\ncodeburn sessions")
    );
    fs::write(dir.join("at.json"), "not json").unwrap();
    assert!(run(&args(&["parity", d])).unwrap_err().contains("at.json"));
    fs::remove_dir_all(&dir).unwrap();
    assert!(run(&args(&["parity", d])).unwrap_err().contains("bs.json"));
    assert!(run(&args(&["corpus"])).unwrap_err().starts_with("usage:"));
}

/// Results lines for one row: trial 0 and 3 more trials per tool, at `ms` milliseconds
/// and `rss` KiB (plus the trial number).
fn trials(row: &str, ms: [u64; 3], rss: [u64; 3]) -> String {
    let mut s = String::new();
    for t in 0..4 {
        for (i, tool) in TOOLS.iter().enumerate() {
            let _ = writeln!(
                s,
                "{row}\t{tool}\t{t}\t{}\t{}\t0",
                (ms[i] + t) * 1_000_000,
                rss[i] + t
            );
        }
    }
    s
}

#[test]
fn table_formats_medians_ratios_and_the_verdict() {
    let tsv = trials("cold-version", [20, 40, 1500], [1000, 5000, 150_000])
        + &trials("warm-version", [1, 3, 800], [960, 5700, 153_000])
        + &trials("scan", [30, 50, 1900], [10_800, 29_500, 216_000]);
    let out = table(&tsv, [7_644_584.0, 11_721_312.0, 46_545_788.0]).unwrap();
    assert!(
        out.contains(
            "| Installed payload (bytes) | 7,644,584 | 11,721,312 | 46,545,788 | 1.53x | 6.09x |"
        ),
        "{out}"
    );
    // Cold keeps trial 0: median of 20, 21, 22 and 23 ms.
    assert!(
        out.contains("| Cold `--version`, median (range), ms | 21.500 (20.000 to 23.000) |"),
        "{out}"
    );
    // Warm drops trial 0: median of 2, 3 and 4 ms.
    assert!(
        out.contains("| Warm `--version`, median (range), ms | 3.000 (2.000 to 4.000) | 5.000"),
        "{out}"
    );
    assert!(
        out.contains(
            "| 100-session JSONL scan, peak RSS median, KiB | 10,802 | 29,502 | 216,002 |"
        ),
        "{out}"
    );
    assert!(
        out.ends_with("\nBigSister wins all 7 rows against both tools.\n"),
        "{out}"
    );

    let lose = table(&tsv, [12_000_000.0, 11_721_312.0, 46_545_788.0]).unwrap();
    assert!(
        lose.ends_with("\nBigSister does not win: Installed payload (bytes). Publish nothing.\n"),
        "{lose}"
    );
}

#[test]
fn table_rejects_failed_or_malformed_runs() {
    let p = [1.0; 3];
    assert_eq!(
        table("scan\tbs\t1\t5\t6\t256\n", p).unwrap_err(),
        "scan bs trial 1 exited with wait status 256"
    );
    assert!(
        table("scan\tbs\t1\n", p)
            .unwrap_err()
            .starts_with("bad results line")
    );
    assert!(
        table("scan\tbs\t1\tx\t6\t0\n", p)
            .unwrap_err()
            .contains("invalid float")
    );
    assert_eq!(table("", p).unwrap_err(), "no cold-version runs for bs");
}

#[test]
fn table_command_reads_results_and_payloads() {
    let path = env::temp_dir().join(format!("bench-kit-table-{}.tsv", std::process::id()));
    let tsv = trials("cold-version", [2, 4, 9], [1, 5, 9])
        + &trials("warm-version", [1, 3, 8], [1, 5, 9])
        + &trials("scan", [3, 5, 9], [1, 5, 9]);
    fs::write(&path, tsv).unwrap();
    let p = path.to_str().unwrap().to_string();
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(
        run(&args(&["table", &p, "1", "2", "3"]))
            .unwrap()
            .contains("wins all 7 rows")
    );
    assert!(
        run(&args(&["table", &p, "1", "x", "3"]))
            .unwrap_err()
            .starts_with("payload \"x\"")
    );
    fs::remove_file(&path).unwrap();
    assert!(run(&args(&["table", &p, "1", "2", "3"])).is_err());
}

#[test]
fn grouped_inserts_thousands_separators() {
    assert_eq!(grouped(1_931.606_4, 3), "1,931.606");
    assert_eq!(grouped(46_545_788.0, 0), "46,545,788");
    assert_eq!(grouped(960.0, 0), "960");
    assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
    assert_eq!(shown(846.865_4, 3) / shown(1.051_49, 3), 846.865 / 1.051);
}
