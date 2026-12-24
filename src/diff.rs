//! Side-by-side comparison (`bigsister diff <before> <after>`) across 2 session folders
//! or time windows so configuration and hook changes can be verified in numbers.

mod baseline;
mod table;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use jiff::Timestamp;

use crate::cli::Cli;
use crate::detectors::{cache, models, polls, rereads, schemas};
use crate::prices::Prices;
use crate::programs::Programs;
use crate::report::{Meta, Opts, Section, display_path, rfc3339};
use crate::scan::{Agent, Detector, Memory, RootStats, scan_memory_range_dyn, scan_range_dyn};
use crate::{
    allows_agent, folder_problem, price, read_prices, render_report, resolve_roots, sample,
    single_agent, time, window_start,
};
use baseline::{BASELINE_SCHEMA_VERSION, SavedBaseline, load_baseline, write_baseline};
use table::{Snapshot, build_section, delta_breaches, round2};

/// Parsed `<before>` or `<after>` target.
enum Target {
    Window {
        since: Timestamp,
        until: Timestamp,
        label: String,
    },
    Dir {
        path: PathBuf,
        label: String,
    },
    Baseline {
        baseline: Box<SavedBaseline>,
        label: String,
    },
}

struct Measured {
    snap: Snapshot,
    stats: Vec<RootStats>,
    skipped: Vec<String>,
    agent: String,
    basis: String,
    usd_per_mtok: Option<f64>,
    pricing_fingerprint: Option<String>,
}

fn check_compat(a: &Measured, b: &Measured) -> Result<(), String> {
    if a.agent != b.agent {
        return Err(format!(
            "diff compares incompatible agent scopes: before uses '{}' vs after uses '{}'; pass matching --agent",
            a.agent, b.agent
        ));
    }
    if a.basis != b.basis
        || a.usd_per_mtok != b.usd_per_mtok
        || a.pricing_fingerprint != b.pricing_fingerprint
    {
        return Err(format!(
            "diff compares incompatible pricing bases: before uses '{}' ({:?}) vs after uses '{}' ({:?}); pass matching --usd-per-mtok or --prices",
            a.basis, a.usd_per_mtok, b.basis, b.usd_per_mtok
        ));
    }
    Ok(())
}

fn merge_stats(a: &mut Measured, b: Measured, left: &Target, right: &Target) {
    note_empty(
        &mut a.skipped,
        [(left.label(), &a.stats), (right.label(), &b.stats)],
    );
    a.stats.extend(b.stats);
    let extra: Vec<String> = b
        .skipped
        .into_iter()
        .filter(|n| !a.skipped.contains(n))
        .collect();
    a.skipped.extend(extra);
}

/// Runs `bigsister diff <before> <after>` and returns the rendered report, exit code (3 on
/// `--fail-on-delta` breach, else 0) and any breach messages.
///
/// # Errors
/// Returns a message when a target window, folder, saved baseline, `--fail-on-delta` metric,
/// or `--prices` is invalid.
pub fn run(
    cli: &Cli,
    before: &str,
    after: &str,
    fail_on_delta: &[(String, f64)],
) -> Result<(String, u8, Vec<String>), String> {
    let now = Timestamp::now();
    let home = std::env::home_dir().map(|h| display_path(&h.display().to_string(), None));
    let left = parse_target(before, now, home.as_deref())?;
    let right = parse_target(after, now, home.as_deref())?;
    if cli.sample && (matches!(left, Target::Dir { .. }) || matches!(right, Target::Dir { .. })) {
        return Err(
            "--sample cannot be used with session folders; pass START..END time windows or saved baseline files instead"
                .to_owned(),
        );
    }
    let prices = Rc::new(read_prices(cli, home.as_deref())?);
    let programs = Rc::new(Programs::from_env());
    let opts = Opts {
        limit: usize::MAX,
        home: home.clone(),
        usd_per_mtok: cli.usd_per_mtok,
        prices_source: prices.source(),
        ..Opts::default()
    };
    let mut a = measure_target(cli, &left, home.as_deref(), &prices, &programs, &opts)?;
    let b = measure_target(cli, &right, home.as_deref(), &prices, &programs, &opts)?;
    check_compat(&a, &b)?;
    let a_files: u64 = a.stats.iter().map(|r| r.files_with_records).sum();
    let b_files: u64 = b.stats.iter().map(|r| r.files_with_records).sum();
    let breaches = delta_breaches(&a.snap, &b.snap, a_files, b_files, fail_on_delta)?;
    let section = build_section(
        left.label(),
        right.label(),
        &a.snap,
        &b.snap,
        &a.basis,
        cli.limit,
    );
    merge_stats(&mut a, b, &left, &right);
    let meta = Meta {
        since: left.since().min(right.since()),
        roots: &a.stats,
        skipped_roots: &a.skipped,
        home: home.as_deref(),
        records_scanned: a.stats.iter().any(|r| r.files_with_records > 0),
    };
    let code = if breaches.is_empty() { 0 } else { 3 };
    Ok((render_report(cli, &meta, &[section]), code, breaches))
}

fn collect_files_by_agent(stats: &[RootStats]) -> std::collections::BTreeMap<String, u64> {
    let mut map = std::collections::BTreeMap::new();
    for r in stats {
        if r.files_with_records > 0 {
            *map.entry(r.agent.name().to_owned()).or_insert(0) += r.files_with_records;
        }
    }
    map
}

/// Measures the current `--since` window (or `--sample`) and writes a content-free JSON baseline.
///
/// # Errors
/// Returns a message when `--since`, `--prices`, or the output path is invalid or cannot be written.
pub fn save_baseline(cli: &Cli, out: &Path, label: Option<&str>) -> Result<String, String> {
    if let Ok(meta) = std::fs::symlink_metadata(out)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to write baseline through symlink: {}",
            out.display()
        ));
    }
    let now = Timestamp::now();
    let since = window_start(cli)?.unwrap_or(Timestamp::MAX);
    let home = std::env::home_dir().map(|h| display_path(&h.display().to_string(), None));
    let prices = Rc::new(read_prices(cli, home.as_deref())?);
    let programs = Rc::new(Programs::from_env());
    let opts = Opts {
        limit: usize::MAX,
        home: home.clone(),
        usd_per_mtok: cli.usd_per_mtok,
        prices_source: prices.source(),
        ..Opts::default()
    };
    let target = Target::Window {
        since,
        until: now,
        label: label.unwrap_or(&cli.since).to_owned(),
    };
    let measured = measure_target(cli, &target, home.as_deref(), &prices, &programs, &opts)?;
    let files_by_agent = collect_files_by_agent(&measured.stats);
    let files_with_records = files_by_agent.values().sum();
    let baseline = SavedBaseline {
        schema_version: BASELINE_SCHEMA_VERSION,
        saved_at: rfc3339(now),
        label: target.label().to_owned(),
        agent: measured.agent,
        basis: measured.basis,
        usd_per_mtok: measured.usd_per_mtok,
        pricing_fingerprint: measured.pricing_fingerprint,
        files_with_records,
        files_by_agent,
        snapshot: measured.snap,
    };
    write_baseline(out, &baseline)?;
    Ok(format!(
        "saved baseline '{}' ({} turns, {} input tokens, {} files) to {}\n",
        crate::printable(&baseline.label),
        baseline.snapshot.turns,
        baseline.snapshot.input_total,
        baseline.files_with_records,
        display_path(&out.display().to_string(), home.as_deref()),
    ))
}

/// Adds a note for each side, `(label, stats)`, with no record in the window, as the
/// report's own line weighs both sides together.
fn note_empty(notes: &mut Vec<String>, sides: [(&str, &[RootStats]); 2]) {
    for (side, stats) in sides {
        if !stats.iter().any(|r| r.files_with_records > 0) {
            notes.push(format!("{side}: {}", crate::report::NOTHING_SCANNED));
        }
    }
}

impl Target {
    fn label(&self) -> &str {
        match self {
            Target::Window { label, .. }
            | Target::Dir { label, .. }
            | Target::Baseline { label, .. } => label,
        }
    }

    fn since(&self) -> Timestamp {
        match self {
            Target::Window { since, .. } => *since,
            Target::Dir { .. } | Target::Baseline { .. } => Timestamp::UNIX_EPOCH,
        }
    }
}

fn parse_target(spec: &str, now: Timestamp, home: Option<&str>) -> Result<Target, String> {
    let path = PathBuf::from(spec);
    if spec != ".."
        && !spec.contains(['/', '\\'])
        && !path.is_dir()
        && !path.is_file()
        && let Some((raw_start, raw_end)) = spec.split_once("..")
    {
        let start = parse_bound(raw_start, now, spec)?;
        let end = parse_bound(raw_end, now, spec)?;
        if start >= end {
            return Err(format!("diff window '{spec}': start must be before end"));
        }
        return Ok(Target::Window {
            since: start,
            until: end,
            label: format!("{}..{}", rfc3339(start), rfc3339(end)),
        });
    }
    let label = display_path(&path.display().to_string(), home);
    if path.is_file() {
        let baseline = load_baseline(&path, &label)?;
        let display_label = if baseline.label.is_empty() {
            label
        } else {
            crate::printable(&baseline.label)
        };
        return Ok(Target::Baseline {
            baseline: Box::new(baseline),
            label: display_label,
        });
    }
    if let Some(problem) = folder_problem(&path) {
        return Err(format!("diff folder {problem}: {label}"));
    }
    Ok(Target::Dir { path, label })
}

fn parse_bound(raw: &str, now: Timestamp, spec: &str) -> Result<Timestamp, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("now") {
        return Ok(now);
    }
    time::parse_since(trimmed, now)
        .map_err(|_| {
            format!(
                "diff window '{spec}': expected START..END using 7d, 24h, YYYY-MM-DD, RFC 3339 or now"
            )
        })?
        .ok_or_else(|| format!("diff window '{spec}': bound '{trimmed}' is out of range"))
}

fn measure_target(
    cli: &Cli,
    target: &Target,
    home: Option<&str>,
    prices: &Rc<Prices>,
    programs: &Rc<Programs>,
    opts: &Opts,
) -> Result<Measured, String> {
    match target {
        Target::Baseline { baseline, .. } => Ok(Measured {
            snap: baseline.snapshot.clone(),
            stats: baseline.root_stats(),
            skipped: Vec::new(),
            agent: baseline.agent.clone(),
            basis: baseline.basis.clone(),
            usd_per_mtok: baseline.usd_per_mtok,
            pricing_fingerprint: baseline.pricing_fingerprint.clone(),
        }),
        Target::Window { since, until, .. } => measure(
            cli,
            ScanSource::Window {
                since: *since,
                until: *until,
            },
            home,
            prices,
            programs,
            opts,
        ),
        Target::Dir { path, .. } => {
            measure(cli, ScanSource::Dir(path), home, prices, programs, opts)
        }
    }
}

enum ScanSource<'a> {
    Window { since: Timestamp, until: Timestamp },
    Dir(&'a Path),
}

fn measure(
    cli: &Cli,
    target: ScanSource<'_>,
    home: Option<&str>,
    prices: &Rc<Prices>,
    programs: &Rc<Programs>,
    opts: &Opts,
) -> Result<Measured, String> {
    let mut models_det = models::Models::new(Rc::clone(prices));
    let mut cache_det = cache::Cache::new(prices);
    let mut rereads_det = rereads::Rereads::default();
    let mut polls_det = polls::Polls::new(Rc::clone(programs));
    let mut schemas_det = schemas::Schemas::default();
    let (stats, skipped) = {
        let mut dets: [&mut (dyn Detector + 'static); 5] = [
            &mut models_det,
            &mut cache_det,
            &mut rereads_det,
            &mut polls_det,
            &mut schemas_det,
        ];
        scan_target(cli, target, home, prices, &mut dets)?
    };
    let exact_models = models_det.diff_totals(opts.usd_per_mtok);
    let exact_bust_usd = cache_det.exact_sub_ttl_penalty_usd(opts.usd_per_mtok);
    let exact_waste_usd = polls_det.exact_poll_usd(opts.usd_per_mtok)
        + rereads_det.exact_reread_usd(opts.usd_per_mtok)
        + schemas_det.exact_idle_usd(opts.usd_per_mtok);
    let sections: Vec<Section> = [
        &models_det as &dyn Detector,
        &cache_det,
        &rereads_det,
        &polls_det,
        &schemas_det,
    ]
    .into_iter()
    .map(|d| {
        let mut s = d.section(opts);
        price(cli, prices, &mut s);
        s
    })
    .collect();
    let (basis, pricing_fingerprint) = if cli.usd_per_mtok.is_some() {
        ("usd_per_mtok".to_owned(), None)
    } else {
        (prices.basis().to_owned(), Some(prices.fingerprint()))
    };
    Ok(Measured {
        snap: extract(&sections, exact_models, exact_bust_usd, exact_waste_usd),
        stats,
        skipped,
        agent: format!("{:?}", cli.agent).to_lowercase(),
        basis,
        usd_per_mtok: cli.usd_per_mtok,
        pricing_fingerprint,
    })
}

fn scan_target(
    cli: &Cli,
    target: ScanSource<'_>,
    home: Option<&str>,
    prices: &Prices,
    dets: &mut [&mut (dyn Detector + 'static)],
) -> Result<(Vec<RootStats>, Vec<String>), String> {
    let read: Vec<Agent> = dets.iter().flat_map(|d| d.agents()).copied().collect();
    match target {
        ScanSource::Window { since, until } => {
            if cli.sample {
                let files: Vec<Memory> = sample::FILES
                    .iter()
                    .filter(|f| read.contains(&f.agent) && allows_agent(cli, f.agent))
                    .copied()
                    .collect();
                return Ok((
                    scan_memory_range_dyn(
                        &files,
                        sample::ROOT,
                        Some(since),
                        Some(until),
                        prices,
                        dets,
                    ),
                    Vec::new(),
                ));
            }
            let (roots, skipped) = resolve_roots(cli, &read, home)?;
            Ok((
                scan_range_dyn(&roots, Some(since), Some(until), prices, dets),
                skipped,
            ))
        }
        ScanSource::Dir(path) => {
            let roots = dir_roots(cli, path);
            Ok((
                scan_range_dyn(&roots, Some(Timestamp::MIN), None, prices, dets),
                Vec::new(),
            ))
        }
    }
}

fn dir_roots(cli: &Cli, path: &Path) -> Vec<(Agent, PathBuf)> {
    let subdirs = [
        (Agent::Claude, "claude"),
        (Agent::Codex, "codex"),
        (Agent::Pi, "pi"),
        (Agent::OpenCode, "opencode"),
        (Agent::Gemini, "gemini"),
        (Agent::Qwen, "qwen"),
        (Agent::Antigravity, "antigravity"),
        (Agent::Antigravity, "antigravity-desktop"),
        (Agent::AntigravityCli, "antigravity-cli"),
        (Agent::Cline, "cline"),
        (Agent::Cursor, "cursor"),
        (Agent::CopilotCli, "copilot-cli"),
        (Agent::CopilotVscode, "copilot-vscode"),
        (Agent::CopilotApp, "copilot-app"),
        (Agent::Hermes, "hermes"),
        (Agent::OpenClaw, "openclaw"),
        (Agent::Otlp, "otlp"),
    ];
    let found: Vec<(Agent, PathBuf)> = subdirs
        .into_iter()
        .filter(|(agent, _)| allows_agent(cli, *agent))
        .filter_map(|(agent, name)| {
            let sub = path.join(name);
            sub.is_dir().then_some((agent, sub))
        })
        .collect();
    if !found.is_empty() {
        return found;
    }
    if let Some(agent) = single_agent(cli) {
        return vec![(agent, path.to_path_buf())];
    }
    if cli.agent == crate::cli::AgentChoice::Antigravity {
        return vec![(Agent::Antigravity, path.to_path_buf())];
    }
    if path.join("opencode.db").is_file() {
        return vec![(Agent::OpenCode, path.to_path_buf())];
    }
    vec![(Agent::Claude, path.to_path_buf())]
}

fn extract(
    sections: &[Section],
    exact_models: models::DiffTotals,
    exact_bust_usd: Option<f64>,
    exact_waste_usd: f64,
) -> Snapshot {
    let mut s = Snapshot::default();
    let models = &sections[0];
    s.turns = sum_u64(models, 0, "replies");
    let uncached = sum_u64(models, 0, "input_tokens");
    s.cache_write = sum_u64(models, 0, "cache_write_tokens");
    s.cache_read = sum_u64(models, 0, "cache_read_tokens");
    s.input_total = uncached
        .saturating_add(s.cache_write)
        .saturating_add(s.cache_read);
    s.output_total = sum_u64(models, 0, "output_tokens");
    s.input_usd = exact_models.input_usd;
    s.unpriced_replies = exact_models.unpriced_replies;
    s.skipped_replies = exact_models.skipped_replies;
    if s.input_total > 0 {
        #[expect(clippy::cast_precision_loss, reason = "counts stay far below 2^52")]
        let pct = (s.cache_read as f64 / s.input_total as f64) * 100.0;
        s.cache_hit_pct = Some(round2(pct));
    }

    let cache = &sections[1];
    s.sub_ttl_busts = summary_u64(cache, "sub_ttl_busts");
    s.sub_ttl_bust_usd = exact_bust_usd;

    let rereads = &sections[2];
    s.compactions = sum_u64(rereads, 0, "compactions");
    s.extreme_compactions = summary_u64(rereads, "extreme_loss_compactions");
    s.compaction_thrashing = summary_u64(rereads, "compaction_thrashing_passes");
    s.reread_est = sum_u64(rereads, 0, "reread_tokens_est");

    let polls = &sections[3];
    s.poll_est = sum_u64(polls, 0, "poll_tokens_est");
    s.truncation_reruns = summary_u64(polls, "truncation_reruns");

    let schemas = &sections[4];
    s.idle_schema_est = sum_u64(schemas, 0, "idle_tokens_est").saturating_add(sum_u64(
        schemas,
        1,
        "idle_tokens_est",
    ));

    s.waste_est = s
        .poll_est
        .saturating_add(s.reread_est)
        .saturating_add(s.idle_schema_est);
    s.waste_usd = exact_waste_usd;
    s
}

fn sum_u64(s: &Section, table: usize, col: &str) -> u64 {
    let t = &s.tables[table];
    let at = t
        .columns
        .iter()
        .position(|c| *c == col)
        .unwrap_or(usize::MAX);
    t.rows
        .iter()
        .filter_map(|r| r.get(at)?.as_u64())
        .fold(0, u64::saturating_add)
}

fn summary_u64(s: &Section, key: &str) -> u64 {
    s.summary
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.as_u64())
        .unwrap_or(0)
}
