//! Report section and table builders for `bigsister live`.

use std::time::SystemTime;

use jiff::Timestamp;
use serde_json::{Value, json};

use super::{CodexLimit, Session, State};
use crate::report::{Opts, Section, Table, display_path, rfc3339};

pub(super) fn build_live_section(
    sessions: &[Session],
    warnings: &[String],
    now: SystemTime,
    opts: &Opts,
) -> Section {
    let table = build_live_table(sessions, now, opts);
    let count = |st: State| sessions.iter().filter(|s| s.state == st).count();
    let limit_stops = sessions.iter().filter(|s| s.limit_stop).count();
    let mut summary = vec![
        ("sessions".to_owned(), json!(sessions.len())),
        ("live".to_owned(), json!(count(State::Live))),
        ("cut_off".to_owned(), json!(count(State::CutOff))),
        ("idle".to_owned(), json!(count(State::Idle))),
        ("unknown".to_owned(), json!(count(State::Unknown))),
        ("limit_stops".to_owned(), json!(limit_stops)),
    ];
    let mut notes = Vec::new();
    if let Some(lim) = newest_codex_limit(sessions) {
        add_codex_limit_summary(&mut summary, &mut notes, lim);
    }
    if !opts.paths && sessions.iter().any(|s| s.cwd.is_some()) {
        notes.push("Pass --paths to include each session's working folder.".to_owned());
    }
    notes.extend(warnings.iter().cloned());
    Section {
        name: "live",
        title: "Recent and active sessions (Claude, Codex, Antigravity)",
        summary,
        tables: vec![table],
        notes,
    }
}

fn build_live_table(sessions: &[Session], now: SystemTime, opts: &Opts) -> Table {
    let mut cols = vec![
        "agent",
        "id",
        "state",
        "process",
        "age_minutes",
        "parent",
        "entrypoint",
        "limit_stop",
        "state_event",
        "state_at",
        "modified",
    ];
    if opts.paths {
        cols.push("cwd");
    }
    let mut table = Table::new("Sessions, live first then most recently modified", cols);
    for s in sessions {
        let age = now
            .duration_since(s.modified)
            .map_or(0, |d| d.as_secs() / 60);
        let modified = Timestamp::try_from(s.modified).ok().map(rfc3339);
        let mut row = vec![
            json!(s.agent.name()),
            json!(s.id),
            json!(s.state.name()),
            s.process.map_or(Value::Null, |p| json!(p.name())),
            json!(age),
            s.parent.as_deref().map_or(Value::Null, |p| json!(p)),
            s.entrypoint.as_deref().map_or(Value::Null, |e| json!(e)),
            json!(s.limit_stop),
            s.state_event.as_deref().map_or(Value::Null, |e| json!(e)),
            s.state_at.as_deref().map_or(Value::Null, |t| json!(t)),
            modified.map_or(Value::Null, |m| json!(m)),
        ];
        if opts.paths {
            let cwd = s
                .cwd
                .as_deref()
                .map(|c| display_path(c, opts.home.as_deref()));
            row.push(cwd.map_or(Value::Null, |c| json!(c)));
        }
        table.rows.push(row);
    }
    table.truncate(opts.limit);
    table
}

fn newest_codex_limit(sessions: &[Session]) -> Option<&CodexLimit> {
    sessions
        .iter()
        .filter_map(|s| s.codex_limit.as_ref())
        .max_by_key(|l| l.at)
}

pub(super) fn add_codex_limit_summary(
    summary: &mut Vec<(String, Value)>,
    notes: &mut Vec<String>,
    lim: &CodexLimit,
) {
    let resets = lim.resets_at.map(rfc3339);
    let at = lim.at.map(rfc3339);
    summary.push((
        "codex_limit_used_percent".to_owned(),
        json!(lim.used_percent),
    ));
    summary.push((
        "codex_limit_window_minutes".to_owned(),
        lim.window_minutes.map_or(Value::Null, |m| json!(m)),
    ));
    summary.push((
        "codex_limit_resets_at".to_owned(),
        resets.as_deref().map_or(Value::Null, |s| json!(s)),
    ));
    summary.push((
        "codex_limit_at".to_owned(),
        at.as_deref().map_or(Value::Null, |s| json!(s)),
    ));
    let window = match lim.window_minutes {
        Some(m) if m > 0 && m % 1440 == 0 => format!("{}-day", m / 1440),
        Some(m) => format!("{m}-minute"),
        None => "current".to_owned(),
    };
    notes.push(format!(
        "codex limit: {}% of the {window} window used, resets {} (seen {})",
        lim.used_percent,
        resets.as_deref().unwrap_or("at an unknown time"),
        at.as_deref().unwrap_or("at an unknown time"),
    ));
}
