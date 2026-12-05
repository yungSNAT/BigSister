//! The HTML rendering of a report: one page with its styles inline, no script and nothing
//! to fetch, which its content security policy also forbids.

use std::fmt::Write as _;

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
";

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

/// Renders sections as one HTML page: the sections, summaries, tables and notes
/// [`super::markdown`] prints, with the figures [`super::text`] prints.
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
            page.contains("style-src 'sha256-zv2twOUZz0iRknngazrHUwGneDJhkJ1dPXOpuPFuI2Q='\""),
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
}
