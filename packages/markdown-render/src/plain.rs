// Адаптировано из Zed: crates/markdown/src/parser.rs (parse_links_only).
//! Plain messages retain every authored character. Only http(s) URL spans
//! receive links; the existing parser supplies Unicode/punctuation boundaries.
use super::escape::{self, ATTRIBUTE};
use anyhow::anyhow;
use markdown::{Constructs, ParseOptions, mdast::Node};
use proteus_extension::{Result, Value, ui};
use std::ops::Range;

pub(super) fn render(id: &str, source: &str) -> Result<Value> {
    let escape = escape::push::<ATTRIBUTE>;
    let links = links(source)?;
    const OPEN: &str = "<div style=\"white-space: pre-wrap\">";
    const CLOSE: &str = "</div>";
    const LINK_OPEN: &str = "<a href=\"";
    const LINK_BODY: &str = "\">";
    const LINK_CLOSE: &str = "</a>";
    // Escape-heavy logs would repeatedly grow a large scratch buffer before
    // the widget tightens it. Count the escaping expansion only for large
    // messages; small messages still need no additional pass.
    let large = source.len() >= 16 * 1024;
    let mut payload_bytes = source.len();
    if large {
        payload_bytes += attribute_escape_extra(source);
    }
    for range in &links {
        // Each URL appears as both href and visible text.
        payload_bytes += LINK_OPEN.len() + range.len() + LINK_BODY.len() + LINK_CLOSE.len();
        if large {
            payload_bytes += attribute_escape_extra(&source[range.clone()]);
        }
    }
    let mut html = String::with_capacity(OPEN.len() + payload_bytes + CLOSE.len());
    html.push_str(OPEN);
    let mut cursor = 0;
    for range in links {
        escape(&source[cursor..range.start], &mut html, "");
        html.push_str(LINK_OPEN);
        let escaped_start = html.len();
        escape(&source[range.clone()], &mut html, "");
        let escaped_end = html.len();
        html.push_str(LINK_BODY);
        html.extend_from_within(escaped_start..escaped_end);
        html.push_str(LINK_CLOSE);
        cursor = range.end;
    }
    escape(&source[cursor..], &mut html, CLOSE);
    #[cfg(test)]
    HTML_SIZE.set((html.len(), html.capacity()));
    Ok(ui::rich_text(id, html))
}

// Extra encoded bytes for escape::push::<ATTRIBUTE>. This is only a size
// hint; the renderer still escapes both attributes and text in one place.
fn attribute_escape_extra(source: &str) -> usize {
    source.bytes().map(|byte| match byte {
        b'"' => 5,      // &quot;
        b'&' => 4,      // &amp;
        b'<' | b'>' => 3, // &lt; or &gt;
        _ => 0,
    }).sum()
}

fn links(source: &str) -> Result<Vec<Range<usize>>> {
    const MIN_GAP: usize = 8 * 1024;
    const LINE_ENDINGS: [char; 2] = ['\r', '\n'];
    // Only a literal lowercase HTTP(S) prefix can pass collect's source check.
    let is_http = |end| {
        let prefix = &source[..end];
        prefix.ends_with("http") || prefix.ends_with("https")
    };
    let Some((first, _)) = source.match_indices("://").find(|&(end, _)| is_http(end)) else {
        return Ok(Vec::new());
    };
    let mut ranges = Vec::new();
    let last = source
        .rmatch_indices("://")
        .find(|&(end, _)| is_http(end))
        .map_or(first, |(end, _)| end)
        + 3;
    // Literal autolinks cannot span line endings. Use the local line
    // around each candidate, even when an unrelated blank line exists.
    // Preserve complete CRLF and actual boundaries on both sides.
    let start = source[..first]
        .rfind(LINE_ENDINGS)
        .map_or(0, |at| line_ending_start(source, at));
    let end = source[last..]
        .find(LINE_ENDINGS)
        .map_or(source.len(), |at| line_ending_end(source, last + at));
    // Only discard a gap between HTTP candidates when both sides include
    // an actual line ending and a substantial interior would be skipped.
    let mut part = start;
    if end - start >= MIN_GAP {
        let mut previous_end = None;
        for (relative, _) in source[start..end].match_indices("://") {
            let next = start + relative;
            // Other schemes are never rendered as links. Do not split a
            // sparse HTTP gap at every literal file or build-log location.
            if !is_http(next) {
                continue;
            }
            let Some(gap_start) = previous_end.replace(next + 3) else {
                continue;
            };
            let gap = &source[gap_start..next];
            if gap.len() < MIN_GAP {
                continue;
            }
            let cuts = gap
                .find(LINE_ENDINGS)
                .zip(gap.rfind(LINE_ENDINGS))
                .map(|(left, right)| (line_ending_end(gap, left), line_ending_start(gap, right)));
            if let Some((left, right)) = cuts
                && right.saturating_sub(left) >= MIN_GAP
            {
                full_links(source, part..gap_start + left, &mut ranges)?;
                part = gap_start + right;
            }
        }
    }
    full_links(source, part..end, &mut ranges)?;
    Ok(ranges)
}

fn line_ending_start(source: &str, at: usize) -> usize {
    let bytes = source.as_bytes();
    at - usize::from(at > 0 && bytes[at] == b'\n' && bytes[at - 1] == b'\r')
}

fn line_ending_end(source: &str, at: usize) -> usize {
    let bytes = source.as_bytes();
    at + 1 + usize::from(bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n'))
}

#[cfg(test)]
thread_local! {
    static HTML_SIZE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static PARSED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn full_links(message: &str, span: Range<usize>, ranges: &mut Vec<Range<usize>>) -> Result<()> {
    #[cfg(test)]
    PARSED_BYTES.set(PARSED_BYTES.get() + span.len());
    let source = &message[span.clone()];
    // No emphasis, escapes, code, HTML, images or authored Markdown links are
    // interpreted. Autolink literal is the only enabled construct.
    let constructs = Constructs {
        attention: false,
        autolink: false,
        block_quote: false,
        character_escape: false,
        character_reference: false,
        code_indented: false,
        code_fenced: false,
        code_text: false,
        definition: false,
        frontmatter: false,
        gfm_autolink_literal: true,
        gfm_footnote_definition: false,
        gfm_label_start_footnote: false,
        gfm_strikethrough: false,
        gfm_table: false,
        gfm_task_list_item: false,
        hard_break_escape: false,
        hard_break_trailing: false,
        heading_atx: false,
        heading_setext: false,
        html_flow: false,
        html_text: false,
        label_start_image: false,
        label_start_link: false,
        label_end: false,
        list_item: false,
        math_flow: false,
        math_text: false,
        mdx_esm: false,
        mdx_expression_flow: false,
        mdx_expression_text: false,
        mdx_jsx_flow: false,
        mdx_jsx_text: false,
        thematic_break: false,
    };
    let root = markdown::to_mdast(
        source,
        &ParseOptions {
            constructs,
            ..Default::default()
        },
    )
    .map_err(|error| anyhow!("{error}"))?;
    collect(&root, source, span.start, ranges);
    Ok(())
}

fn collect(node: &Node, source: &str, offset: usize, links: &mut Vec<Range<usize>>) {
    if let Node::Link(link) = node
        && let Some(position) = &link.position
    {
        let range = position.start.offset..position.end.offset;
        if source
            .get(range.clone())
            .is_some_and(|text| text.starts_with("https://") || text.starts_with("http://"))
        {
            links.push(offset + range.start..offset + range.end);
        }
        return;
    }
    if let Some(children) = node.children() {
        for child in children {
            collect(child, source, offset, links);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(source: &str) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        full_links(source, 0..source.len(), &mut ranges).unwrap();
        ranges
    }

    #[test]
    fn escaped_json_log_and_query_use_exact_html_capacity() {
        let raw = r#"{"msg":"Ж<&>","status":"ok"}"#;
        let encoded = "{&quot;msg&quot;:&quot;Ж&lt;&amp;&gt;&quot;,&quot;status&quot;:&quot;ok&quot;}";
        let url = "https://example.org/log?a=10&b=20";
        let escaped_url = "https://example.org/log?a=10&amp;b=20";
        let source = format!("{}{url}", format!("{raw}\r\n").repeat(8192));
        let rendered = render("json-log", &source).unwrap();
        let expected = format!(
            "<div style=\"white-space: pre-wrap\">{}<a href=\"{escaped_url}\">{escaped_url}</a></div>",
            format!("{encoded}\r\n").repeat(8192),
        );
        assert_eq!(rendered["html"].as_str(), Some(expected.as_str()));
        let (len, capacity) = HTML_SIZE.get();
        assert_eq!(len, expected.len());
        assert_eq!(capacity, len, "escaped log left HTML scratch slack");
    }

    #[test]
    fn a_link_at_the_end_of_a_long_build_log_needs_no_geometric_html_growth() {
        let log = "Compiling crate package 09 🧭\n".repeat(36_000);
        let url = "https://example.org/log/123";
        let source = format!("{log}{url}");
        let rendered = render("log", &source).unwrap();
        let expected = format!(r#"<div style="white-space: pre-wrap">{log}<a href="{url}">{url}</a></div>"#);
        assert_eq!(rendered["html"], expected);
        let (len, capacity) = HTML_SIZE.get();
        assert_eq!(len, expected.len());
        assert!(len > 1024 * 1024);
        assert_eq!(capacity, len, "plain HTML needed {len} bytes but grew to {capacity}");
    }

    #[test]
    fn plain_message_only_marks_urls_and_keeps_markdown_html_and_whitespace_literal() {
        let source = "  **жирный** `код` <b>&amp;</b>\n\n[текст](https://example.com/a?q=1&b=2)\nhttps://example.org/path).  ";
        let ranges = links(source).unwrap();
        assert_eq!(
            ranges
                .iter()
                .map(|range| &source[range.clone()])
                .collect::<Vec<_>>(),
            ["https://example.com/a?q=1&b=2", "https://example.org/path"]
        );
        let node = render("plain", source).unwrap();
        let html = node["html"].as_str().unwrap();
        assert!(html.starts_with("<div style=\"white-space: pre-wrap\">  **жирный** `код` &lt;b&gt;&amp;amp;&lt;/b&gt;\n\n[текст](<a href="));
        assert!(html.ends_with("</a>).  </div>"));
        assert!(!html.contains("<strong>"));
        assert!(!html.contains("<code>"));
        assert!(!html.contains("<img"));
        assert_eq!(
            render("plain", r#""'&<>"#).unwrap()["html"],
            r#"<div style="white-space: pre-wrap">&quot;'&amp;&lt;&gt;</div>"#
        );
    }

    #[test]
    fn sparse_plain_ranges_match_the_complete_parser_across_large_interiors() {
        let gap = "простая строка & < > 🦀\n".repeat(350);
        for prefix in ["", "\u{feff}", "🌊 "] {
            for tail in [").", "?!", "&amp;"] {
                let source = format!(
                    "{prefix}https://example.org/a{tail}\n\n{gap}\n\n\u{feff}http://example.ru/б{tail}\n\n{gap}\n\nhttps://example.com/z"
                );
                assert_eq!(links(&source).unwrap(), reference(&source));
            }
        }
    }

    #[test]
    fn cropped_sparse_blocks_publish_absolute_utf8_offsets() {
        let gap = "雪& строка\r\n".repeat(900);
        let source = format!(
            "префикс\r\n\r\n🌊 https://example.org/α?q=1&b=2\r\n\r\n{gap}\r\n\r\nhttp://example.net/b).\r\n\r\n{gap}\r\n\r\nhttps://example.com/c!\r\n\r\nхвост"
        );
        let ranges = links(&source).unwrap();
        assert_eq!(ranges, reference(&source));
        assert_eq!(ranges.len(), 3);
        assert!(ranges.iter().all(|r| source[r.clone()].starts_with("http")));
    }

    #[test]
    fn non_http_source_locations_do_not_force_parsing_a_large_log_between_links() {
        let gap = "Сборка file://fixture/file.rs · ftp://artifacts/source\r\n".repeat(1800);
        let message = format!(
            "https://example.com/start\r\n\r\n{gap}\r\n\r\nhttp://example.org/end)."
        );
        let expected = reference(&message);
        PARSED_BYTES.set(0);
        assert_eq!(links(&message).unwrap(), expected);
        assert_eq!(expected.len(), 2);
        let parsed = PARSED_BYTES.get();
        assert!(parsed < 128, "parsed {parsed} unnecessary bytes of a non-HTTP log");
        eprintln!("plaintext link parser: {} total bytes, {parsed} parsed", message.len());
    }

    #[test]
    fn plain_wrapper_preserves_empty_and_literal_unicode_messages() {
        for source in ["", "  Привет 🧪\r\n\nещё строка  "] {
            assert_eq!(
                render("plain", source).unwrap()["html"],
                format!("<div style=\"white-space: pre-wrap\">{source}</div>")
            );
        }
    }

    #[test]
    fn plain_url_crop_preserves_bom_blank_lines_and_unicode_positions() {
        let source = "ignored www.example.org 🦀\r\n\n\u{feff}[https://example.com/a](&amp;\nhttps://example.org/b(é).\n\nwww.example.org https://\n\nпосле";
        let ranges = links(source).unwrap();
        assert_eq!(ranges, reference(source));
        assert_eq!(
            ranges
                .iter()
                .map(|r| &source[r.clone()])
                .collect::<Vec<_>>(),
            ["https://example.com/a", "https://example.org/b(é)"]
        );
    }

    #[test]
    fn plain_url_crop_preserves_crlf_offsets_and_punctuation() {
        for before in ["", "\n\n", "\r\n\r\n", "\n\r\n"] {
            for after in ["", "\n\n", "\r\n\r\n", "\n\r\n"] {
                let source = format!(
                    "начало{before}\u{feff}(https://example.org/α).\r\nhttp://example.com/x?q=1&b=2!{after}конец"
                );
                assert_eq!(links(&source).unwrap(), reference(&source));
            }
        }
    }

    #[test]
    fn sparse_crop_keeps_absolute_offsets_through_mixed_breaks_and_non_http_markers() {
        for size in [8190, 8191, 8192, 8193] {
            let padding = "x".repeat(size);
            let source = format!(
                "пролог\n\n🌊 http://example.org/a\r\n\r\n{padding}\r\n\r\nother://b\n\n{padding}\n\nhttps://example.net/α?q=1&b=2!\n\nконец"
            );
            let ranges = links(&source).unwrap();
            assert_eq!(ranges, reference(&source));
            assert_eq!(ranges.len(), 2);
        }
    }

    #[test]
    fn plaintext_links_do_not_create_email_javascript_or_image_actions() {
        let source =
            "a@example.com www.example.com javascript:alert(1) ![x](http://example.com/a.png)";
        assert_eq!(
            links(source)
                .unwrap()
                .iter()
                .map(|range| &source[range.clone()])
                .collect::<Vec<_>>(),
            ["http://example.com/a.png"]
        );
        assert_eq!(
            render("plain", "<script>alert(1)</script>").unwrap()["html"],
            "<div style=\"white-space: pre-wrap\">&lt;script&gt;alert(1)&lt;/script&gt;</div>"
        );
    }
}

#[cfg(test)]
#[test]
fn one_log_line_with_links_does_not_parse_other_lines_when_no_blank_line_exists() {
    let prelude = "обычная строка журнала /workspace/output.rs\r\n".repeat(4096);
    let suffix = "следующая строка без ссылок \u{feff}\r\n".repeat(4096);
    let message = format!("{prelude}🦀 (https://example.com/α?q=1&b=2), http://example.org/b).\r\n{suffix}");
    let mut expected = Vec::new();
    full_links(&message, 0..message.len(), &mut expected).unwrap();
    assert_eq!(expected.len(), 2);
    PARSED_BYTES.set(0);
    assert_eq!(links(&message).unwrap(), expected);
    let parsed = PARSED_BYTES.get();
    assert!(parsed < 256, "read {parsed} bytes for one log line");
    eprintln!("plain linker: {} -> {parsed} parser input bytes", message.len());
}

#[cfg(test)]
#[test]
fn single_link_line_crop_matches_full_parser_at_unicode_and_line_boundaries() {
    for line_end in ["\n", "\r\n", "\r"] {
        for before in ["", "prefix 🦀", "\u{feff}first \tline"] {
            for after in ["", "suffix 🍵", "\u{feff}tail"] {
                for link_line in [
                    "\u{feff}(http://example.org/α?q=1&b=2).",
                    "  word: https://example.org/б?! trailing",
                    "nothttp://example.org/absent and http://example.com/path).",
                    "\t[https://example.com/a](https://example.com/b)",
                ] {
                    let source = format!("{before}{line_end}{link_line}{line_end}{after}");
                    let mut expected = Vec::new();
                    full_links(&source, 0..source.len(), &mut expected).unwrap();
                    assert_eq!(links(&source).unwrap(), expected, "{source:?}");
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn separate_link_lines_skip_long_log_regions_without_blank_lines() {
    let leading = "Cargo: compiled another ordinary target 🦀\r\n".repeat(4096);
    let between = "workspace: file://fixtures/repo build: complete\n".repeat(4096);
    let trailing = "warning: build trace ended 🦀\r\n".repeat(4096);
    let source = format!(
        "{leading}🦀 see https://example.com/α?q=a&b=c).\r\n{between}more at http://example.net/tail.\n{trailing}"
    );
    let mut reference = Vec::new();
    full_links(&source, 0..source.len(), &mut reference).unwrap();
    assert_eq!(reference.len(), 2);
    PARSED_BYTES.set(0);
    assert_eq!(links(&source).unwrap(), reference);
    let parsed = PARSED_BYTES.get();
    assert!(parsed < 256, "sent {parsed} log bytes to the link parser");
    eprintln!("multi-line plain links: {} -> {parsed} parser input bytes", source.len());
}

#[cfg(test)]
#[test]
fn carriage_return_progress_log_crops_ordinary_http_candidates() {
    let progress = "Building target: retained progress frame 🦀\r".repeat(2048);
    let source = format!("{progress}See https://example.org/α?q=a&b=c).\r{progress}Details: http://example.net/tail\r{progress}");
    let mut reference = Vec::new();
    full_links(&source, 0..source.len(), &mut reference).unwrap();
    assert_eq!(reference.len(), 2);
    PARSED_BYTES.set(0);
    assert_eq!(links(&source).unwrap(), reference);
    let parsed = PARSED_BYTES.get();
    eprintln!("CR progress log: {} bytes total, {parsed} bytes parsed", source.len());
    assert!(parsed < 256);
}

#[cfg(test)]
#[test]
fn a_blank_line_does_not_send_the_remaining_plain_log_to_the_link_parser() {
    for eol in ["\n", "\r\n", "\r"] {
        let log = format!("Compiling · file://build/α{eol}").repeat(4096);
        let source = format!(
            "Build log\n\n{log}\u{feff}(https://example.org/α?q=1&b=2).{eol}{log}See http://example.net/б!{eol}{log}"
        );
        let mut expected = Vec::new();
        full_links(&source, 0..source.len(), &mut expected).unwrap();
        assert_eq!(expected.len(), 2);
        PARSED_BYTES.set(0);
        let rendered = render("log", &source).unwrap();
        let html = rendered["html"].as_str().unwrap();
        let mut cursor = 0;
        let mut expected_html = String::from("<div style=\"white-space: pre-wrap\">");
        for range in expected {
            escape::push::<ATTRIBUTE>(&source[cursor..range.start], &mut expected_html, "");
            let url = &source[range.clone()];
            expected_html.push_str("<a href=\"");
            escape::push::<ATTRIBUTE>(url, &mut expected_html, "\">");
            escape::push::<ATTRIBUTE>(url, &mut expected_html, "</a>");
            cursor = range.end;
        }
        escape::push::<ATTRIBUTE>(&source[cursor..], &mut expected_html, "</div>");
        assert_eq!(html, expected_html);
        let parsed = PARSED_BYTES.get();
        eprintln!("mixed plain log ({eol:?}): {} total bytes, {parsed} parsed", source.len());
        assert!(parsed < 256, "sent {parsed} log bytes to the link parser");
    }
}
