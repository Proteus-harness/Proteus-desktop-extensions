//! Markdown-rs identifies spans; only the generic inline-content contract is
//! emitted here. No TeX parsing or unsafe HTML mode is involved.
use anyhow::anyhow;
use markdown::mdast::Node;
use proteus_extension::{Result, Value, json, ui, ui::Node as _};
use std::{borrow::Cow, collections::HashSet, fmt::Write as _, ops::Range};

const MAX_INLINES: usize = 256;
const MAX_SOURCE: usize = 32 * 1024;

struct Math<'source> {
    range: Range<usize>,
    source: &'source str,
}

pub(super) fn render(id: &str, source: &str, language: Option<&str>) -> Result<Value> {
    let mut maths = Vec::new();
    if language.is_some()
        && let Some(guarded) = guarded_source(source)?
    {
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_text = true;
        let root = markdown::to_mdast(&guarded, &options).map_err(|error| anyhow!("{error}"))?;
        collect(&root, source, &mut maths);
    }
    if maths.is_empty() {
        return Ok(ui::rich_text(id, compile(source)?));
    }
    // Plain tokens are introduced only at parser-approved text positions. They
    // cannot collide with authored text, cannot become attributes (image alt
    // trees are excluded), and retain punctuation at the original boundaries.
    // The GFM compiler continues to suppress all authored raw HTML.
    let prefix = token_prefix(source);
    let mut rewritten = String::with_capacity(source.len());
    let mut end = 0;
    for (index, math) in maths.iter().enumerate() {
        rewritten.push_str(&source[end..math.range.start]);
        write!(&mut rewritten, "{prefix}{index}:").expect("writing to a String");
        end = math.range.end;
    }
    rewritten.push_str(&source[end..]);
    let html = compile(&rewritten)?.into_boxed_str();
    // Expansion can grow the final HTML back to the original source size
    // or larger. It only needs the compiled HTML and the original slices.
    drop(rewritten);
    // HTML order may differ from source order (GFM footnotes). Unreferenced
    // footnote definitions emit nothing. Scan once and retain only visible
    // slots instead of assuming all parser nodes survive in source order.
    let mut output = String::new();
    let mut cursor = 0;
    let mut inlines = Vec::new();
    for (start, _) in html.match_indices(&prefix) {
        let index_start = start + prefix.len();
        let Some(length) = html[index_start..].find(':') else {
            continue;
        };
        let Ok(index) = html[index_start..index_start + length].parse::<usize>() else {
            continue;
        };
        let Some(math) = maths.get(index) else {
            continue;
        };
        // Unreferenced footnotes may yield no slots at all. In that case keep
        // the compiled HTML and the empty wire array without a slot buffer.
        if cursor == 0 {
            output.reserve_exact(html.len());
            inlines = vec![Value::Null; maths.len()];
        }
        let inline = &mut inlines[index];
        if inline.is_null() {
            let slot = format!("inline-{index}");
            *inline = json!({"id":slot,"language":language.unwrap(),"source":math.source});
        }
        output.push_str(&html[cursor..start]);
        // Write into the final HTML rather than retaining a separate escaped
        // string for every formula, including ones hidden by footnotes.
        push_inline_fallback(
            &mut output,
            inline["id"].as_str().unwrap(),
            &source[math.range.clone()],
        );
        cursor = index_start + length + 1;
    }
    let html = if cursor != 0 {
        output.push_str(&html[cursor..]);
        drop(html);
        output
    } else {
        html.into_string()
    };
    // IDs were assigned in source order even when HTML emitted them out of order.
    inlines.retain(|inline| !inline.is_null());
    Ok(ui::rich_text(id, html).with("inlines", Value::Array(inlines)))
}

// Markdown-rs permits whitespace next to math delimiters. Rejecting its first
// "$100 then $" node afterwards loses the following "$x$" opener. Protect
// nonmatching delimiters before that parse, with byte-for-byte offsets intact.
// The ordinary GFM tree supplies text positions: code, image attributes, HTML,
// link destinations and escaped dollars cannot open a native inline slot.
fn guarded_source(source: &str) -> Result<Option<Cow<'_, str>>> {
    // Escaped/currency-only input needs no buffer. The common single complete
    // formula also needs no context tree: its delimiters bound the whole input.
    let mut delimiters = source.match_indices('$').filter(|&(offset, _)| {
        let backslashes = source.as_bytes()[..offset]
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count();
        backslashes % 2 == 0
    });
    if delimiters.nth(1).is_none() {
        return Ok(None);
    }
    if let Some(body) = source.strip_prefix('$').and_then(|s| s.strip_suffix('$')) {
        if !body.is_empty()
            && !body.starts_with(char::is_whitespace)
            && !body.ends_with(char::is_whitespace)
            && !body.contains(['$', '\r', '\n'])
        {
            return Ok(Some(Cow::Borrowed(source)));
        }
    }
    let root = markdown::to_mdast(source, &markdown::ParseOptions::gfm())
        .map_err(|error| anyhow!("{error}"))?;
    let mut pairs = Vec::new();
    let mut opener = None;
    collect_text_dollars(&root, source, &mut |offset, can_open, can_close| {
        if let Some(start) = opener.take() {
            if can_close && !source[start + 1..offset].contains(['\r', '\n']) {
                pairs.push(start);
                pairs.push(offset);
                return;
            }
        }
        // A fresh opener after whitespace supersedes a currency opener. The
        // actual math syntax, nesting and final spans still belong to mdast.
        opener = can_open.then_some(offset);
    });
    drop(root);
    let bytes = source.as_bytes();
    if pairs.is_empty() {
        return Ok(None);
    }
    let mut rewritten = None;
    let mut accepted = pairs.into_iter().peekable();
    for (offset, byte) in bytes.iter().enumerate() {
        if *byte != b'$' {
            continue;
        }
        if accepted.peek() == Some(&offset) {
            accepted.next();
        } else {
            // '%' has the same ASCII punctuation class, no Markdown construct
            // of its own, and the same UTF-8 length. It is never user output.
            rewritten.get_or_insert_with(|| bytes.to_vec())[offset] = b'%';
        }
    }
    Ok(Some(match rewritten {
        Some(bytes) => {
            Cow::Owned(String::from_utf8(bytes).expect("ASCII substitutions keep UTF-8"))
        }
        None => Cow::Borrowed(source),
    }))
}

fn collect_text_dollars(node: &Node, source: &str, emit: &mut impl FnMut(usize, bool, bool)) {
    if matches!(node, Node::Image(_) | Node::ImageReference(_)) {
        return;
    }
    if let Node::Text(text) = node {
        if let Some(position) = &text.position {
            let start = position.start.offset;
            let raw = &source[start..position.end.offset];
            // Long literal spans need no byte-by-byte escape bookkeeping.
            // Keep the original text for lookbehind/lookahead at both bounds.
            let mut dollars = raw.match_indices('$');
            let Some((first, _)) = dollars.next() else {
                return;
            };
            let last = dollars.next_back().map_or(first, |(offset, _)| offset);
            let from = raw[..first].trim_end_matches('\\').len();
            let mut backslashes = 0;
            for offset in from..=last {
                let byte = raw.as_bytes()[offset];
                if byte == b'$' && backslashes % 2 == 0 {
                    let before = raw[..offset].chars().next_back();
                    let after = raw[offset + 1..].chars().next();
                    let single = before != Some('$') && after != Some('$');
                    emit(
                        start + offset,
                        single && after.is_some_and(|c| !c.is_whitespace()),
                        single
                            && before.is_some_and(|c| !c.is_whitespace())
                            && !after.is_some_and(|c| c.is_ascii_digit()),
                    );
                }
                backslashes = if byte == b'\\' { backslashes + 1 } else { 0 };
            }
        }
        return;
    }
    if let Some(children) = node.children() {
        for child in children {
            collect_text_dollars(child, source, emit);
        }
    }
}

fn token_prefix(source: &str) -> String {
    const MARKER: &str = ":PROTEUSINLINE";
    // Collect authored numeric namespaces in one source scan. Appending X's
    // until a prefix disappears would be quadratic for a long authored X run,
    // and could multiply that run into every generated inline placeholder.
    let occupied = source
        .match_indices(MARKER)
        .filter_map(|(offset, _)| {
            let tail = &source[offset + MARKER.len()..];
            let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
            (tail.as_bytes().get(digits) == Some(&b'X'))
                .then(|| tail[..digits].parse::<usize>().ok())
                .flatten()
        })
        .collect::<HashSet<_>>();
    let nonce = (0..).find(|nonce| !occupied.contains(nonce)).unwrap();
    format!("{MARKER}{nonce}X")
}

fn compile(source: &str) -> Result<String> {
    markdown::to_html_with_options(source, &markdown::Options::gfm())
        .map_err(|error| anyhow!("{error}"))
}

fn collect<'source>(node: &Node, source: &'source str, maths: &mut Vec<Math<'source>>) {
    // Alt text is an attribute, not a native text run. Code has no children.
    if matches!(node, Node::Image(_) | Node::ImageReference(_)) {
        return;
    }
    if let Node::InlineMath(math) = node {
        if maths.len() >= MAX_INLINES || math.value.len() > MAX_SOURCE {
            return;
        }
        if let Some(position) = &math.position {
            let range = position.start.offset..position.end.offset;
            if let Some(raw) = source.get(range.clone()) {
                // Single-dollar inline syntax only; display blocks are routed
                // separately. Trim guards avoid swallowing "$100 and $20".
                let body = raw.strip_prefix('$').and_then(|s| s.strip_suffix('$'));
                if let Some(body) = body.filter(|body| {
                    !body.is_empty()
                        && body.len() <= MAX_SOURCE
                        && !body.starts_with('$')
                        && !body.ends_with('$')
                        && !body.starts_with(char::is_whitespace)
                        && !body.ends_with(char::is_whitespace)
                        && !body.contains(['\r', '\n'])
                        && !source[range.end..].starts_with(|c: char| c.is_ascii_digit())
                }) {
                    maths.push(Math {
                        range,
                        source: body,
                    });
                }
            }
        }
        return;
    }
    if let Some(children) = node.children() {
        for child in children {
            collect(child, source, maths);
            if maths.len() >= MAX_INLINES {
                break;
            }
        }
    }
}

fn push_inline_fallback(html: &mut String, slot: &str, source: &str) {
    const OPEN: &str = "<span data-content=\"";
    const BODY: &str = "\">";
    const CLOSE: &str = "</span>";
    html.push_str(OPEN);
    html.push_str(slot);
    html.push_str(BODY);
    // Only ASCII text-node specials match, so the untouched slices remain UTF-8.
    let mut end = 0;
    for (offset, matched) in source.match_indices(['&', '<', '>']) {
        html.push_str(&source[end..offset]);
        html.push_str(match matched {
            "&" => "&amp;",
            "<" => "&lt;",
            ">" => "&gt;",
            _ => unreachable!("matched one of the three escape characters"),
        });
        end = offset + matched.len();
    }
    html.push_str(&source[end..]);
    html.push_str(CLOSE);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn math(source: &str) -> Value {
        render("prose-0", source, Some("latex")).unwrap()
    }

    #[test]
    fn inline_fallback_escapes_only_the_three_text_specials_once() {
        let inline_fallback = |slot, source| {
            let mut html = String::new();
            push_inline_fallback(&mut html, slot, source);
            html
        };
        let source = r#"<&amp;λ𐐷 combining:é "quotes" 'ellipsis' \ $x$>>"#;
        let expected = r#"<span data-content="inline-12">&lt;&amp;amp;λ𐐷 combining:é "quotes" 'ellipsis' \ $x$&gt;&gt;</span>"#;
        assert_eq!(inline_fallback("inline-12", source), expected);
        assert_eq!(
            inline_fallback("inline-0", ""),
            r#"<span data-content="inline-0"></span>"#
        );
    }

    #[test]
    fn math_inside_emphasis_lists_tables_and_unicode_preserves_surrounding_markup() {
        let root = math(
            "Энергия **$E=mc^2$** и *$α+β$*.\n\n- $x_1$\n\n| А | Б |\n|---|---|\n| $\\frac{1}{2}$ | текст |\n",
        );
        let html = root["html"].as_str().unwrap();
        assert!(
            html.contains("<strong><span data-content=\"inline-0\">$E=mc^2$</span></strong>"),
            "{html}"
        );
        assert!(
            html.contains("<em><span data-content=\"inline-1\">$α+β$</span></em>"),
            "{html}"
        );
        assert!(html.contains("<table>"));
        assert_eq!(root["inlines"].as_array().unwrap().len(), 4);
        assert_eq!(root["inlines"][3]["source"], r"\frac{1}{2}");
    }

    #[test]
    fn code_escapes_currency_unclosed_and_image_alt_are_literal() {
        for source in [
            "`$x$`",
            "```md\n$x$\n```",
            r"\$x\$",
            "$x",
            "$ x$",
            "$x $",
            "$100 and $20",
            "$1$20",
            "![image $x$](https://example.com/a.png)",
        ] {
            let root = math(source);
            assert!(root.get("inlines").is_none(), "{source}: {root}");
            assert!(!root["html"].as_str().unwrap().contains("data-content"));
        }
    }

    #[test]
    fn currency_openers_never_consume_later_formulas() {
        for (source, expected) in [
            ("Price $100 and formula $x$.", vec!["x"]),
            ("Price $100 then $x$ and $y$.", vec!["x", "y"]),
            ("Price $100, `$literal$`, then $x$.", vec!["x"]),
            (r"Price $100, \$escaped\$, then $x$.", vec!["x"]),
            ("Цена $100 и **$x$**, ещё *$y$*.", vec!["x", "y"]),
            ("Values $1$ and $100$; price $20.", vec!["1", "100"]),
        ] {
            let root = math(source);
            let actual = root["inlines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|slot| slot["source"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "{source}: {root}");
            assert!(root["html"].as_str().unwrap().contains("$100"));
            assert!(!root["html"].as_str().unwrap().contains("%100"));
        }
    }

    #[test]
    fn delimiter_guard_fast_paths_keep_source_borrowed_or_skip_math() {
        for source in ["", "No math", "$100", r"\$x\$"] {
            assert!(guarded_source(source).unwrap().is_none(), "{source}");
        }
        assert!(matches!(
            guarded_source("$x$").unwrap(),
            Some(Cow::Borrowed("$x$"))
        ));
    }

    #[test]
    fn disabled_provider_and_tex_registration_keep_generic_policy() {
        let fallback = render("a", "Энергия $E=mc^2$", None).unwrap();
        assert_eq!(fallback["html"], "<p>Энергия $E=mc^2$</p>");
        assert!(fallback.get("inlines").is_none());
        let tex = render("a", "$x$", Some("tex")).unwrap();
        assert_eq!(tex["inlines"][0]["language"], "tex");
    }

    #[test]
    fn authored_html_stays_disabled_and_fallback_is_escaped() {
        let root = math(
            "<script>alert(1)</script>\n\n$x<y & z$\n\n<span data-content=\"inline-0\">forged</span>",
        );
        let html = root["html"].as_str().unwrap();
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("$x&lt;y &amp; z$"), "{html}");
        assert_eq!(html.matches("<span data-content=").count(), 1, "{html}");
    }

    #[test]
    fn slots_are_bounded_local_and_collision_free() {
        let source = format!(":PROTEUSINLINE0X0: {}", "$x$ ".repeat(258));
        let root = math(&source);
        assert_eq!(root["inlines"].as_array().unwrap().len(), 256);
        assert!(
            root["html"]
                .as_str()
                .unwrap()
                .contains(":PROTEUSINLINE0X0:")
        );
        assert_eq!(
            root["html"]
                .as_str()
                .unwrap()
                .matches("data-content=")
                .count(),
            256
        );
        assert!(root["html"].as_str().unwrap().ends_with("$x$ $x$</p>"));
    }

    #[test]
    fn reordered_and_unreferenced_footnotes_never_break_visible_slots() {
        let root =
            math("[^n]: Footnote $y$\n\n[^unused]: Hidden $z$\n\nBody $x$ and footnote[^n].");
        let html = root["html"].as_str().unwrap();
        assert!(!html.contains("PROTEUSINLINE"), "{html}");
        assert_eq!(root["inlines"].as_array().unwrap().len(), 2, "{root}");
        assert!(html.contains("$x$"));
        assert!(html.contains("$y$"));
        assert!(!html.contains("$z$"));
    }

    #[test]
    fn only_unreferenced_math_keeps_compiled_html_without_visible_slots() {
        let root = math("[^unused]: Hidden $z$\n\nBody paragraph.");
        let html = root["html"].as_str().unwrap();
        assert!(html.contains("<p>Body paragraph.</p>"), "{html}");
        assert!(!html.contains("PROTEUSINLINE"), "{html}");
        assert!(!html.contains("$z$"), "{html}");
        assert!(root["inlines"].as_array().unwrap().is_empty(), "{root}");
    }

    #[test]
    fn unused_footnotes_do_not_leave_an_allocated_empty_slot_array() {
        let mut source = String::new();
        for index in 0..64 {
            writeln!(&mut source, "[^note-{index}]: Hidden $z$\n").unwrap();
        }
        source.push_str("Body paragraph.");
        let hidden = math(&source);
        assert_eq!(hidden["html"], "<p>Body paragraph.</p>");
        assert_eq!(hidden["inlines"].as_array().unwrap().capacity(), 0);

        source.push_str("[^note-63]");
        let revealed = math(&source);
        let slots = revealed["inlines"].as_array().unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0]["id"], "inline-63");
        assert_eq!(slots[0]["source"], "z");
    }

    #[test]
    fn links_and_punctuation_preserve_math_as_text_content() {
        let root = math("[_$x$_](https://example.com) and ~~$y$~~.");
        let html = root["html"].as_str().unwrap();
        assert!(
            html.contains("<a href=\"https://example.com\"><em><span"),
            "{html}"
        );
        assert!(html.contains("<del><span"), "{html}");
        assert_eq!(root["inlines"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn adversarial_authored_prefix_does_not_inflate_inline_tokens() {
        let source = format!(":PROTEUSINLINE{} $x$", "X".repeat(100_000));
        let prefix = token_prefix(&source);
        assert!(prefix.len() < 32);
        assert!(!source.contains(&prefix));
    }
}

#[cfg(test)]
mod link_regressions {
    #[test]
    fn gfm_links_keep_exact_destinations_and_code_stays_literal() {
        let node = super::render("links", "https://example.com/a?q=1&b=2 and [**label**](https://example.org/path) and `https://code.example` and [file](/tmp/fixture.rs:12)", None).unwrap();
        let html = node["html"].as_str().unwrap();
        assert!(html.contains("<a href=\"https://example.com/a?q=1&amp;b=2\">"));
        assert!(html.contains("<a href=\"https://example.org/path\"><strong>label</strong></a>"));
        assert!(html.contains("<code>https://code.example</code>"));
        assert!(!html.contains("href=\"https://code.example"));
        assert!(html.contains("href=\"/tmp/fixture.rs:12\""));
    }
}
