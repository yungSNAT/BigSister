//! The Markdown rendering of a report.

use std::fmt::Write as _;

use serde_json::Value;

use super::{Meta, NOTHING_SCANNED, Section, Table, cell, local, run_lines, text_cell};

/// Backslash-escapes every ASCII punctuation character, which CommonMark reads as the
/// character itself, so a name or command prints as the text report prints it; a line
/// break (`\n`, `\r\n` or `\r`) becomes `<br>`.
fn md_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.replace("\r\n", "\n").replace('\r', "\n").chars() {
        match c {
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out
}

/// Renders sections as Markdown: a heading a section, its summary as a list and each table
/// as a GitHub-flavoured table, with the figures [`super::text`] prints.
#[must_use]
pub fn markdown(meta: &Meta<'_>, sections: &[Section]) -> String {
    let mut out = format!(
        "# bigsister {}: records since {}\n\n",
        env!("CARGO_PKG_VERSION"),
        local(meta.since)
    );
    let lines = run_lines(meta);
    for line in &lines {
        let (indent, item) = line.split_at(line.len() - line.trim_start().len());
        let _ = writeln!(out, "{indent}- {}", md_escape(item));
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

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::json;

    use super::*;

    #[test]
    fn markdown_escapes_cells_and_keeps_the_figures() {
        let mut table = Table::new("By tool", vec!["tool_name", "calls"]);
        table.rows = vec![
            vec![json!("a|b\\c `d` <e>\r\nf\rg"), json!(3)],
            vec![json!("src/__init__.py ls *.rs &lt; ~~x~~ [a](b)"), json!(1)],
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
        let missing = ["folder missing".to_owned(), "  unreadable: x".to_owned()];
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
            "- folder missing\n  - unreadable\\: x\n\n",
            "> Nothing scanned",
            "\n## tools: Tool calls \\| results\n",
            "\n- calls seen: 7\n",
            "\n### By tool\n",
            "| tool name | calls |\n| --- | ---: |\n",
            "| a\\|b\\\\c \\`d\\` \\<e\\><br>f<br>g | 3 |\n",
            "| src\\/\\_\\_init\\_\\_\\.py ls \\*\\.rs \\&lt\\; \\~\\~x\\~\\~ \\[a\\]\\(b\\) | 1 |\n",
            "| g | \\- |\n",
            "\n_4 more rows; raise --limit to see them_\n",
            "\n> Note: Read \\`x\\` \\| y\n",
        ] {
            assert!(md.contains(want), "{want}\n{md}");
        }
    }
}
