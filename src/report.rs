//! Report sections and their text, Markdown, JSON and CSV renderings.

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use serde_json::{Map, Value, json};

use crate::scan::RootStats;

/// Options that shape a detector's report.
#[derive(Debug, Clone, Default)]
pub struct Opts {
    pub limit: usize,
    pub paths: bool,
    /// Whether `models` also gives a table by Git branch.
    pub by_branch: bool,
    /// Whether `models` also gives a table by local day.
    pub by_day: bool,
    /// Whether `models` also gives a table by transcript folder.
    pub by_folder: bool,
    /// The home folder with forward slashes, shown as `~`; compared case-insensitively.
    pub home: Option<String>,
    /// The rate given with `--usd-per-mtok`, for measured tokens a section prices itself.
    pub usd_per_mtok: Option<f64>,
    /// The prices in use as the report names them, unless they are the bundled ones.
    pub prices_source: Option<String>,
}

/// One table in a section. Column names are `snake_case`; the text view spaces them.
#[derive(Debug, Clone, Default)]
pub struct Table {
    pub title: String,
    pub columns: Vec<&'static str>,
    pub rows: Vec<Vec<Value>>,
    /// Rows left out by `--limit`.
    pub omitted: usize,
}

impl Table {
    #[must_use]
    pub fn new(title: &str, columns: Vec<&'static str>) -> Self {
        Table {
            title: title.to_owned(),
            columns,
            rows: Vec::new(),
            omitted: 0,
        }
    }

    /// Keeps the first `limit` rows and records how many were dropped.
    pub fn truncate(&mut self, limit: usize) {
        self.omitted = self.rows.len().saturating_sub(limit);
        self.rows.truncate(limit);
    }
}

/// One detector's report.
#[derive(Debug, Clone, Default)]
pub struct Section {
    pub name: &'static str,
    pub title: &'static str,
    pub summary: Vec<(String, Value)>,
    pub tables: Vec<Table>,
    pub notes: Vec<String>,
}

/// Run-level facts printed above the sections.
pub struct Meta<'a> {
    pub since: Timestamp,
    pub roots: &'a [RootStats],
    pub skipped_roots: &'a [String],
    pub home: Option<&'a str>,
    /// Whether any file scanned held a record in the window. With none, every count is 0
    /// for want of records, which is no clean result.
    pub records_scanned: bool,
}

/// The line a report prints when no record fell in the window.
pub const NOTHING_SCANNED: &str = "Nothing scanned: no transcript record falls in the window, so the sections below are empty, not clean.";

impl Meta<'_> {
    fn root(&self, r: &RootStats) -> String {
        display_path(&r.root.display().to_string(), self.home)
    }
}

/// A ratio rounded to 2 decimals, or null when the denominator is zero.
#[must_use]
pub fn ratio(num: u64, den: u64) -> Value {
    if den == 0 {
        return Value::Null;
    }
    #[expect(clippy::cast_precision_loss, reason = "counts stay far below 2^52")]
    let r = num as f64 / den as f64;
    json!((r * 100.0).round() / 100.0)
}

/// The dollar column for a token estimate column.
fn usd_column(tokens: &str) -> Option<&'static str> {
    match tokens {
        "poll_tokens_est" => Some("poll_usd_est"),
        "reread_tokens_est" => Some("reread_usd_est"),
        "idle_tokens_est" => Some("idle_usd_est"),
        "result_tokens_est" => Some("result_usd_est"),
        "rerun_tokens_est" => Some("rerun_usd_est"),
        _ => None,
    }
}

/// Prices each token estimate of `section` at `usd_per_mtok` US dollars per million
/// tokens, the rate given with `--usd-per-mtok`, instead of each model's price:
/// its dollar column becomes the estimate at that rate, rounded to cents, no token is
/// left unpriced, and the note says so. Measured tokens, such as startup's, are left
/// unpriced.
pub fn price(section: &mut Section, usd_per_mtok: f64) {
    let mut priced = false;
    for t in &mut section.tables {
        let at = |name: &str| t.columns.iter().position(|c| *c == name);
        let unpriced = at("unpriced_tokens_est");
        let pairs: Vec<(usize, usize)> = t
            .columns
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                debug_assert!(
                    !c.ends_with("_tokens_est")
                        || *c == "unpriced_tokens_est"
                        || usd_column(c).and_then(at).is_some(),
                    "{c} has no dollar column"
                );
                Some((i, usd_column(c).and_then(at)?))
            })
            .collect();
        for (tokens, usd) in pairs {
            for row in &mut t.rows {
                let dollars = row
                    .get(tokens)
                    .and_then(Value::as_f64)
                    .map_or(Value::Null, |tokens| {
                        json!((tokens * usd_per_mtok / 1e4).round() / 100.0)
                    });
                row[usd] = dollars;
                if let Some(u) = unpriced {
                    row[u] = json!(0);
                }
            }
            priced = true;
        }
    }
    if priced {
        section.notes.retain(|n| n != crate::prices::NOTE);
        section.notes.push(format!(
            "Dollars (usd est) price each token estimate once at US${usd_per_mtok} per million tokens, the rate given with --usd-per-mtok, as uncached input: an illustration, not a bill. Cached re-sends cost less, text kept in context costs again in later turns, and the model's own prices and cache use are not read."
        ));
    }
}

/// The median of `v`, or 0 when empty.
#[must_use]
pub fn median(v: &[u64]) -> u64 {
    percentile(v, 50)
}

/// The nearest-rank percentile `p` (0 to 100) of `v`, or 0 when empty.
#[must_use]
pub fn percentile(v: &[u64], p: usize) -> u64 {
    if v.is_empty() {
        return 0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let rank = (p * s.len()).div_ceil(100).max(1);
    s[rank - 1]
}

/// Shows a path relative to the home folder, with forward slashes.
#[must_use]
pub fn display_path(path: &str, home: Option<&str>) -> String {
    let p = path.replace('\\', "/");
    if let Some(h) = home
        && p.get(..h.len())
            .is_some_and(|pre| pre.to_lowercase() == h.to_lowercase())
        && p[h.len()..].starts_with('/')
    {
        return format!("~{}", &p[h.len()..]);
    }
    p
}

fn local(t: Timestamp) -> String {
    t.to_zoned_datetime(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M %:z")
        .to_string()
}

/// RFC 3339 with a `+00:00` offset and 0, 3, 6 or 9 fractional digits, the fewest that
/// keep the time exact.
pub(crate) fn rfc3339(t: Timestamp) -> String {
    let ns = t.subsec_nanosecond();
    let digits = match ns {
        0 => 0,
        _ if ns % 1_000_000 == 0 => 3,
        _ if ns % 1_000 == 0 => 6,
        _ => 9,
    };
    format!("{:.digits$}", t.display_with_offset(Offset::UTC))
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "-".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The run header's lines after the first: each root's counts, its unreadable reasons and
/// the default folders that are missing.
fn run_lines(meta: &Meta<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    for r in meta.roots {
        lines.push(format!(
            "{}: {} files under {} (unreadable files or folders: {}, lines skipped: {}, compressed files skipped: {})",
            r.agent.name(),
            r.files,
            meta.root(r),
            r.unreadable,
            r.bad_lines,
            r.compressed
        ));
        for (reason, n) in &r.unreadable_reasons {
            lines.push(match n {
                1 => format!("  unreadable: {reason}"),
                n => format!("  unreadable ({n}): {reason}"),
            });
        }
    }
    lines.extend(meta.skipped_roots.iter().cloned());
    lines
}

/// Renders sections as plain text tables.
#[must_use]
pub fn text(meta: &Meta<'_>, sections: &[Section]) -> String {
    let mut out = format!(
        "bigsister {}: records since {}\n",
        env!("CARGO_PKG_VERSION"),
        local(meta.since)
    );
    for line in run_lines(meta) {
        let _ = writeln!(out, "{line}");
    }
    if !meta.records_scanned {
        let _ = writeln!(out, "{NOTHING_SCANNED}");
    }
    for s in sections {
        let _ = write!(out, "\n== {}: {} ==\n", s.name, s.title);
        for (k, v) in &s.summary {
            let _ = writeln!(out, "{}: {}", k.replace('_', " "), cell(v));
        }
        for t in &s.tables {
            render_table(&mut out, t);
        }
        for n in &s.notes {
            let _ = writeln!(out, "Note: {n}");
        }
    }
    out
}

/// Dollars show to the cent; every other value as [`cell`] gives it.
fn text_cell((v, column): (&Value, &&str)) -> String {
    match v.as_f64() {
        Some(dollars) if column.ends_with("_usd_est") => format!("{dollars:.2}"),
        _ => cell(v),
    }
}

fn render_table(out: &mut String, t: &Table) {
    let head: Vec<String> = t.columns.iter().map(|c| c.replace('_', " ")).collect();
    let cells: Vec<Vec<String>> = t
        .rows
        .iter()
        .map(|r| r.iter().zip(&t.columns).map(text_cell).collect())
        .collect();
    let mut widths: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for row in &cells {
        for (w, c) in widths.iter_mut().zip(row) {
            *w = (*w).max(c.chars().count());
        }
    }
    let _ = writeln!(out, "\n{}", t.title);
    let line = |out: &mut String, row: &[String], numeric: &[bool]| {
        let parts: Vec<String> = row
            .iter()
            .zip(&widths)
            .zip(numeric)
            .map(|((c, w), n)| {
                if *n {
                    format!("{c:>w$}")
                } else {
                    format!("{c:<w$}")
                }
            })
            .collect();
        let _ = writeln!(out, "  {}", parts.join("  ").trim_end());
    };
    let numeric: Vec<bool> = (0..head.len())
        .map(|i| {
            t.rows
                .iter()
                .any(|r| r.get(i).is_some_and(Value::is_number))
        })
        .collect();
    line(out, &head, &numeric);
    for row in &cells {
        line(out, row, &numeric);
    }
    if t.omitted > 0 {
        let _ = writeln!(
            out,
            "  ({} more rows; raise --limit to see them)",
            t.omitted
        );
    }
}

/// Backslash-escapes what Markdown or a table row would read as syntax; a line break
/// becomes `<br>`.
fn md_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '|' | '`' | '<' => {
                out.push('\\');
                out.push(c);
            }
            '\r' => {}
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out
}

/// Renders sections as Markdown: a heading a section, its summary as a list and each table
/// as a GitHub-flavoured table, with the figures [`text`] prints.
#[must_use]
pub fn markdown(meta: &Meta<'_>, sections: &[Section]) -> String {
    let mut out = format!(
        "# bigsister {}: records since {}\n\n",
        env!("CARGO_PKG_VERSION"),
        local(meta.since)
    );
    let lines = run_lines(meta);
    for line in &lines {
        let _ = writeln!(out, "- {}", md_escape(line.trim_start()));
    }
    if !lines.is_empty() {
        out.push('\n');
    }
    if !meta.records_scanned {
        let _ = writeln!(out, "> {NOTHING_SCANNED}\n");
    }
    for s in sections {
        let _ = writeln!(out, "## {}: {}\n", s.name, md_escape(s.title));
        for (k, v) in &s.summary {
            let _ = writeln!(out, "- {}: {}", k.replace('_', " "), md_escape(&cell(v)));
        }
        if !s.summary.is_empty() {
            out.push('\n');
        }
        for t in &s.tables {
            markdown_table(&mut out, t);
        }
        for n in &s.notes {
            let _ = writeln!(out, "> Note: {}\n", md_escape(n));
        }
    }
    out
}

fn markdown_table(out: &mut String, t: &Table) {
    let _ = writeln!(out, "### {}\n", md_escape(&t.title));
    let row = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
    let head = t
        .columns
        .iter()
        .map(|c| md_escape(&c.replace('_', " ")))
        .collect();
    let rule = (0..t.columns.len())
        .map(|i| {
            if t.rows
                .iter()
                .any(|r| r.get(i).is_some_and(Value::is_number))
            {
                "---:".to_owned()
            } else {
                "---".to_owned()
            }
        })
        .collect();
    let _ = writeln!(out, "{}\n{}", row(head), row(rule));
    for r in &t.rows {
        let cells = r
            .iter()
            .zip(&t.columns)
            .map(|c| md_escape(&text_cell(c)))
            .collect();
        let _ = writeln!(out, "{}", row(cells));
    }
    if t.omitted > 0 {
        let _ = write!(
            out,
            "\n_{} more rows; raise --limit to see them_\n",
            t.omitted
        );
    }
    out.push('\n');
}

/// Renders sections as one JSON object.
#[must_use]
pub fn json(meta: &Meta<'_>, sections: &[Section]) -> String {
    let roots: Vec<Value> = meta
        .roots
        .iter()
        .map(|r| {
            json!({"agent": r.agent.name(), "root": meta.root(r), "files": r.files,
                   "unreadable": r.unreadable, "lines_skipped": r.bad_lines,
                   "compressed_skipped": r.compressed,
                   "files_with_records": r.files_with_records,
                   "unreadable_reasons": r.unreadable_reasons.iter()
                       .map(|(reason, n)| json!({"reason": reason, "count": n}))
                       .collect::<Vec<_>>()})
        })
        .collect();
    let mut detectors = Map::new();
    for s in sections {
        detectors.insert(s.name.to_owned(), section_json(s));
    }
    let doc = json!({
        "schema_version": 2,
        "tool": "bigsister",
        "version": env!("CARGO_PKG_VERSION"),
        "since": rfc3339(meta.since),
        "roots": roots,
        "skipped_roots": meta.skipped_roots,
        "records_scanned": meta.records_scanned,
        "detectors": detectors,
    });
    let mut s = serde_json::to_string_pretty(&doc).unwrap_or_default();
    s.push('\n');
    s
}

fn section_json(s: &Section) -> Value {
    let summary: Map<String, Value> = s.summary.iter().cloned().collect();
    let tables: Vec<Value> = s
        .tables
        .iter()
        .map(|t| {
            let rows: Vec<Value> = t
                .rows
                .iter()
                .map(|r| {
                    Value::Object(
                        t.columns
                            .iter()
                            .map(|c| (*c).to_owned())
                            .zip(r.iter().cloned())
                            .collect(),
                    )
                })
                .collect();
            json!({"title": t.title, "rows": rows, "omitted": t.omitted})
        })
        .collect();
    json!({"title": s.title, "summary": summary, "tables": tables, "notes": s.notes})
}

/// Renders the sections as one CSV table (RFC 4180, CRLF line ends) with a record for
/// each value `json` prints for them: a section's title, summary pairs and notes, and a
/// table's title, omitted count and cells, tables and rows by ordinal from 0. Each value
/// is written as JSON, so parsing it gives back what `json` prints, and text starts with
/// a quote, which a spreadsheet never reads as a formula. The run header is left out.
#[must_use]
pub fn csv(sections: &[Section]) -> String {
    let mut out = String::new();
    let mut record = |fields: [&str; 6]| {
        let quoted: Vec<String> = fields.iter().map(|f| csv_field(f)).collect();
        out.push_str(&quoted.join(","));
        out.push_str("\r\n");
    };
    record(["section", "kind", "table", "row", "column", "value"]);
    for s in sections {
        let text = |t: &str| Value::from(t).to_string();
        record([s.name, "section_title", "", "", "", &text(s.title)]);
        for (key, v) in &s.summary {
            record([s.name, "summary", "", "", key, &v.to_string()]);
        }
        for (t, table) in s.tables.iter().enumerate() {
            let t = t.to_string();
            record([s.name, "table_title", &t, "", "", &text(&table.title)]);
            record([s.name, "omitted", &t, "", "", &table.omitted.to_string()]);
            for (r, row) in table.rows.iter().enumerate() {
                let r = r.to_string();
                for (column, v) in table.columns.iter().zip(row) {
                    record([s.name, "cell", &t, &r, column, &v.to_string()]);
                }
            }
        }
        for note in &s.notes {
            record([s.name, "note", "", "", "", &text(note)]);
        }
    }
    out
}

/// A CSV field, in quotes when it holds a comma, a quote or a line break.
fn csv_field(field: &str) -> String {
    if field.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fewest of 0, 3, 6 or 9 fractional digits that keep the time exact.
    #[test]
    fn rfc3339_prints_whole_groups_of_digits() {
        for (ns, printed) in [
            (0, "2026-11-01T00:00:00+00:00"),
            (1, "2026-11-01T00:00:00.000000001+00:00"),
            (1_000, "2026-11-01T00:00:00.000001+00:00"),
            (1_000_000, "2026-11-01T00:00:00.001+00:00"),
            (120_000_000, "2026-11-01T00:00:00.120+00:00"),
            (123_456_789, "2026-11-01T00:00:00.123456789+00:00"),
        ] {
            let t = Timestamp::new(1_793_491_200, ns).expect("a time");
            assert_eq!(rfc3339(t), printed, "{ns}");
        }
    }

    #[test]
    fn percentile_nearest_rank() {
        let v = [5, 1, 4, 2, 3];
        assert_eq!(median(&v), 3);
        assert_eq!(percentile(&v, 90), 5);
        assert_eq!(percentile(&[], 90), 0);
        assert_eq!(median(&[7, 9]), 7);
    }

    #[test]
    fn a_rate_reprices_each_token_estimate_and_leaves_none_unpriced() {
        let columns = vec![
            "agent",
            "poll_chars",
            "poll_tokens_est",
            "poll_usd_est",
            "unpriced_tokens_est",
        ];
        let mut table = Table::new("t", columns.clone());
        table.rows = vec![
            vec![
                json!("codex"),
                json!(4_000_000),
                json!(1_000_000),
                json!(0.5),
                json!(5),
            ],
            vec![
                json!("claude"),
                json!(1_600_000),
                json!(400_000),
                json!(0.0),
                json!(400_000),
            ],
            vec![json!("claude"), json!(3), json!(1), json!(0.0), json!(1)],
        ];
        let mut section = Section {
            name: "polls",
            tables: vec![table],
            notes: vec![crate::prices::NOTE.to_owned()],
            ..Section::default()
        };
        price(&mut section, 3.0);
        let t = &section.tables[0];
        assert_eq!(t.columns, columns);
        let usd: Vec<&Value> = t.rows.iter().map(|r| &r[3]).collect();
        assert_eq!(usd, [&json!(3.0), &json!(1.2), &json!(0.0)]);
        assert!(t.rows.iter().all(|r| r[4] == json!(0)));
        assert_eq!(section.notes.len(), 1);
        assert!(
            section.notes[0].contains("US$3 per million"),
            "{:?}",
            section.notes
        );
        let mut out = String::new();
        render_table(&mut out, t);
        assert!(
            out.contains(" 3.00 ") && out.contains(" 1.20 ") && out.contains(" 0.00 "),
            "{out}"
        );
    }

    #[test]
    fn a_rate_leaves_a_section_without_token_estimates_as_it_was() {
        let mut startup = Section {
            name: "startup",
            summary: vec![("median_first_request_tokens".to_owned(), json!(5))],
            tables: vec![Table::new("t", vec!["source", "chars"])],
            ..Section::default()
        };
        price(&mut startup, 3.0);
        assert_eq!(startup.tables[0].columns, ["source", "chars"]);
        assert!(startup.notes.is_empty());
    }

    #[test]
    fn ratio_rounds_and_handles_zero() {
        assert_eq!(ratio(1, 3), json!(0.33));
        assert_eq!(ratio(5, 0), Value::Null);
    }

    #[test]
    fn display_path_uses_tilde_only_at_a_boundary() {
        let home = Some("c:/users/tester");
        assert_eq!(
            display_path(r"C:\Users\Tester\.claude\CLAUDE.md", home),
            "~/.claude/CLAUDE.md"
        );
        assert_eq!(
            display_path("c:/users/tester2/x.md", home),
            "c:/users/tester2/x.md"
        );
        assert_eq!(display_path("/tmp/x", None), "/tmp/x");
    }

    #[test]
    fn markdown_escapes_cells_and_keeps_the_figures() {
        let mut table = Table::new("By tool", vec!["tool_name", "calls"]);
        table.rows = vec![
            vec![json!("a|b\\c `d` <e>\r\nf"), json!(3)],
            vec![json!("g"), Value::Null],
        ];
        table.omitted = 4;
        let section = Section {
            name: "tools",
            title: "Tool calls | results",
            summary: vec![("calls_seen".to_owned(), json!(7))],
            tables: vec![table],
            notes: vec!["Read `x` | y".to_owned()],
        };
        let missing = ["folder missing".to_owned()];
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[],
            skipped_roots: &missing,
            home: None,
            records_scanned: false,
        };
        let md = markdown(&meta, &[section]);
        assert!(md.starts_with("# bigsister "), "{md}");
        for want in [
            "- folder missing\n\n",
            "> Nothing scanned",
            "\n## tools: Tool calls \\| results\n",
            "\n- calls seen: 7\n",
            "\n### By tool\n",
            "| tool name | calls |\n| --- | ---: |\n",
            "| a\\|b\\\\c \\`d\\` \\<e><br>f | 3 |\n",
            "| g | - |\n",
            "\n_4 more rows; raise --limit to see them_\n",
            "\n> Note: Read \\`x\\` \\| y\n",
        ] {
            assert!(md.contains(want), "{want}\n{md}");
        }
    }
}
