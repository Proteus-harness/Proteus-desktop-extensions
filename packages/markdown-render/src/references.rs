//! Reference definitions share document scope even across native code nodes.
//! Re-emit semantic destinations safely; container prefixes and multiline
//! titles must not leak into a standalone prose segment.
use markdown::mdast::Node;

/// Append the definitions of one root block while it is being routed.
pub(super) fn append(node: &Node, source: &str, line: &mut String) {
    match node {
        Node::Definition(definition) => {
            let Some(position) = &definition.position else {
                return;
            };
            line.push('[');
            // With markdown 1.0.0, reparsing an already normalized label can
            // remove its first remaining whitespace. A source label retains
            // the original separator, escaping and initial trim behavior.
            let original = definition
                .identifier
                .contains(' ')
                .then(|| source.get(position.start.offset..position.end.offset))
                .flatten()
                .and_then(single_line_label);
            if let Some(original) = original {
                append_label(original, line);
            } else {
                line.push_str(&definition.identifier);
            }
            line.push_str("]: <");
            escape_into(&definition.url, line);
            line.push('>');
            if let Some(title) = &definition.title {
                line.push_str(" \"");
                escape_into(title, line);
                line.push('"');
            }
            line.push('\n');
        }
        // With GFM parsing these children are only inline content or
        // table rows and cells, never block definitions.
        Node::Paragraph(_) | Node::Heading(_) | Node::Table(_) => {}
        _ => {
            for child in node.children().into_iter().flatten() {
                append(child, source, line);
            }
        }
    }
}

// Only a self-contained label can be copied without its container or line
// ending changing how the second parse recognizes the definition.
fn single_line_label(definition: &str) -> Option<&str> {
    let body = definition.strip_prefix('[')?;
    let mut escaped = false;
    for (index, byte) in body.bytes().enumerate() {
        match (escaped, byte) {
            (_, b'\r' | b'\n') => return None,
            (true, _) => escaped = false,
            (false, b'\\') => escaped = true,
            (false, b']') => {
                return (body.as_bytes().get(index + 1) == Some(&b':')).then(|| &body[..index]);
            }
            _ => (),
        }
    }
    None
}

fn append_label(label: &str, output: &mut String) {
    // Reproduce whether the first token starts at offset zero; retain one
    // whitespace character between each pair of tokens, never an entire run.
    if label.starts_with([' ', '\t']) {
        output.push(' ');
    }
    for (index, word) in label
        .split([' ', '\t'])
        .filter(|word| !word.is_empty())
        .enumerate()
    {
        if index > 0 {
            output.push(' ');
        }
        output.push_str(word);
    }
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
