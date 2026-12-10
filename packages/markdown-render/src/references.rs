//! Reference definitions share document scope even across native code nodes.
//! Re-emit semantic destinations safely; container prefixes and multiline
//! titles must not leak into a standalone prose segment.
use markdown::mdast::Node;

pub(super) struct Definition {
    pub end: usize,
    pub source: String,
}

pub(super) fn collect(root: &Node) -> Vec<Definition> {
    fn visit(node: &Node, definitions: &mut Vec<Definition>) {
        match node {
            Node::Definition(definition) => {
                let Some(position) = &definition.position else {
                    return;
                };
                // identifier retains Markdown escapes and entities, unlike label.
                // Its normalized whitespace/case still matches every reference.
                definitions.push(Definition {
                    end: position.end.offset,
                    source: definition_source(
                        &definition.identifier,
                        &definition.url,
                        definition.title.as_deref(),
                    ),
                });
            }
            // With GFM parsing these children are only inline content or
            // table rows and cells, never block definitions.
            Node::Paragraph(_) | Node::Heading(_) | Node::Table(_) => {}
            _ => {
                for child in node.children().into_iter().flatten() {
                    visit(child, definitions);
                }
            }
        }
    }
    let mut definitions = Vec::new();
    visit(root, &mut definitions);
    definitions
}

fn definition_source(identifier: &str, url: &str, title: Option<&str>) -> String {
    let title_bytes = title.map_or(0, |title| title.len() + 3);
    let mut source = String::with_capacity(6 + identifier.len() + url.len() + title_bytes);
    source.push('[');
    source.push_str(identifier);
    source.push_str("]: <");
    escape_into(url, &mut source);
    source.push('>');
    if let Some(title) = title {
        source.push_str(" \"");
        escape_into(title, &mut source);
        source.push('"');
    }
    source
}

fn escape_into(value: &str, result: &mut String) {
    // Non-ASCII text and these common URL characters are literal. Copy their
    // prefix in one go; leave unfamiliar punctuation to the normal escaper.
    let first = value
        .bytes()
        .position(|byte| {
            byte.is_ascii() && !byte.is_ascii_alphanumeric() && !b" /:.-?=_#~%".contains(&byte)
        })
        .unwrap_or(value.len());
    let (literal, tail) = value.split_at(first);
    result.push_str(literal);
    for character in tail.chars() {
        match character {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\\' => result.push_str("&#92;"),
            '\n' => result.push_str("&#10;"),
            '\r' => result.push_str("&#13;"),
            '\t' => result.push_str("&#9;"),
            _ => result.push(character),
        }
    }
}

#[cfg(test)]
#[test]
fn reference_escape_preserves_safe_prefix_and_escapes_the_entire_tail() {
    let mut output = String::new();
    escape_into("https://例子.рф/🧭?a=1&b=<x>\"\\\n\r\tЖ", &mut output);
    assert_eq!(
        output,
        "https://例子.рф/🧭?a=1&amp;b=&lt;x&gt;&quot;&#92;&#10;&#13;&#9;Ж"
    );
}
