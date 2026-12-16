// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (replace only completed top-level registered fences).
//! Exact source offsets and stable ordinal identity of root code/math blocks.
use super::RenderLanguages;
use std::{borrow::Cow, ops::Range};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Fence<'a> {
    pub ordinal: usize,
    pub range: Range<usize>,
    pub language: String,
    pub body: Body<'a>,
}

/// Only a completed, registered fence may delegate to a child renderer.
/// Indented code and unfinished fences use the parser's normalized buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Body<'a> {
    // Borrow only from a verified closed fence; the parser owns its
    // normalized buffer for indented or unfinished code.
    Code(Cow<'a, str>),
    Child(&'a str),
}

impl Body<'_> {
    pub(super) fn completed(&self) -> bool {
        matches!(self, Self::Code(Cow::Borrowed(_)) | Self::Child(_))
    }
}

/// A prose cut also ends a run of zero or more routed blocks. Record its
/// rank while visiting root nodes, not by comparing byte ranges at render time.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SectionEnd {
    pub offset: usize,
    pub blocks: usize,
}

#[derive(Default)]
pub(super) struct Parsed<'a> {
    pub blocks: Vec<Fence<'a>>,
    pub definitions: String,
    pub retained_end: usize,
    pub retained_definitions: usize,
    pub prose_breaks: Vec<SectionEnd>,
    // One witness is sufficient to invalidate a prefix when splitting resumes.
    pub deferred_cut: Option<usize>,
    pub prose_at_start: bool,
}

impl Parsed<'_> {
    // Both offsets are relative to this parse. A cut never bisects a root
    // block, so all definitions visited so far belong to that prefix.
    fn retain_through(&mut self, end: usize) {
        self.retained_end = end;
        self.retained_definitions = self.definitions.len();
    }
}

pub(super) const PROSE_SECTION_BYTES: usize = 1536;

pub(super) fn parse<'a>(
    text: &'a str,
    section_budget: usize,
    languages: &RenderLanguages<'_>,
    check_prose_start: bool,
) -> Parsed<'a> {
    // A single line starting with a letter can only open a paragraph.
    // Inline Markdown is still rendered by the HTML parser. With no line
    // break this cannot contain a subsequent block or a prose split.
    if check_prose_start && text.starts_with(char::is_alphabetic) && !text.contains(['\r', '\n']) {
        return Parsed {
            prose_at_start: true,
            ..Parsed::default()
        };
    }
    // A link definition needs a literal colon immediately after the closing
    // label bracket, even when the label itself spans multiple lines.
    let has_definition_marker = text.contains("]:");
    // Skip the routing tree if there can be no code, math, definitions or
    // enabled prose boundaries. The HTML parser still sees the full prose.
    if !check_prose_start
        && !(section_budget != 0 && text.len() >= PROSE_SECTION_BYTES && has_blank_line(text))
        && !has_definition_marker
        && !["```", "~~~", "$$", "    ", "\t"]
            .iter()
            .any(|marker| text.contains(marker))
    {
        return Parsed::default();
    }
    let mut options = markdown::ParseOptions::gfm();
    // Block routing uses display math; prose handles inline math independently.
    options.constructs.math_flow = true;
    let Ok(root) = markdown::to_mdast(text, &options) else {
        return Parsed::default();
    };
    use markdown::mdast::Node;
    let Node::Root(root) = root else {
        return Parsed::default();
    };
    let prose_at_start = check_prose_start
        && root
            .children
            .first()
            .filter(|node| is_prose(node))
            .and_then(Node::position)
            .is_some_and(|position| !text[..position.start.offset].contains(['\r', '\n']));
    // Route in source order. A cut is relative to the last accepted section
    // or emitted block; never retain every paragraph boundary in a long reply.
    let mut children = root.children.into_iter();
    let mut parsed = Parsed {
        prose_at_start,
        ..Default::default()
    };
    let mut start = 0;
    let mut ordinal = 0;
    while let Some(node) = children.next() {
        if has_definition_marker {
            super::references::append(&node, text, &mut parsed.definitions);
        }
        if matches!(node, Node::Code(_) | Node::Math(_)) {
            if let Some(block) = fence(text, node, languages, ordinal) {
                start = block.range.end;
                // A completed fence at EOF can still change on the next append.
                if block.body.completed()
                    && matches!(text.as_bytes().get(start), Some(b'\r' | b'\n'))
                {
                    parsed.retain_through(start);
                }
                parsed.blocks.push(block);
            }
            // An unfinished formula still occupies its original ordinal.
            ordinal += 1;
        } else if (parsed.prose_breaks.len() < section_budget
            || section_budget == 0 && parsed.deferred_cut.is_none())
            && text.len() - start >= PROSE_SECTION_BYTES
            && let Some(next) = children.as_slice().first()
            && let Some(cut) = prose_break(text, &node, next)
            && cut.saturating_sub(start) >= PROSE_SECTION_BYTES
        {
            if section_budget == 0 {
                parsed.deferred_cut = Some(cut);
            } else {
                parsed.retain_through(cut);
                parsed.prose_breaks.push(SectionEnd {
                    offset: cut,
                    blocks: parsed.blocks.len(),
                });
                start = cut;
            }
        }
    }
    parsed
}

fn fence<'a>(
    text: &'a str,
    node: markdown::mdast::Node,
    languages: &RenderLanguages<'_>,
    ordinal: usize,
) -> Option<Fence<'a>> {
    use markdown::mdast::Node;
    let position = node.position()?;
    let range = position.start.offset..position.end.offset;
    let raw = text.get(range.clone())?;
    let closed = closed_source(raw).map(|source| &raw[source]);
    let (language, body) = if let Node::Code(code) = node {
        let mut language = code.lang.unwrap_or_default();
        language.make_ascii_lowercase();
        let body = match closed {
            Some(source) if languages.can_embed(&language) => Body::Child(source),
            Some(source) => Body::Code(Cow::Borrowed(source)),
            None => Body::Code(Cow::Owned(code.value)),
        };
        (language, body)
    } else {
        // The parser accepts EOF as a math terminator. Leave an
        // unfinished formula in prose, including its opening delimiter.
        let source = closed?;
        match languages.math {
            Some(language) => (language.to_owned(), Body::Child(source)),
            None => ("latex".to_owned(), Body::Code(Cow::Borrowed(source))),
        }
    };
    Some(Fence {
        ordinal,
        range,
        language,
        body,
    })
}

const LINE_ENDINGS: [char; 2] = ['\r', '\n'];

// CRLF is one break. Return the original tail without normalizing its bytes.
fn after_line_ending(text: &str) -> Option<&str> {
    text.strip_prefix("\r\n")
        .or_else(|| text.strip_prefix(LINE_ENDINGS))
}

fn after_next_line_ending(text: &str) -> Option<&str> {
    after_line_ending(&text[text.find(LINE_ENDINGS)?..])
}

fn has_blank_line(mut text: &str) -> bool {
    while let Some(tail) = after_next_line_ending(text) {
        if tail
            .trim_start_matches([' ', '\t'])
            .starts_with(LINE_ENDINGS)
        {
            return true;
        }
        text = tail;
    }
    false
}

fn prose_break(
    text: &str,
    previous: &markdown::mdast::Node,
    next: &markdown::mdast::Node,
) -> Option<usize> {
    use markdown::mdast::Node;
    if !matches!(previous, Node::Paragraph(_)) || !is_prose(next) {
        return None;
    }
    let end = previous.position()?.end.offset;
    let start = next.position()?.start.offset;
    let line = text[..start].rfind(LINE_ENDINGS)? + 1;
    let between = text.get(end..line)?.trim_start_matches([' ', '\t']);
    let after_line = after_line_ending(between)?;
    // Keep the entire blank line in the verified prefix: a later edit at
    // the beginning of the next block cannot extend the previous paragraph.
    (after_line.trim().is_empty() && after_line.contains(LINE_ENDINGS)).then_some(line)
}

fn is_prose(node: &markdown::mdast::Node) -> bool {
    matches!(
        node,
        markdown::mdast::Node::Paragraph(_) | markdown::mdast::Node::Heading(_)
    )
}

fn closed_source(raw: &str) -> Option<Range<usize>> {
    let first_end = raw.len() - after_next_line_ending(raw)?.len();
    let opening = raw[..first_end].trim_start_matches(' ');
    let marker = opening.as_bytes().first().copied()?;
    if !matches!(marker, b'`' | b'~' | b'$') {
        return None;
    }
    let length = opening.bytes().take_while(|byte| *byte == marker).count();
    if length < if marker == b'$' { 2 } else { 3 } {
        return None;
    }
    let end = raw.trim_end_matches(LINE_ENDINGS);
    let closing_start = end.rfind(LINE_ENDINGS)? + 1;
    if closing_start < first_end {
        return None;
    }
    // GFM permits at most three leading columns before the closing fence.
    // A fourth space or non-ASCII trailing whitespace is literal content.
    let line = &end[closing_start..];
    if line.starts_with("    ") {
        return None;
    }
    let closing = line.trim_start_matches(' ');
    let count = closing.bytes().take_while(|byte| *byte == marker).count();
    if count < length || !closing[count..].trim_end_matches([' ', '\t']).is_empty() {
        return None;
    }
    Some(first_end..closing_start)
}

#[cfg(test)]
mod line_ending_tests {
    use super::{Body, RenderLanguages, closed_source, parse};

    #[test]
    fn single_line_prose_fast_path_matches_gfm_block_parser() {
        use markdown::mdast::Node;
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_flow = true;
        let registered = ["rust".into()];
        let languages = RenderLanguages::new(&registered);
        for start in ["a", "Я", "中", "ǅ", "ℵ"] {
            for ending in [
                "",
                " **bold**",
                " [a]: /link",
                " <hr>",
                " `code`",
                " $$x$$",
                "   ",
                " \t",
                " \0",
                " ~~~rust",
                " | A | B |",
                " [^x]: note",
            ] {
                let text = format!("{start}{ending}");
                let Node::Root(expected) = markdown::to_mdast(&text, &options).unwrap() else {
                    panic!("expected a root");
                };
                assert!(matches!(expected.children.as_slice(), [Node::Paragraph(_)]));
                for budget in [0, 1] {
                    let actual = parse(&text, budget, &languages, true);
                    assert!(actual.prose_at_start);
                    assert!(actual.blocks.is_empty());
                    assert!(actual.definitions.is_empty());
                    assert!(actual.prose_breaks.is_empty());
                }
            }
        }
    }

    #[test]
    fn registered_fences_keep_parser_offsets_and_original_payload() {
        for separator in ["\n", "\r\n", "\r"] {
            let source = format!("```MeRmAiD{separator}α --> β{separator}```");
            let document = parse(
                &source,
                1,
                &RenderLanguages::new(&["mermaid".into()]),
                false,
            );
            assert_eq!(document.blocks.len(), 1);
            let fence = &document.blocks[0];
            assert_eq!(fence.language, "mermaid");
            assert_eq!(fence.body, Body::Child(&format!("α --> β{separator}")));
            assert_eq!(&source[fence.range.clone()], source);
        }
    }

    #[test]
    fn unfinished_fences_do_not_publish_a_child_or_lose_the_last_line() {
        let enabled = ["mermaid", "latex"];
        let policy = RenderLanguages::new(&enabled);
        for eol in ["\n", "\r", "\r\n"] {
            for (open, marker) in [("```mermaid", "```"), ("~~~mermaid", "~~~"), ("$$", "$$")] {
                for closing in [format!("    {marker}"), format!("{marker}\u{a0}")] {
                    let input = format!("{open}{eol}x{eol}{closing}");
                    let doc = parse(&input, 1, &policy, false);
                    if marker == "$$" {
                        assert!(doc.blocks.is_empty(), "{input:?}");
                    } else {
                        let [block] = doc.blocks.as_slice() else {
                            panic!("{input:?}")
                        };
                        assert!(
                            matches!(&block.body, Body::Code(std::borrow::Cow::Owned(code)) if code.ends_with(&closing)),
                            "{input:?}"
                        );
                    }
                }
                let valid = format!("{open}{eol}x{eol}   {marker} \t");
                let doc = parse(&valid, 1, &policy, false);
                assert!(matches!(doc.blocks[0].body, Body::Child(_)), "{valid:?}");
            }
        }
    }

    #[test]
    fn completed_fences_preserve_payload_across_line_endings() {
        for first in ["\n", "\r\n", "\r"] {
            for last in ["\n", "\r\n", "\r"] {
                for (open, close) in [("```mermaid", "```"), ("~~~json", "~~~"), ("$$", "$$")] {
                    let source = format!("{open}{first}α + β{last}{close}");
                    let range = closed_source(&source).expect("completed fence");
                    assert_eq!(&source[range], format!("α + β{last}"));
                }
            }
        }
    }

    #[test]
    fn incomplete_or_invalid_closers_remain_unclaimed() {
        for source in [
            "```mermaid",
            "```mermaid\rα",
            "```mermaid\rα\r``",
            "```mermaid\rα\r```oops",
        ] {
            assert_eq!(closed_source(source), None);
        }
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    #[test]
    fn skips_only_unused_prose_boundaries() {
        let policy = RenderLanguages::new(&["mermaid"]);
        let long = format!(
            "{}[^ref]\n\nЗаголовок\n\n~~~mermaid\nA-->B\n~~~\n\n[link]: https://example.test",
            "длинный текст ".repeat(140)
        );
        let split = parse(&long, 1, &policy, false);
        let whole = parse(&long, 0, &policy, false);
        assert!(!split.prose_breaks.is_empty());
        assert!(whole.prose_breaks.is_empty());
        assert_eq!(whole.blocks, split.blocks);
        assert_eq!(whole.definitions, "[link]: <https://example.test>\n");
        assert_eq!(whole.definitions, split.definitions);
        assert_eq!(whole.retained_definitions, split.retained_definitions);
        assert_eq!(whole.retained_definitions, 0);

        let short = "первый\n\nвторой\n\n~~~mermaid\nA-->B\n~~~";
        let parsed = parse(short, 1, &policy, false);
        assert!(parsed.prose_breaks.is_empty());
        assert_eq!(parsed.blocks.len(), 1);
    }

    #[test]
    fn routes_only_eligible_sections_and_keeps_blocks_after_budget_is_spent() {
        let languages = RenderLanguages::new(&["mermaid"]);
        let short = "a\n\n".repeat(PROSE_SECTION_BYTES / 3 - 1);
        let fence = "~~~mermaid\nA-->B\n~~~";
        let source = format!("{short}b\n\nc\n\nz\n\n{fence}\n\n{short}d\n\ne\n\n{fence}");
        let first = PROSE_SECTION_BYTES;
        // The two newlines after the fence count, but do not alone complete
        // the short section. Adding d and its blank line does.
        let second = source.find("e\n\n").unwrap();
        for (budget, expected) in [(0, vec![]), (1, vec![first]), (2, vec![first, second])] {
            let parsed = parse(&source, budget, &languages, false);
            let expected: Vec<_> = expected
                .into_iter()
                .enumerate()
                .map(|(blocks, offset)| SectionEnd { blocks, offset })
                .collect();
            assert_eq!(parsed.prose_breaks, expected);
            assert_eq!(parsed.blocks.len(), 2);
        }
    }

    #[test]
    fn adjacent_prose_cuts_can_share_the_same_block_rank() {
        let p = "a".repeat(PROSE_SECTION_BYTES);
        let code = "~~~rust\nx\n~~~\n\n";
        let source = format!("{p}\n\n{p}\n\nnext\n\n{code}{code}{p}\n\ntail");
        let parsed = parse(&source, 128, &RenderLanguages::new(&[]), false);
        let ranks: Vec<_> = parsed.prose_breaks.iter().map(|cut| cut.blocks).collect();
        assert_eq!(ranks, [0, 0, 2]);
    }

    #[test]
    fn nested_definitions_follow_the_last_committed_cut_not_the_last_block() {
        let policy = RenderLanguages::new(&["mermaid"]);
        for eol in ["\n", "\r", "\r\n"] {
            let first = "> [a]: /α\n\n~~~mermaid\nA-->B\n~~~".replace('\n', eol);
            let text = "Next\n\n[c]: /γ\n\n~~~rust\nx\n~~~".replace('\n', eol);
            let prose = format!("\n\n> [b]: /β\n\n{}\n\n", "x".repeat(1536)).replace('\n', eol);
            let paragraph = first.clone() + &prose;
            let source = paragraph.clone() + &text;
            for (budget, end, retained) in [
                (0, first.len(), "[a]: </α>\n"),
                (1, paragraph.len(), "[a]: </α>\n[b]: </β>\n"),
            ] {
                let parsed = parse(&source, budget, &policy, false);
                assert_eq!(parsed.definitions, "[a]: </α>\n[b]: </β>\n[c]: </γ>\n");
                assert_eq!(parsed.retained_end, end);
                assert_eq!(parsed.retained_definitions, retained.len());
            }
            let extended = source.clone() + eol;
            let finalised = parse(&extended, 1, &policy, false);
            assert_eq!(finalised.retained_end, source.len());
            assert_eq!(finalised.retained_definitions, finalised.definitions.len());
        }
    }

    #[test]
    fn retains_indented_code_both_fence_markers_math_and_nested_definitions() {
        let languages = ["mermaid", "latex"];
        for eol in ["\n", "\r", "\r\n"] {
            for indent in ["    ", "\t", "  \t"] {
                let input = format!("before{eol}{eol}{indent}indented");
                let result = parse(&input, 1, &RenderLanguages::new(&languages), false);
                assert_eq!(result.blocks.len(), 1, "{input:?}");
                assert_eq!(
                    result.blocks[0].body,
                    Body::Code(std::borrow::Cow::Owned("indented".into()))
                );
            }
            for (open, close, language) in [
                ("```mermaid", "```", "mermaid"),
                ("~~~mermaid", "~~~", "mermaid"),
                ("$$", "$$", "latex"),
            ] {
                let input = format!("   {open}{eol}α{eol}{close}{eol}");
                let result = parse(&input, 1, &RenderLanguages::new(&languages), false);
                assert_eq!(result.blocks.len(), 1);
                assert_eq!(result.blocks[0].language, language);
                assert!(matches!(result.blocks[0].body, Body::Child(_)));
            }
            let input = format!("> [late{eol}> label]: https://example.org/x");
            assert_eq!(
                parse(&input, 1, &RenderLanguages::new(&languages), false)
                    .definitions
                    .lines()
                    .count(),
                1
            );
        }
    }
}

#[cfg(test)]
mod unsplit_prose_tests {
    use super::*;

    #[test]
    fn long_unsplit_prose_still_routes_late_definitions_and_blocks() {
        let policy = RenderLanguages::new(&["latex", "mermaid"]);
        for eol in ["\n", "\r", "\r\n"] {
            let text = format!("{}[^ref]{eol}{eol}Следующий абзац.", "Текст ".repeat(160));
            let split = parse(&text, 1, &policy, false);
            let unsplit = parse(&text, 0, &policy, false);
            assert!(!split.prose_breaks.is_empty());
            assert!(unsplit.prose_breaks.is_empty());
            assert!(unsplit.blocks.is_empty() && unsplit.definitions.is_empty());
            let with_routes =
                format!("{text}{eol}{eol}[link]: /example{eol}{eol}~~~mermaid{eol}A-->B{eol}~~~");
            let routed = parse(&with_routes, 0, &policy, false);
            assert_eq!(routed.definitions, "[link]: </example>\n");
            assert_eq!(routed.retained_definitions, 0);
            assert_eq!(routed.blocks.len(), 1);
            assert!(matches!(routed.blocks[0].body, Body::Child(_)));
            assert!(routed.prose_breaks.is_empty());
        }
    }
}
