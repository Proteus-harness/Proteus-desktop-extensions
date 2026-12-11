// Адаптировано из Zed: crates/markdown/src/parser.rs (parse_links_only).
//! Plain messages retain every authored character. Only http(s) URL spans
//! receive links; the existing parser supplies Unicode/punctuation boundaries.
use anyhow::anyhow;
use markdown::{Constructs, ParseOptions, mdast::Node};
use proteus_extension::{Result, Value, ui};
use std::ops::Range;

pub(super) fn render(id: &str, source: &str) -> Result<Value> {
    let links = links(source)?;
    const OPEN: &str = "<div style=\"white-space: pre-wrap\">";
    const CLOSE: &str = "</div>";
    // Even when escaping and links enlarge the result, this entire minimum
    // is needed. Ordinary messages fit without growing a header-only String.
    let mut html = String::with_capacity(OPEN.len() + source.len() + CLOSE.len());
    html.push_str(OPEN);
    let mut cursor = 0;
    for range in links {
        escape(&source[cursor..range.start], &mut html, "");
        html.push_str("<a href=\"");
        let escaped_start = html.len();
        escape(&source[range.clone()], &mut html, "");
        let escaped_end = html.len();
        html.push_str("\">");
        html.extend_from_within(escaped_start..escaped_end);
        html.push_str("</a>");
        cursor = range.end;
    }
    escape(&source[cursor..], &mut html, CLOSE);
    Ok(ui::rich_text(id, html))
}

fn links(source: &str) -> Result<Vec<Range<usize>>> {
    // Only a literal lowercase HTTP(S) prefix can pass collect's source check.
    let is_http = |end| {
        let prefix = &source[..end];
        prefix.ends_with("http") || prefix.ends_with("https")
    };
    let Some((first, _)) = source.match_indices("://").find(|&(end, _)| is_http(end)) else {
        return Ok(Vec::new());
    };
    // For CRLF paragraphs the first newline's trailing LF precedes a full
    // second CRLF. Keep that second line ending intact at the slice start.
    let mut ranges = Vec::new();
    let blank = if source.contains("\n\n") {
        "\n\n"
    } else if source.contains("\n\r\n") {
        "\n\r\n"
    } else {
        parse_links(source, 0, &mut ranges)?;
        return Ok(ranges);
    };
    let last = source
        .rmatch_indices("://")
        .find(|&(end, _)| is_http(end))
        .map_or(first, |(end, _)| end)
        + 3;
    // With only the literal autolink construct, a blank line cannot
    // continue a link. Keep a leading real line ending (not a fresh document BOM)
    // and the trailing blank line (not a synthetic EOF after punctuation).
    let start = source[..first].rfind(blank).map_or(0, |i| i + 1);
    let end = source[last..]
        .find(blank)
        .map_or(source.len(), |i| last + i + blank.len());
    parse_links(&source[start..end], start, &mut ranges)?;
    Ok(ranges)
}

// Store positions in full-message coordinates in one list, even across slices.
// Do not feed large, unrelated plain paragraphs to the Markdown parser just
// because there are links on both sides. Keep short/dense spans in one parse.
fn parse_links(source: &str, offset: usize, ranges: &mut Vec<Range<usize>>) -> Result<()> {
    const MIN_GAP: usize = 8 * 1024;
    if source.len() < MIN_GAP {
        return full_links(source, offset, ranges);
    }
    let mut start = 0;
    let mut separators = source.match_indices("://").map(|(i, _)| i);
    let Some(mut previous) = separators.next() else {
        return Ok(());
    };
    for next in separators {
        let gap_start = previous + 3;
        previous = next;
        let gap = &source[gap_start..next];
        if gap.len() < MIN_GAP {
            continue;
        }
        // Preserve a trailing blank line before each cut and a leading real
        // line ending after it. No literal URL can span this gap.
        let blank = if gap.contains("\n\n") {
            "\n\n"
        } else {
            "\n\r\n"
        };
        if let (Some(left), Some(right)) = (gap.find(blank), gap.rfind(blank))
            && right.saturating_sub(left + 1) >= MIN_GAP
        {
            let end = gap_start + left + blank.len();
            full_links(&source[start..end], offset + start, ranges)?;
            start = gap_start + right + 1;
        }
    }
    if start == 0 {
        return full_links(source, offset, ranges);
    }
    full_links(&source[start..], offset + start, ranges)
}

fn full_links(source: &str, offset: usize, ranges: &mut Vec<Range<usize>>) -> Result<()> {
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
    collect(&root, source, offset, ranges);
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

fn escape(source: &str, output: &mut String, ending: &str) {
    let mut start = 0;
    for (index, byte) in source.bytes().enumerate() {
        let replacement = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => continue,
        };
        // Matched ASCII bytes cannot be inside a UTF-8 code point.
        if start < index {
            output.push_str(&source[start..index]);
        }
        output.push_str(replacement);
        start = index + 1;
    }
    let tail = &source[start..];
    if !ending.is_empty() {
        // Reserve the final literal bytes and closing tag together. A large
        // ordinary tail can then move into rich_text without a growth or copy
        // just to append the footer.
        output.reserve_exact(tail.len() + ending.len());
    }
    output.push_str(tail);
    output.push_str(ending);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(source: &str) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        full_links(source, 0, &mut ranges).unwrap();
        ranges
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
                let mut uncropped = Vec::new();
                parse_links(&source, 0, &mut uncropped).unwrap();
                assert_eq!(links(&source).unwrap(), uncropped);
            }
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
