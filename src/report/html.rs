//! The HTML rendering of a report: one page with its styles inline, no script and nothing
//! to fetch, which its content security policy also forbids.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Meta, NOTHING_SCANNED, Section, Table, cell, local, run_lines, text_cell};

/// The banner's platinum, navy and burgundy, and black with gold when the system is dark;
/// every text colour has a contrast of at least 9.9 to 1 on its background.
const STYLE: &str = "\
:root { color-scheme: light dark; --fg: #000; --bg: #e5e4e2; --accent: #23297a; --head: #23297a; --rule: #66023c; }
@media (prefers-color-scheme: dark) { :root { --fg: #e5e4e2; --bg: #000; --accent: #ffd32a; --head: #66023c; --rule: #990024; } }
body { margin: 0; color: var(--fg); background: var(--bg); font: 15px/1.5 system-ui, sans-serif; }
main { max-width: 90rem; margin: 0 auto; padding: 1rem; }
h1, h2, caption { color: var(--accent); }
caption { padding: 0.5rem 0; font-weight: bold; text-align: left; }
table { margin-bottom: 1rem; border-collapse: collapse; }
th, td { padding: 0.25rem 0.5rem; border: 1px solid var(--rule); text-align: left; vertical-align: top; }
th { color: #e5e4e2; background: var(--head); }
.num { text-align: right; font-variant-numeric: tabular-nums; }
.sub { margin-left: 1.5rem; list-style: circle; }
.warn { padding-left: 0.5rem; border-left: 4px solid var(--rule); font-weight: bold; }
.chart { display: block; width: 100%; max-width: 48rem; height: auto; margin-bottom: 1rem; font: 14px system-ui, sans-serif; }
.chart text { fill: var(--fg); }
.chart .bar { fill: var(--accent); }
.chart .axis { stroke: var(--rule); stroke-width: 1; }
.chart .val { font-weight: bold; font-variant-numeric: tabular-nums; }
";

/// The ranked chart's geometry in SVG user units: its width, the width its bars can take
/// (the rest holds each bar's figure), a row's height and the padding above and below.
const CHART_WIDTH: f64 = 720.0;
const CHART_PLOT: f64 = 620.0;
const CHART_ROW: f64 = 44.0;
const CHART_PAD: f64 = 6.0;
/// The characters of a chart label kept before an ellipsis; the whole label is the bar's
/// tooltip.
const CHART_LABEL: usize = 80;

/// Standard Base64, with padding, as a content security policy writes a hash.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(DIGITS[((n >> (18 - 6 * i)) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

/// Escapes the characters HTML reads as markup, `&`, `<`, `>`, `\"` and `'`, so a name or
/// path from a transcript prints as text; a line break (`\n`, `\r\n` or `\r`) becomes `<br>`.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.replace("\r\n", "\n").replace('\r', "\n").chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out
}

/// Escapes text for an SVG `<text>` or `<title>`: `&`, `<`, `>`, `\"` and `'` as [`esc`]
/// does, but every line break and other control character becomes a space, as SVG text
/// is one line and XML forbids most control characters; no markup is ever added.
fn svg_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// `s` cut to `max` characters, the last of them an ellipsis when it was longer.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A bar's width for `value` when `max` takes the whole plot: none for a value that is
/// not finite or not above 0, or when `max` is not, and at least one unit for any other
/// so a small figure still shows.
fn bar_width(value: f64, max: f64) -> f64 {
    if !(value.is_finite() && max.is_finite() && value > 0.0 && max > 0.0) {
        return 0.0;
    }
    (value / max * CHART_PLOT).clamp(1.0, CHART_PLOT)
}

/// A horizontal bar chart of the ranked table's `waste_usd_est`, one bar a row in the
/// table's order, labelled `section: finding`; `None` when the table has no rows or lacks
/// those columns, so no empty chart prints. It is SVG inside the page, styled only by
/// classes of the one style element, with no script and nothing fetched.
fn ranked_chart(t: &Table) -> Option<String> {
    let at = |name: &str| t.columns.iter().position(|c| *c == name);
    let (section, finding, usd) = (at("section")?, at("finding")?, at("waste_usd_est")?);
    if t.rows.is_empty() {
        return None;
    }
    let bars: Vec<(String, Option<f64>)> = t
        .rows
        .iter()
        .map(|r| {
            let text = |i: usize| r.get(i).map(cell).unwrap_or_default();
            let label = format!("{}: {}", text(section), text(finding));
            let dollars = r.get(usd).and_then(Value::as_f64).filter(|d| d.is_finite());
            (label, dollars)
        })
        .collect();
    let max = bars.iter().filter_map(|b| b.1).fold(0.0_f64, f64::max);
    #[allow(clippy::cast_precision_loss)] // a handful of rows
    let height = CHART_PAD * 2.0 + CHART_ROW * bars.len() as f64;
    let title = "Estimated waste in USD by finding, most dollars first";
    let mut out = format!(
        "<svg class=\"chart\" viewBox=\"0 0 {CHART_WIDTH} {height}\" \
         width=\"{CHART_WIDTH}\" height=\"{height}\" role=\"img\" aria-label=\"{title}\">\n<title>{title}</title>\n"
    );
    for (i, (label, dollars)) in bars.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let top = CHART_PAD + CHART_ROW * i as f64;
        chart_bar(&mut out, top, label, *dollars, max);
    }
    let _ = writeln!(
        out,
        "<line class=\"axis\" x1=\"0.5\" y1=\"{CHART_PAD}\" x2=\"0.5\" y2=\"{:.1}\"/>\n</svg>",
        height - CHART_PAD
    );
    Some(out)
}

/// One row of the ranked chart at `top`: its label, its bar when `dollars` is above 0,
/// and its figure, `-` when there is none, with the whole label and figure as tooltip.
fn chart_bar(out: &mut String, top: f64, label: &str, dollars: Option<f64>, max: f64) {
    let width = dollars.map_or(0.0, |d| bar_width(d, max));
    let figure = match dollars {
        Some(d) if d < 0.0 => format!("-${:.2}", -d),
        Some(d) => format!("${d:.2}"),
        None => "-".to_owned(),
    };
    let _ = write!(
        out,
        "<g>\n<title>{}: {}</title>\n<text x=\"8\" y=\"{:.1}\">{}</text>\n",
        svg_esc(label),
        svg_esc(&figure),
        top + 15.0,
        svg_esc(&clip(label, CHART_LABEL)),
    );
    if width > 0.0 {
        let _ = writeln!(
            out,
            "<rect class=\"bar\" x=\"1\" y=\"{:.1}\" width=\"{width:.1}\" height=\"16\"/>",
            top + 22.0
        );
    }
    let _ = writeln!(
        out,
        "<text class=\"val\" x=\"{:.1}\" y=\"{:.1}\">{}</text>\n</g>",
        width + 8.0,
        top + 35.0,
        svg_esc(&figure)
    );
}

/// Renders sections as one HTML page: the sections, summaries, tables and notes
/// [`super::markdown`] prints, with the figures [`super::text`] prints, and an inline SVG
/// bar chart of the `ranked` section's estimated waste, with no script.
#[must_use]
pub fn html(meta: &Meta<'_>, sections: &[Section]) -> String {
    let heading = esc(&format!(
        "bigsister {}: records since {}",
        env!("CARGO_PKG_VERSION"),
        local(meta.since)
    ));
    // The policy allows the one style element by its hash: no script, no other style,
    // nothing fetched.
    let style = base64(&Sha256::digest(STYLE));
    let mut out = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'sha256-{style}'\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{heading}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<main>\n<h1>{heading}</h1>\n"
    );
    let lines = run_lines(meta);
    if !lines.is_empty() {
        out.push_str("<ul>\n");
        for line in &lines {
            let item = line.trim_start();
            let class = if item.len() < line.len() {
                " class=\"sub\""
            } else {
                ""
            };
            let _ = writeln!(out, "<li{class}>{}</li>", esc(item));
        }
        out.push_str("</ul>\n");
    }
    if !meta.records_scanned {
        let _ = writeln!(out, "<p class=\"warn\">{}</p>", esc(NOTHING_SCANNED));
    }
    for s in sections {
        html_section(&mut out, s);
    }
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

fn html_section(out: &mut String, s: &Section) {
    let _ = writeln!(out, "<section>\n<h2>{}: {}</h2>", esc(s.name), esc(s.title));
    if !s.summary.is_empty() {
        out.push_str("<ul>\n");
        for (k, v) in &s.summary {
            let _ = writeln!(
                out,
                "<li>{}: {}</li>",
                esc(&k.replace('_', " ")),
                esc(&cell(v))
            );
        }
        out.push_str("</ul>\n");
    }
    for t in &s.tables {
        html_table(out, t);
    }
    if s.name == "ranked"
        && let Some(chart) = s.tables.first().and_then(ranked_chart)
    {
        out.push_str(&chart);
    }
    for n in &s.notes {
        let _ = writeln!(out, "<p>Note: {}</p>", esc(n));
    }
    out.push_str("</section>\n");
}

fn html_table(out: &mut String, t: &Table) {
    let numeric = t.numeric();
    let class = |n: bool| if n { " class=\"num\"" } else { "" };
    let _ = write!(
        out,
        "<table>\n<caption>{}</caption>\n<thead>\n<tr>",
        esc(&t.title)
    );
    for (c, n) in t.columns.iter().zip(&numeric) {
        let _ = write!(
            out,
            "<th scope=\"col\"{}>{}</th>",
            class(*n),
            esc(&c.replace('_', " "))
        );
    }
    out.push_str("</tr>\n</thead>\n<tbody>\n");
    for r in &t.rows {
        out.push_str("<tr>");
        for (c, n) in r.iter().zip(&t.columns).zip(&numeric) {
            let _ = write!(out, "<td{}>{}</td>", class(*n), esc(&text_cell(c)));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</tbody>\n</table>\n");
    if t.omitted > 0 {
        let _ = writeln!(
            out,
            "<p><em>{} more rows; raise --limit to see them</em></p>",
            t.omitted
        );
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn base64_pads_each_length() {
        for (bytes, want) in [
            (&b""[..], ""),
            (b"M", "TQ=="),
            (b"Ma", "TWE="),
            (b"Man", "TWFu"),
            (b"\xff\xfe\xfd\xfc", "//79/A=="),
        ] {
            assert_eq!(base64(bytes), want);
        }
    }

    /// The policy names the style element's SHA-256, worked out apart from this code, so a
    /// browser applies the styles: change it with them.
    #[test]
    fn the_policy_allows_the_style_element_by_its_hash() {
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[],
            skipped_roots: &[],
            home: None,
            records_scanned: true,
        };
        let page = html(&meta, &[]);
        assert!(page.contains(&format!("<style>{STYLE}</style>")), "{page}");
        assert!(
            page.contains("style-src 'sha256-6Qe+LZkp42fINip+BMj9KuXjB3M1NqFrg00W6upq7C8='\""),
            "{page}"
        );
        // No run lines and records scanned: no list and no warning above the sections.
        assert!(!page.contains("<ul>"), "{page}");
        assert!(!page.contains("class=\"warn\""), "{page}");
    }

    /// Names, folder paths and model names come from transcripts, so each is escaped.
    #[test]
    fn html_escapes_every_value_and_keeps_the_figures() {
        let hostile = "<script>alert(\"x\")</script> & 'y'";
        let mut table = Table::new("By model", vec!["model", "replies", "input_usd_est"]);
        table.rows = vec![
            vec![json!(hostile), json!(3), json!(1.5)],
            vec![json!("a\r\nb\rc"), Value::Null, json!(0)],
        ];
        table.omitted = 2;
        let section = Section {
            name: "models",
            title: "Cost by model",
            summary: vec![("session_name".to_owned(), json!(hostile))],
            tables: vec![table],
            notes: vec![hostile.to_owned()],
        };
        let skipped = [
            format!("missing: /tmp/{hostile}"),
            "  unreadable: x".to_owned(),
        ];
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[],
            skipped_roots: &skipped,
            home: None,
            records_scanned: false,
        };
        let page = html(&meta, &[section]);
        let escaped = "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;y&#39;";
        assert_eq!(page.matches(escaped).count(), 4, "{page}");
        for absent in ["<script", "src=", "href=", "url(", "@import"] {
            assert!(!page.contains(absent), "{absent}\n{page}");
        }
        for want in [
            "<!DOCTYPE html>\n<html lang=\"en\">\n",
            "content=\"default-src 'none'; style-src 'sha256-",
            "prefers-color-scheme: dark",
            "<li>missing: /tmp/&lt;script",
            "<li class=\"sub\">unreadable: x</li>",
            "<p class=\"warn\">Nothing scanned",
            "<h2>models: Cost by model</h2>",
            "<li>session name: &lt;script",
            "<caption>By model</caption>",
            "<th scope=\"col\">model</th><th scope=\"col\" class=\"num\">replies</th>",
            "<td class=\"num\">3</td><td class=\"num\">1.50</td>",
            "<td>a<br>b<br>c</td><td class=\"num\">-</td><td class=\"num\">0.00</td>",
            "<p><em>2 more rows; raise --limit to see them</em></p>",
            "<p>Note: &lt;script",
            "</main>\n</body>\n</html>\n",
        ] {
            assert!(page.contains(want), "{want}\n{page}");
        }
    }

    /// A ranked table as `ranked::section` builds it, with `rows` of section, finding and
    /// dollars.
    fn ranked(rows: Vec<(Value, Value, Value)>) -> Section {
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
        table.rows = rows
            .into_iter()
            .map(|(s, f, usd)| vec![s, f, json!(1), usd, json!(0)])
            .collect();
        Section {
            name: "ranked",
            title: "the largest estimated costs across sections",
            summary: Vec::new(),
            tables: vec![table],
            notes: Vec::new(),
        }
    }

    fn page_of(sections: &[Section]) -> String {
        let meta = Meta {
            since: Timestamp::UNIX_EPOCH,
            roots: &[],
            skipped_roots: &[],
            home: None,
            records_scanned: true,
        };
        html(&meta, sections)
    }

    /// The chart is styled only by classes of the hashed style element: the policy's hash
    /// covers its rules, and the chart carries no style attribute, script, link or URL.
    #[test]
    fn the_chart_is_styled_only_by_the_hashed_style_element() {
        let page = page_of(&[ranked(vec![
            (json!("polls"), json!("output"), json!(2.5)),
            (json!("rereads"), json!("files"), json!(1.25)),
        ])]);
        let style = base64(&Sha256::digest(STYLE));
        assert!(
            page.contains(&format!("style-src 'sha256-{style}'")),
            "{page}"
        );
        for rule in [".chart text", ".chart .bar", ".chart .axis", ".chart .val"] {
            assert!(STYLE.contains(rule), "{rule}");
        }
        assert_eq!(page.matches("<svg class=\"chart\"").count(), 1, "{page}");
        assert_eq!(page.matches("<style").count(), 1, "{page}");
        for absent in [
            " style=", "<script", "href", "src=", "url(", "xmlns", "fill=", " on",
        ] {
            let svg = &page[page.find("<svg").unwrap()..page.find("</svg>").unwrap()];
            assert!(!svg.contains(absent), "{absent}\n{svg}");
        }
        // The largest figure takes the whole plot and the others their share of it, in the
        // table's order.
        let full = page.find("width=\"620.0\"").expect("full bar");
        let half = page.find("width=\"310.0\"").expect("half bar");
        assert!(full < half, "{page}");
        assert!(page.contains(">$2.50</text>") && page.contains(">$1.25</text>"));
    }

    /// Section and finding text is escaped for SVG: no markup gets in, a line break or
    /// control character is a space rather than `<br>`, and a long label is cut with its
    /// whole text kept as the tooltip.
    #[test]
    fn the_chart_escapes_hostile_labels() {
        let hostile = "<script>alert(\"x\")</script> & 'y'\r\n\u{0}</text><a>";
        let long = "é".repeat(200);
        let page = page_of(&[ranked(vec![
            (json!(hostile), json!(hostile), json!(1.0)),
            (json!("schemas"), json!(long), json!(0.5)),
        ])]);
        let svg = &page[page.find("<svg").unwrap()..page.find("</svg>").unwrap()];
        for absent in ["<script", "<br>", "<a>", "</text><a>", "\u{0}", "\r", "'y'"] {
            assert!(!svg.contains(absent), "{absent:?}\n{svg}");
        }
        let escaped = "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;y&#39;   \
                       &lt;/text&gt;&lt;a&gt;";
        assert!(svg.contains(&format!("{escaped}: {escaped}")), "{svg}");
        assert_eq!(svg.matches("<text").count(), 4, "{svg}");
        assert_eq!(svg.matches("</text>").count(), 4, "{svg}");
        let clipped = format!(">schemas: {}…</text>", "é".repeat(CHART_LABEL - 10));
        assert!(svg.contains(&clipped), "{svg}");
        assert!(
            svg.contains(&format!("<title>schemas: {}: $0.50</title>", long)),
            "{svg}"
        );
        assert_eq!(svg_esc("a\nb\tc"), "a b c");
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "ab…");
    }

    /// A figure that is zero, missing, negative or not finite draws no bar and no
    /// unbounded width; an empty table or a table without the dollar column draws no chart.
    #[test]
    fn the_chart_handles_zero_missing_and_non_finite_figures() {
        assert!(bar_width(f64::NAN, 1.0).abs() < f64::EPSILON);
        assert!(bar_width(1.0, f64::NAN).abs() < f64::EPSILON);
        assert!(bar_width(f64::INFINITY, 1.0).abs() < f64::EPSILON);
        assert!(bar_width(1.0, f64::INFINITY).abs() < f64::EPSILON);
        assert!(bar_width(0.0, 1.0).abs() < f64::EPSILON);
        assert!(bar_width(-1.0, 1.0).abs() < f64::EPSILON);
        assert!(bar_width(1.0, 0.0).abs() < f64::EPSILON);
        assert!((bar_width(1e-9, 1.0) - 1.0).abs() < f64::EPSILON);
        assert!((bar_width(2.0, 1.0) - CHART_PLOT).abs() < f64::EPSILON);

        // JSON holds no NaN: serde_json writes it as null, which prints as "-".
        let page = page_of(&[ranked(vec![
            (json!("polls"), json!("a"), json!(f64::NAN)),
            (json!("rereads"), json!("b"), json!(0.0)),
            (json!("schemas"), json!("c"), json!("x")),
            (json!("schemas"), json!("d"), json!(-3.0)),
        ])]);
        let svg = &page[page.find("<svg").unwrap()..page.find("</svg>").unwrap()];
        assert!(!svg.contains("<rect"), "{svg}");
        assert!(!svg.contains("NaN") && !svg.contains("inf"), "{svg}");
        assert_eq!(svg.matches(">-</text>").count(), 2, "{svg}");
        assert!(svg.contains(">$0.00</text>") && svg.contains(">-$3.00</text>"));
        assert!(svg.contains("viewBox=\"0 0 720 188\""), "{svg}");

        let empty = page_of(&[ranked(Vec::new())]);
        assert!(!empty.contains("<svg"), "{empty}");
        assert!(
            empty.contains("<caption>Most dollars first</caption>"),
            "{empty}"
        );
        let mut other = ranked(vec![(json!("polls"), json!("a"), json!(1.0))]);
        other.tables[0].columns[3] = "other_usd_est";
        assert!(ranked_chart(&other.tables[0]).is_none());
        // Only the ranked section draws a chart.
        let mut models = ranked(vec![(json!("polls"), json!("a"), json!(1.0))]);
        models.name = "models";
        assert!(!page_of(&[models]).contains("<svg"));
    }
}
