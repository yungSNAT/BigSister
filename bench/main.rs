//! Benchmark kit for docs/transcript-scan-benchmark.md: writes the synthetic corpus,
//! checks each tool's totals against it and prints the results table.
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fmt::Write as _, fs, path::Path, process::ExitCode};
use uuid::Uuid;

const SESSIONS: u64 = 100;
const PAIRS: u64 = 60;
const FILE_BYTES: usize = 257_420;
const NS: Uuid = uuid::uuid!("6b1c3f6e-2d7a-4c1e-9a55-1f0c2b7d9e31");
const FILLER: &str = "lorem ipsum dolor sit amet ";

type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Default, PartialEq)]
struct Totals {
    sessions: u64,
    replies: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
    bytes: u64,
}

impl Totals {
    fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_creation
    }
}

fn id(name: &str) -> String {
    Uuid::new_v5(&NS, name.as_bytes()).to_string()
}

fn line(o: &Value) -> String {
    o.to_string() + "\n"
}

/// Session `s` as (project folder, file name, JSONL body), padded to `FILE_BYTES`.
fn session(s: u64, tot: &mut Totals) -> (String, String, String) {
    let proj = s % 10;
    let sid = id(&format!("session-{s}"));
    let cwd = format!("/home/bench/proj{proj}");
    let (mut lines, mut parent) = (Vec::new(), Value::Null);
    for p in 0..PAIRS {
        let minute = s * PAIRS + p;
        let ts = format!(
            "2026-12-{:02}T{:02}:{:02}:00.000Z",
            2 + minute / 1440,
            minute % 1440 / 60,
            minute % 60
        );
        let u = id(&format!("u-{s}-{p}"));
        lines.push(
            json!({"parentUuid": parent, "isSidechain": false, "userType": "external",
            "cwd": cwd, "sessionId": sid, "version": "2.1.0", "type": "user",
            "message": {"role": "user", "content": format!("Task {p} of session {s}. ")},
            "uuid": u, "timestamp": ts}),
        );
        let a = id(&format!("a-{s}-{p}"));
        let (input, output, cache_read) = (795, 129 + p % 2, 2475);
        let cache_creation = if p == 0 { 200 } else { 0 };
        lines.push(
            json!({"parentUuid": u, "isSidechain": false, "userType": "external",
            "cwd": cwd, "sessionId": sid, "version": "2.1.0", "type": "assistant",
            "requestId": format!("req_{s:03}{p:03}"),
            "message": {"id": format!("msg_{s:03}{p:03}"), "type": "message", "role": "assistant",
                "model": "claude-sonnet-4-5-20250929",
                "content": [{"type": "text", "text": format!("Done with task {p}. ")}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": input, "output_tokens": output,
                    "cache_read_input_tokens": cache_read,
                    "cache_creation_input_tokens": cache_creation}},
            "uuid": a, "timestamp": ts}),
        );
        parent = Value::String(a);
        tot.replies += 1;
        tot.input += input;
        tot.output += output;
        tot.cache_read += cache_read;
        tot.cache_creation += cache_creation;
    }
    let base: usize = lines.iter().map(|o| line(o).len()).sum();
    let (pad, extra) = (
        (FILE_BYTES - base) / lines.len(),
        (FILE_BYTES - base) % lines.len(),
    );
    let mut body = String::with_capacity(FILE_BYTES);
    for (i, o) in lines.iter_mut().enumerate() {
        let n = pad + usize::from(i < extra);
        let text = if o["type"] == "user" {
            &mut o["message"]["content"]
        } else {
            &mut o["message"]["content"][0]["text"]
        };
        let filler: String = FILLER.chars().cycle().take(n).collect();
        *text = Value::String(text.as_str().unwrap_or_default().to_owned() + &filler);
        body += &line(o);
    }
    assert_eq!(body.len(), FILE_BYTES, "session {s}");
    tot.sessions += 1;
    tot.bytes += FILE_BYTES as u64;
    (
        format!("-home-bench-proj{proj}"),
        format!("{sid}.jsonl"),
        body,
    )
}

/// Builds every session, writing each under `root` when given.
fn corpus(root: Option<&Path>) -> Result<Totals> {
    let mut tot = Totals::default();
    for s in 0..SESSIONS {
        let (proj, file, body) = session(s, &mut tot);
        if let Some(root) = root {
            let dir = root.join(proj);
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            fs::write(dir.join(&file), body).map_err(|e| format!("{file}: {e}"))?;
        }
    }
    Ok(tot)
}

fn get(v: &Value, ptr: &str) -> Option<u64> {
    v.pointer(ptr)?.as_u64()
}

fn sum(v: &Value, rows: &str, field: &str) -> Option<u64> {
    v.pointer(rows)?
        .as_array()?
        .iter()
        .map(|r| get(r, field))
        .sum()
}

/// Compares each tool's reported counts with the corpus; returns one line per mismatch.
fn parity(bs: &Value, at: &Value, cb: &Value, t: &Totals) -> Vec<String> {
    let rows = "/detectors/models/tables/0/rows";
    let aud = "/cost_audit/by_provider_model";
    let checks = [
        (
            "bigsister sessions",
            get(bs, "/detectors/cache/summary/sessions"),
            t.sessions,
        ),
        (
            "bigsister replies",
            get(bs, "/detectors/models/summary/replies"),
            t.replies,
        ),
        (
            "bigsister replies skipped",
            get(bs, "/detectors/models/summary/replies_skipped"),
            0,
        ),
        ("bigsister input", sum(bs, rows, "/input_tokens"), t.input),
        (
            "bigsister output",
            sum(bs, rows, "/output_tokens"),
            t.output,
        ),
        (
            "bigsister cache read",
            sum(bs, rows, "/cache_read_tokens"),
            t.cache_read,
        ),
        (
            "bigsister cache write",
            sum(bs, rows, "/cache_write_tokens"),
            t.cache_creation,
        ),
        (
            "agenttrace sessions",
            get(at, "/summary/total_sessions"),
            t.sessions,
        ),
        ("agenttrace skipped", get(at, "/data_health/skipped"), 0),
        ("agenttrace input", sum(at, aud, "/tokens/input"), t.input),
        (
            "agenttrace output",
            sum(at, aud, "/tokens/output"),
            t.output,
        ),
        (
            "agenttrace cache read",
            sum(at, aud, "/tokens/cache_read"),
            t.cache_read,
        ),
        (
            "agenttrace cache write",
            sum(at, aud, "/tokens/cache_write"),
            t.cache_creation,
        ),
        (
            "agenttrace total tokens",
            get(at, "/summary/total_tokens"),
            t.tokens(),
        ),
        (
            "codeburn sessions",
            get(cb, "/overview/sessions"),
            t.sessions,
        ),
        ("codeburn replies", get(cb, "/overview/calls"), t.replies),
        ("codeburn input", get(cb, "/overview/tokens/input"), t.input),
        (
            "codeburn output",
            get(cb, "/overview/tokens/output"),
            t.output,
        ),
        (
            "codeburn cache read",
            get(cb, "/overview/tokens/cacheRead"),
            t.cache_read,
        ),
        (
            "codeburn cache write",
            get(cb, "/overview/tokens/cacheWrite"),
            t.cache_creation,
        ),
    ];
    checks
        .into_iter()
        .filter(|(_, got, want)| *got != Some(*want))
        .map(|(what, got, want)| format!("{what}: got {got:?}, want {want}"))
        .collect()
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// `1234567.891` with `places` decimals becomes `1,234,567.891`.
fn grouped(x: f64, places: usize) -> String {
    let s = format!("{x:.places$}");
    let (int, frac) = s.split_at(s.find('.').unwrap_or(s.len()));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out + frac
}

/// `x` rounded as the table prints it.
fn shown(x: f64, places: usize) -> f64 {
    format!("{x:.places$}").parse().unwrap_or(x)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

const TOOLS: [&str; 3] = ["bs", "at", "cb"];

/// Markdown results table from `results.tsv` (row, tool, trial, ns, max RSS KiB, wait
/// status) and each tool's installed bytes; the first warm trial is discarded. Ratios
/// divide the medians as shown, so readers can check them from the table.
fn table(tsv: &str, payload: [f64; 3]) -> Result<String> {
    // Per row and tool: milliseconds and peak RSS of each kept trial.
    let mut runs: BTreeMap<(&str, &str), [Vec<f64>; 2]> = BTreeMap::new();
    for l in tsv.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let [row, tool, trial, ns, rss, status] = f[..] else {
            return Err(format!("bad results line: {l:?}"));
        };
        if status != "0" {
            return Err(format!(
                "{row} {tool} trial {trial} exited with wait status {status}"
            ));
        }
        if row != "cold-version" && trial == "0" {
            continue;
        }
        let num = |s: &str| s.parse::<f64>().map_err(|e| format!("{l:?}: {e}"));
        let e = runs.entry((row, tool)).or_default();
        e[0].push(num(ns)? / 1e6);
        e[1].push(num(rss)?);
    }
    let mut rows = vec![(
        "Installed payload (bytes)".to_owned(),
        payload,
        payload.map(|b| grouped(b, 0)),
    )];
    for (row, label) in [
        ("cold-version", "Cold `--version`"),
        ("warm-version", "Warm `--version`"),
        ("scan", "100-session JSONL scan"),
    ] {
        let (mut ms, mut rss, mut ms_cell, mut rss_cell) = (
            [0.0; 3],
            [0.0; 3],
            [""; 3].map(String::from),
            [""; 3].map(String::from),
        );
        for (i, tool) in TOOLS.iter().enumerate() {
            let [t, r] = runs
                .remove(&(row, tool))
                .ok_or(format!("no {row} runs for {tool}"))?;
            let (lo, hi) = (
                t.iter().copied().fold(f64::MAX, f64::min),
                t.iter().copied().fold(0.0, f64::max),
            );
            ms[i] = shown(median(t), 3);
            rss[i] = shown(median(r), 0);
            ms_cell[i] = format!(
                "{} ({} to {})",
                grouped(ms[i], 3),
                grouped(lo, 3),
                grouped(hi, 3)
            );
            rss_cell[i] = grouped(rss[i], 0);
        }
        let warm = if row == "scan" { ", warm" } else { "," };
        rows.push((format!("{label}{warm} median (range), ms"), ms, ms_cell));
        rows.push((format!("{label}, peak RSS median, KiB"), rss, rss_cell));
    }
    let mut out = String::from(
        "| Metric | BigSister | agenttrace | CodeBurn | agenttrace / BigSister | CodeBurn / BigSister |\n\
         | --- | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let mut lost = Vec::new();
    for (label, v, cells) in &rows {
        let _ = writeln!(
            out,
            "| {label} | {} | {} | {} | {:.2}x | {:.2}x |",
            cells[0],
            cells[1],
            cells[2],
            v[1] / v[0],
            v[2] / v[0]
        );
        if v[0] >= v[1] || v[0] >= v[2] {
            lost.push(label.as_str());
        }
    }
    if lost.is_empty() {
        let _ = writeln!(
            out,
            "\nBigSister wins all {} rows against both tools.",
            rows.len()
        );
    } else {
        let _ = writeln!(
            out,
            "\nBigSister does not win: {}. Publish nothing.",
            lost.join("; ")
        );
    }
    Ok(out)
}

fn run(args: &[String]) -> Result<String> {
    match args {
        [cmd, root] if cmd == "corpus" => {
            let t = corpus(Some(Path::new(root)))?;
            Ok(format!(
                "{} sessions, {} replies, {} bytes; tokens: {} input, {} output, {} cache read, {} cache write, {} total\n",
                t.sessions, t.replies, t.bytes, t.input, t.output, t.cache_read, t.cache_creation, t.tokens()
            ))
        }
        [cmd, out] if cmd == "parity" => {
            let out = Path::new(out);
            let [bs, at, cb] = ["bs", "at", "cb"].map(|t| read_json(&out.join(format!("{t}.json"))));
            let bad = parity(&bs?, &at?, &cb?, &corpus(None)?);
            if bad.is_empty() {
                Ok("parity: all 3 tools match the corpus\n".into())
            } else {
                Err(format!("parity failed:\n{}", bad.join("\n")))
            }
        }
        [cmd, tsv, bs, at, cb] if cmd == "table" => {
            let tsv = fs::read_to_string(tsv).map_err(|e| format!("{tsv}: {e}"))?;
            let n = |s: &String| s.parse::<f64>().map_err(|e| format!("payload {s:?}: {e}"));
            table(&tsv, [n(bs)?, n(at)?, n(cb)?])
        }
        _ => Err("usage: bench-kit corpus <projects-dir> | parity <out-dir> | table <results.tsv> <bs-bytes> <at-bytes> <cb-bytes>".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(s) => {
            print!("{s}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
