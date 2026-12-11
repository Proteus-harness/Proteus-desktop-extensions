// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (replace only completed top-level registered fences).
//! Exact source offsets and stable ordinal identity of root code/math blocks.
use super::RenderLanguages;
use std::ops::Range;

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
    ParserCode(String),
    ClosedCode(&'a str),
    Child(&'a str),
}

#[derive(Default)]
pub(super) struct Parsed<'a> {
    pub blocks: Vec<Fence<'a>>,
    pub definitions: Vec<super::references::Definition>,
    pub prose_breaks: Vec<usize>,
    pub prose_at_start: bool,
}

pub(super) const PROSE_SECTION_BYTES: usize = 1536;

pub(super) fn parse<'a>(
    text: &'a str,
    split_prose: bool,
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
        && !(split_prose && text.len() >= PROSE_SECTION_BYTES && has_blank_line(text))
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
    let definitions = if has_definition_marker {
        super::references::collect(&root)
    } else {
        Vec::new()
    };
    let markdown::mdast::Node::Root(root) = root else {
        return Parsed::default();
    };
    let prose_at_start = check_prose_start
        && root
            .children
            .first()
            .filter(|node| is_prose(node))
            .and_then(markdown::mdast::Node::position)
            .is_some_and(|position| !text[..position.start.offset].contains(['\r', '\n']));
    let prose_breaks = if split_prose && text.len() >= PROSE_SECTION_BYTES {
        root.children
            .windows(2)
            .filter_map(|nodes| prose_break(text, &nodes[0], &nodes[1]))
            .collect()
    } else {
        Vec::new()
    };
    let blocks = root
        .children
        .into_iter()
        .filter_map(|node| match node {
            markdown::mdast::Node::Code(code) => Some((
                code.position,
                Some(code.lang.unwrap_or_default()),
                code.value,
            )),
            markdown::mdast::Node::Math(math) => Some((math.position, None, math.value)),
            _ => None,
        })
        .enumerate()
        .filter_map(|(ordinal, (position, code_language, value))| {
            let position = position?;
            let range = position.start.offset..position.end.offset;
            let raw = text.get(range.clone())?;
            let closed = closed_source(raw).map(|source| &raw[source]);
            let (language, body) = if let Some(mut language) = code_language {
                language.make_ascii_lowercase();
                let body = match closed {
                    Some(source) if languages.can_embed(&language) => Body::Child(source),
                    Some(source) => Body::ClosedCode(source),
                    None => Body::ParserCode(value),
                };
                (language, body)
            } else {
                // The parser accepts EOF as a math terminator. Leave an
                // unfinished formula in prose, including its opening delimiter.
                let source = closed?;
                match languages.math {
                    Some(language) => (language.to_owned(), Body::Child(source)),
                    None => ("latex".to_owned(), Body::ClosedCode(source)),
                }
            };
            Some(Fence {
                ordinal,
                range,
                language,
                body,
            })
        })
        .collect();
    Parsed {
        blocks,
        definitions,
        prose_breaks,
        prose_at_start,
    }
}

fn has_blank_line(text: &str) -> bool {
    text.match_indices(['\n', '\r']).any(|(offset, ending)| {
        let rest = &text[offset + 1..];
        let rest = if ending == "\r" {
            rest.strip_prefix('\n').unwrap_or(rest)
        } else {
            rest
        };
        rest.trim_start_matches([' ', '\t'])
            .starts_with(['\n', '\r'])
    })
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
    let line = text[..start].rfind(['\r', '\n'])? + 1;
    let between = text.get(end..line)?.trim_start_matches([' ', '\t']);
    let after_line = between
        .strip_prefix("\r\n")
        .or_else(|| between.strip_prefix(['\r', '\n']))?;
    // Keep the entire blank line in the verified prefix: a later edit at
    // the beginning of the next block cannot extend the previous paragraph.
    (after_line.trim().is_empty() && after_line.contains(['\r', '\n'])).then_some(line)
}

fn is_prose(node: &markdown::mdast::Node) -> bool {
    matches!(
        node,
        markdown::mdast::Node::Paragraph(_) | markdown::mdast::Node::Heading(_)
    )
}

fn closed_source(raw: &str) -> Option<Range<usize>> {
    let first_break = raw.find(['\r', '\n'])?;
    let first_end = first_break
        + if raw[first_break..].starts_with("\r\n") {
            2
        } else {
            1
        };
    let opening = raw[..first_end].trim_start_matches(' ');
    let marker = opening.as_bytes().first().copied()?;
    if !matches!(marker, b'`' | b'~' | b'$') {
        return None;
    }
    let length = opening.bytes().take_while(|byte| *byte == marker).count();
    if length < if marker == b'$' { 2 } else { 3 } {
        return None;
    }
    let end = raw.trim_end_matches(['\r', '\n']);
    let closing_start = end.rfind(['\r', '\n'])? + 1;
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
                for split in [false, true] {
                    let actual = parse(&text, split, &languages, true);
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
                true,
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
                    let doc = parse(&input, true, &policy, false);
                    if marker == "$$" {
                        assert!(doc.blocks.is_empty(), "{input:?}");
                    } else {
                        let [block] = doc.blocks.as_slice() else {
                            panic!("{input:?}")
                        };
                        assert!(
                            matches!(&block.body, Body::ParserCode(code) if code.ends_with(&closing)),
                            "{input:?}"
                        );
                    }
                }
                let valid = format!("{open}{eol}x{eol}   {marker} \t");
                let doc = parse(&valid, true, &policy, false);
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
        let split = parse(&long, true, &policy, false);
        let whole = parse(&long, false, &policy, false);
        assert!(!split.prose_breaks.is_empty());
        assert!(whole.prose_breaks.is_empty());
        assert_eq!(whole.blocks, split.blocks);
        assert_eq!(whole.definitions[0].source, split.definitions[0].source);

        let short = "первый\n\nвторой\n\n~~~mermaid\nA-->B\n~~~";
        let parsed = parse(short, true, &policy, false);
        assert!(parsed.prose_breaks.is_empty());
        assert_eq!(parsed.blocks.len(), 1);
    }

    #[test]
    fn retains_indented_code_both_fence_markers_math_and_nested_definitions() {
        let languages = ["mermaid", "latex"];
        for eol in ["\n", "\r", "\r\n"] {
            for indent in ["    ", "\t", "  \t"] {
                let input = format!("before{eol}{eol}{indent}indented");
                let result = parse(&input, true, &RenderLanguages::new(&languages), false);
                assert_eq!(result.blocks.len(), 1, "{input:?}");
                assert_eq!(result.blocks[0].body, Body::ParserCode("indented".into()));
            }
            for (open, close, language) in [
                ("```mermaid", "```", "mermaid"),
                ("~~~mermaid", "~~~", "mermaid"),
                ("$$", "$$", "latex"),
            ] {
                let input = format!("   {open}{eol}α{eol}{close}{eol}");
                let result = parse(&input, true, &RenderLanguages::new(&languages), false);
                assert_eq!(result.blocks.len(), 1);
                assert_eq!(result.blocks[0].language, language);
                assert!(matches!(result.blocks[0].body, Body::Child(_)));
            }
            let input = format!("> [late{eol}> label]: https://example.org/x");
            assert_eq!(
                parse(&input, true, &RenderLanguages::new(&languages), false)
                    .definitions
                    .len(),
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
            let split = parse(&text, true, &policy, false);
            let unsplit = parse(&text, false, &policy, false);
            assert!(!split.prose_breaks.is_empty());
            assert!(unsplit.prose_breaks.is_empty());
            assert!(unsplit.blocks.is_empty() && unsplit.definitions.is_empty());
            let with_routes =
                format!("{text}{eol}{eol}[link]: /example{eol}{eol}~~~mermaid{eol}A-->B{eol}~~~");
            let routed = parse(&with_routes, false, &policy, false);
            assert_eq!(routed.definitions.len(), 1);
            assert_eq!(routed.blocks.len(), 1);
            assert!(matches!(routed.blocks[0].body, Body::Child(_)));
            assert!(routed.prose_breaks.is_empty());
        }
    }
}
