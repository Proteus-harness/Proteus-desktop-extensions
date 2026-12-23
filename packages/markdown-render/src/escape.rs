//! Copy literal runs once; each destination escapes only its required bytes.

pub(super) const TEXT: u8 = 0;
pub(super) const ATTRIBUTE: u8 = 1;
pub(super) const REFERENCE: u8 = 2;

pub(super) fn push<const POLICY: u8>(source: &str, output: &mut String, ending: &str) {
    let mut start = 0;
    for (index, byte) in source.bytes().enumerate() {
        let replacement = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' if POLICY != TEXT => "&quot;",
            b'\\' if POLICY == REFERENCE => "&#92;",
            b'\n' if POLICY == REFERENCE => "&#10;",
            b'\r' if POLICY == REFERENCE => "&#13;",
            b'\t' if POLICY == REFERENCE => "&#9;",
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
        // Reserve final literal bytes and closing tag together.
        output.reserve_exact(tail.len() + ending.len());
    }
    output.push_str(tail);
    output.push_str(ending);
}

#[cfg(test)]
#[test]
fn each_destination_escapes_only_its_own_markup_with_literal_unicode() {
    let source = "Ж🧭&<>\"\\\n\r\t";
    let mut text = "prefix ".to_owned();
    let mut attribute = text.clone();
    let mut reference = text.clone();
    push::<TEXT>(source, &mut text, "</span>");
    push::<ATTRIBUTE>(source, &mut attribute, "</div>");
    push::<REFERENCE>(source, &mut reference, "");
    assert_eq!(text, "prefix Ж🧭&amp;&lt;&gt;\"\\\n\r\t</span>");
    assert_eq!(attribute, "prefix Ж🧭&amp;&lt;&gt;&quot;\\\n\r\t</div>");
    assert_eq!(
        reference,
        "prefix Ж🧭&amp;&lt;&gt;&quot;&#92;&#10;&#13;&#9;"
    );
}
