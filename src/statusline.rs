//! Compact single-line status bar readout (`bigsister statusline`).
//!
//! Emits only counts, percentages, elapsed/remaining times and input-side USD estimates
//! (never paths, roots, model ids, branches, tool names or message text), so output is
//! privacy-safe by construction in both plain text and `--json`.

use std::rc::Rc;

use jiff::Timestamp;
use serde_json::json;

use crate::cli::{AgentChoice, Cli};
use crate::detectors::models::Models;
use crate::detectors::models::blocks::{ActiveBlock, StatusSnapshot};
use crate::report::display_path;
use crate::scan::{self, Detector};

/// Runs `bigsister statusline` and returns the single-line readout (or compact JSON line),
/// exit code 0 and no gate breach messages.
///
/// # Errors
/// Returns a message when an unsupported flag is passed, `--since` or `--prices` is invalid,
/// or no transcript folder can be read.
pub fn run(cli: &Cli) -> Result<(String, u8, Vec<String>), String> {
    run_at(cli, Timestamp::now())
}

pub(crate) fn run_at(cli: &Cli, now: Timestamp) -> Result<(String, u8, Vec<String>), String> {
    reject_unsupported(cli)?;
    let since = crate::window_start(cli)?;
    let home = std::env::home_dir().map(|h| display_path(&h.display().to_string(), None));
    let prices = Rc::new(crate::read_prices(cli, home.as_deref())?);
    let mut models = Models::new(Rc::clone(&prices));
    let stats = scan_models(cli, home.as_deref(), since, &prices, &mut models)?;
    let records_scanned = stats.iter().any(|r| r.files_with_records > 0);
    let snap = models.status_snapshot(cli.usd_per_mtok, now);
    let basis = if cli.usd_per_mtok.is_some() {
        "usd_per_mtok"
    } else {
        prices.basis()
    };
    let rendered = if cli.json {
        render_json(&snap, records_scanned, basis)
    } else {
        render_text(&snap, records_scanned)
    };
    Ok((rendered, 0, Vec::new()))
}

fn reject_unsupported(cli: &Cli) -> Result<(), String> {
    let bad = [
        (cli.csv, "--csv"),
        (cli.markdown, "--markdown"),
        (cli.html, "--html"),
        (!cli.fail_on.is_empty(), "--fail-on"),
        (cli.min_files.is_some(), "--min-files"),
        (cli.paths, "--paths"),
        (cli.by_branch, "--by-branch"),
        (cli.by_day, "--by-day"),
        (cli.by_block, "--by-block"),
        (cli.by_folder, "--by-folder"),
    ];
    if let Some((_, flag)) = bad.iter().find(|(given, _)| *given) {
        return Err(format!("statusline does not take {flag}"));
    }
    Ok(())
}

fn scan_models(
    cli: &Cli,
    home: Option<&str>,
    since: Option<Timestamp>,
    prices: &crate::prices::Prices,
    models: &mut Models,
) -> Result<Vec<scan::RootStats>, String> {
    let read = models.agents();
    if cli.sample {
        let files: Vec<scan::Memory> = crate::sample::FILES
            .iter()
            .filter(|f| read.contains(&f.agent) && crate::allows_agent(cli, f.agent))
            .copied()
            .collect();
        return Ok(scan::scan_memory_range_dyn(
            &files,
            crate::sample::ROOT,
            since,
            None,
            prices,
            &mut [models],
        ));
    }
    if cli.agent == AgentChoice::Otlp && cli.otlp_root.is_empty() {
        return Err("--agent otlp reads only the folder --otlp-root gives".to_owned());
    }
    let (roots, _) = crate::resolve_roots(cli, read, home)?;
    Ok(scan::scan_range_dyn(
        &roots,
        since,
        None,
        prices,
        &mut [models],
    ))
}

/// Renders `snap` as one plain-text status line ending with `\n`.
#[must_use]
pub(crate) fn render_text(snap: &StatusSnapshot, records_scanned: bool) -> String {
    if !records_scanned {
        return "bigsister: no records\n".to_owned();
    }
    let mut parts = Vec::with_capacity(4);
    let cost = if snap.unpriced_replies == 0 {
        format!("${:.2} est", snap.input_usd_est)
    } else {
        format!(
            "${:.2} est ({} unpriced)",
            snap.input_usd_est, snap.unpriced_replies
        )
    };
    parts.push(cost);
    parts.push(format!("{} tok", format_tokens(snap.total_tokens)));
    if let Some(pct) = snap.cache_hit_pct {
        parts.push(format!("{pct:.0}% cache"));
    }
    parts.push(match &snap.block {
        Some(b) => format_block(b),
        None => "block idle".to_owned(),
    });
    format!("bigsister: {}\n", parts.join(" | "))
}

fn format_block(b: &ActiveBlock) -> String {
    let left = format_hm(b.remaining_mins);
    match (b.burn_usd_per_hour, b.projected_input_usd_est) {
        (Some(burn), Some(proj)) => format!(
            "5h ${:.2} est ({left} left, ${burn:.2}/h, ~${proj:.2})",
            b.input_usd_est
        ),
        _ => format!("5h ${:.2} est ({left} left)", b.input_usd_est),
    }
}

/// Renders `snap` as one compact JSON object line ending with `\n`.
#[must_use]
pub(crate) fn render_json(snap: &StatusSnapshot, records_scanned: bool, basis: &str) -> String {
    let block = snap.block.as_ref().map(|b| {
        json!({
            "start": b.start,
            "end": b.end,
            "elapsed_mins": b.elapsed_mins,
            "remaining_mins": b.remaining_mins,
            "replies": b.replies,
            "tokens": b.tokens,
            "input_usd_est": b.input_usd_est,
            "unpriced_replies": b.unpriced_replies,
            "burn_usd_per_hour": b.burn_usd_per_hour,
            "projected_input_usd_est": b.projected_input_usd_est,
        })
    });
    let doc = json!({
        "schema_version": 2,
        "tool": "bigsister",
        "version": env!("CARGO_PKG_VERSION"),
        "records_scanned": records_scanned,
        "usd_basis": basis,
        "replies": snap.replies,
        "input_tokens": snap.input_tokens,
        "cache_write_tokens": snap.cache_write_tokens,
        "cache_read_tokens": snap.cache_read_tokens,
        "output_tokens": snap.output_tokens,
        "total_tokens": snap.total_tokens,
        "cache_hit_pct": snap.cache_hit_pct,
        "input_usd_est": snap.input_usd_est,
        "unpriced_replies": snap.unpriced_replies,
        "block": block,
    });
    format!("{doc}\n")
}

/// Compact token count: raw below 1,000, `1.2k` below 1,000,000, else `1.25M`.
pub(crate) fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "display precision of 1-2 decimals"
    )]
    let n = tokens as f64;
    if tokens < 1_000_000 {
        format!("{:.1}k", n / 1e3)
    } else {
        format!("{:.2}M", n / 1e6)
    }
}

/// Minutes formatted as `XhYYm` when at least 60 minutes, else `Xm`.
pub(crate) fn format_hm(mins: i64) -> String {
    let clamped = mins.max(0);
    let h = clamped / 60;
    let m = clamped % 60;
    if h == 0 {
        format!("{m}m")
    } else {
        format!("{h}h{m:02}m")
    }
}

#[cfg(test)]
#[path = "statusline_tests.rs"]
mod tests;
