//! Allowlisted PII-free `--share` filtering and redacted session handoff Markdown export.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use serde_json::Value;

use super::markdown::md_escape;
use super::{Meta, NOTHING_SCANNED, Section, Table, cell, rfc3339, text_cell};
use crate::scan::RootStats;

/// Static redaction notice printed on `--share` and `handoff` output.
pub const SHARE_NOTE: &str = "Share mode: counts, percentages and totals only; paths, roots, session ids, branches, tool, MCP, skill and hook names, model ids and transcript text are omitted.";

/// Table columns that hold exclusively BigSister's own fixed built-in category strings.
/// Any table containing strings in another column is dropped in `--share` mode.
const SAFE_LABEL_COLUMNS: [&str; 11] = [
    "section", "finding", "agent", "agents", "scope", "cause", "reason", "metric", "part",
    "decision", "status",
];

/// Fixed pricing basis enum values safe to include in `--share` summaries.
const SAFE_USD_BASES: [&str; 4] = ["bundled", "usd_per_mtok", "prices_file", "prices_update"];

/// Redacts run metadata and sections using a positive allowlist so only counts,
/// percentages, totals and fixed built-in category labels survive.
#[must_use]
pub fn sanitise(meta: &Meta<'_>, sections: &[Section]) -> (Vec<RootStats>, Vec<Section>) {
    let roots = meta
        .roots
        .iter()
        .map(|r| RootStats {
            agent: r.agent,
            root: PathBuf::from("(redacted)"),
            files: r.files,
            unreadable: r.unreadable,
            bad_lines: r.bad_lines,
            compressed: r.compressed,
            files_with_records: r.files_with_records,
            unreadable_reasons: BTreeMap::new(),
            antigravity_hierarchy: None,
        })
        .collect();
    let sections = sections
        .iter()
        .enumerate()
        .map(|(idx, s)| sanitise_section(s, idx == 0))
        .collect();
    (roots, sections)
}

fn sanitise_section(s: &Section, include_note: bool) -> Section {
    let summary = s
        .summary
        .iter()
        .filter(|(k, v)| allow_summary_value(k, v))
        .cloned()
        .collect();
    let tables = s
        .tables
        .iter()
        .filter(|t| table_is_share_safe(t))
        .cloned()
        .collect();
    let notes = if include_note {
        vec![SHARE_NOTE.to_owned()]
    } else {
        Vec::new()
    };
    Section {
        name: s.name,
        title: s.title,
        summary,
        tables,
        notes,
    }
}

fn allow_summary_value(key: &str, value: &Value) -> bool {
    value.is_number()
        || value.is_null()
        || value.is_boolean()
        || (key == "usd_basis"
            && value
                .as_str()
                .is_some_and(|basis| SAFE_USD_BASES.contains(&basis)))
}

fn table_is_share_safe(table: &Table) -> bool {
    !table.rows.is_empty()
        && table.columns.iter().enumerate().all(|(col_idx, col)| {
            SAFE_LABEL_COLUMNS.contains(col)
                || table.rows.iter().all(|row| {
                    row.get(col_idx)
                        .is_none_or(|v| v.is_number() || v.is_null() || v.is_boolean())
                })
        })
}

/// Renders an already-sanitised report as a compact, PII-free session handoff Markdown
/// document containing scanned source totals, ranked waste estimates and aggregate section
/// counts, percentages and totals.
#[must_use]
pub fn handoff_markdown(meta: &Meta<'_>, sections: &[Section]) -> String {
    let mut out = format!(
        "# BigSister redacted session handoff\n\n\
         - version: {}\n\
         - window since: {}\n\
         - records scanned: {}\n\
         - redaction: {}\n\n",
        env!("CARGO_PKG_VERSION"),
        rfc3339(meta.since),
        meta.records_scanned,
        SHARE_NOTE,
    );
    if !meta.records_scanned {
        let _ = writeln!(out, "> {NOTHING_SCANNED}\n");
    }
    write_sources_table(&mut out, meta.roots);
    if let Some(ranked) = sections.iter().find(|s| s.name == "ranked") {
        write_ranked_block(&mut out, ranked);
    }
    write_totals_table(&mut out, sections);
    out
}

fn write_sources_table(out: &mut String, roots: &[RootStats]) {
    if roots.is_empty() {
        return;
    }
    out.push_str("## Scanned sources\n\n");
    out.push_str("| agent | files | files with records | lines skipped | unreadable |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: |\n");
    for r in roots {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            md_escape(r.agent.name()),
            r.files,
            r.files_with_records,
            r.bad_lines,
            r.unreadable
        );
    }
    out.push('\n');
}

fn write_ranked_block(out: &mut String, ranked: &Section) {
    let Some(table) = ranked.tables.first().filter(|t| !t.rows.is_empty()) else {
        return;
    };
    out.push_str("## Ranked waste estimates\n\n");
    if let Some((_, basis)) = ranked.summary.iter().find(|(k, _)| k == "usd_basis") {
        let _ = writeln!(out, "- usd basis: {}\n", md_escape(&cell(basis)));
    }
    out.push_str(
        "| section | finding | waste tokens est | waste usd est | unpriced tokens est |\n",
    );
    out.push_str("| --- | --- | ---: | ---: | ---: |\n");
    for row in &table.rows {
        let cells: Vec<String> = row
            .iter()
            .zip(&table.columns)
            .map(|pair| md_escape(&text_cell(pair)))
            .collect();
        let _ = writeln!(out, "| {} |", cells.join(" | "));
    }
    out.push('\n');
}

fn write_totals_table(out: &mut String, sections: &[Section]) {
    let rows: Vec<(&str, &str, String)> = sections
        .iter()
        .filter(|s| s.name != "ranked")
        .flat_map(|s| {
            s.summary
                .iter()
                .map(move |(k, v)| (s.name, k.as_str(), cell(v)))
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    out.push_str("## Section totals\n\n");
    out.push_str("| section | metric | value |\n");
    out.push_str("| --- | --- | ---: |\n");
    for (section, metric, value) in rows {
        let _ = writeln!(
            out,
            "| {} | {} | {} |",
            md_escape(section),
            md_escape(&metric.replace('_', " ")),
            md_escape(&value)
        );
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::json;

    use super::*;
    use crate::scan::Agent;

    fn sample_root(path: &str, reasons: BTreeMap<String, u64>) -> RootStats {
        RootStats {
            agent: Agent::Claude,
            root: PathBuf::from(path),
            files: 4,
            unreadable: 1,
            bad_lines: 2,
            compressed: 0,
            files_with_records: 3,
            unreadable_reasons: reasons,
            antigravity_hierarchy: None,
        }
    }

    #[test]
    fn sanitise_drops_paths_free_text_and_unsafe_tables_and_keeps_allowlisted_totals() {
        let reasons = BTreeMap::from([("open /Users/secret-owner/x.jsonl: denied".to_owned(), 1)]);
        let root = sample_root("/Users/secret-owner/.claude/projects", reasons);
        let mut safe_table = Table::new("By agent", vec!["agent", "unguarded"]);
        safe_table.rows = vec![vec![json!("claude"), json!(2)]];
        let mut unsafe_table = Table::new("By tool", vec!["tool", "calls"]);
        unsafe_table.rows = vec![vec![json!("mcp__secret_corp__query"), json!(9)]];
        let empty_table = Table::new("Empty unsafe", vec!["path", "rereads"]);
        let section = Section {
            name: "pipes",
            title: "piped runners",
            summary: vec![
                ("unguarded".to_owned(), json!(2)),
                ("ratio".to_owned(), Value::Null),
                ("ok".to_owned(), json!(true)),
                ("usd_basis".to_owned(), json!("bundled")),
                ("before".to_owned(), json!("/secret/before")),
                ("usd_basis".to_owned(), json!("/secret/prices.json")),
            ],
            tables: vec![safe_table, unsafe_table, empty_table],
            notes: vec!["Read from /secret/prices.json".to_owned()],
        };
        let second = Section {
            name: "tools",
            title: "tool calls",
            summary: vec![("calls".to_owned(), json!(9))],
            tables: Vec::new(),
            notes: vec!["ignored".to_owned()],
        };
        let skipped = vec!["missing /Users/secret-owner/.codex".to_owned()];
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[root],
            skipped_roots: &skipped,
            home: Some("/Users/secret-owner"),
            records_scanned: true,
        };
        let (roots, sections) = sanitise(&meta, &[section, second]);
        assert_eq!(roots[0].root, PathBuf::from("(redacted)"));
        assert!(roots[0].unreadable_reasons.is_empty());
        assert_eq!((roots[0].files, roots[0].files_with_records), (4, 3));
        assert_eq!(
            (sections[0].summary.len(), sections[0].tables.len()),
            (4, 1)
        );
        assert_eq!(sections[0].tables[0].title, "By agent");
        assert_eq!(sections[0].notes, vec![SHARE_NOTE]);
        assert!(sections[1].notes.is_empty());
    }

    fn sample_ranked_section() -> Section {
        let mut table = Table::new(
            "Most dollars first",
            vec![
                "section",
                "finding",
                "waste_tokens_est",
                "waste_usd_est",
                "unpriced_tokens_est",
            ],
        );
        table.rows = vec![vec![
            json!("polls"),
            json!("output of commands run again with no edit since"),
            json!(100),
            json!(0.25),
            json!(0),
        ]];
        Section {
            name: "ranked",
            title: "ranked",
            summary: vec![
                ("findings".to_owned(), json!(1)),
                ("usd_basis".to_owned(), json!("bundled")),
            ],
            tables: vec![table],
            notes: vec![SHARE_NOTE.to_owned()],
        }
    }

    #[test]
    fn handoff_markdown_renders_redacted_sources_ranked_and_totals() {
        let root = sample_root("(redacted)", BTreeMap::new());
        let ranked = sample_ranked_section();
        let pipes = Section {
            name: "pipes",
            title: "pipes",
            summary: vec![("test_runs".to_owned(), json!(5))],
            tables: Vec::new(),
            notes: Vec::new(),
        };
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[root],
            skipped_roots: &[],
            home: None,
            records_scanned: true,
        };
        let md = handoff_markdown(&meta, &[ranked, pipes]);
        for want in [
            "# BigSister redacted session handoff",
            "- window since: 1970-01-01T00:00:00+00:00",
            "- records scanned: true",
            "## Scanned sources\n\n| agent | files | files with records | lines skipped | unreadable |\n| --- | ---: | ---: | ---: | ---: |\n| claude | 4 | 3 | 2 | 1 |",
            "## Ranked waste estimates\n\n- usd basis: bundled",
            "| polls | output of commands run again with no edit since | 100 | 0\\.25 | 0 |",
            "## Section totals\n\n| section | metric | value |\n| --- | --- | ---: |\n| pipes | test runs | 5 |",
        ] {
            assert!(md.contains(want), "{want}\n{md}");
        }
        assert!(!md.contains("| ranked |"), "{md}");
    }

    #[test]
    fn handoff_markdown_handles_empty_scan_and_omits_empty_blocks() {
        let empty_ranked = Section {
            name: "ranked",
            title: "ranked",
            summary: Vec::new(),
            tables: vec![Table::new("Most dollars first", vec!["section"])],
            notes: Vec::new(),
        };
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[],
            skipped_roots: &[],
            home: None,
            records_scanned: false,
        };
        let md = handoff_markdown(&meta, &[empty_ranked]);
        assert!(md.contains(NOTHING_SCANNED), "{md}");
        assert!(!md.contains("## Scanned sources"), "{md}");
        assert!(!md.contains("## Ranked waste estimates"), "{md}");
        assert!(!md.contains("## Section totals"), "{md}");
    }
}
