//! Markdown-rs identifies spans; only the generic inline-content contract is
//! emitted here. No TeX parsing or unsafe HTML mode is involved.
use anyhow::anyhow;
use markdown::mdast::{InlineMath, Node};
use proteus_extension::{Result, Value, json, ui, ui::Node as _};
use std::{borrow::Cow, collections::HashSet, fmt::Write as _, ops::Range, sync::Arc};

const MAX_INLINES: usize = 256;
const MAX_SOURCE: usize = 32 * 1024;

struct Math {
    range: Range<usize>,
    slot: Option<Box<str>>,
}

// Recheck each revision: the next chunk can turn literal text into a link
// or add a second line that changes the entire block (e.g. a Setext heading).
// A letter rules out block openers. Allow only literal bytes, excluding HTML
// escapes, Markdown delimiters, line endings, email and protocol links.
fn literal_paragraph(source: &str) -> bool {
    if !source.starts_with(char::is_alphabetic) || source.ends_with(char::is_whitespace) {
        return false;
    }
    let bytes = source.as_bytes();
    bytes.iter().enumerate().all(|(i, &byte)| match byte {
        // GFM also links bare www. names, including mixed case.
        b'.' => i < 3 || !bytes[i - 3..i].eq_ignore_ascii_case(b"www"),
        // File paths are literal; keep protocol and double-slash names
        // on the GFM path, where the parser owns their interpretation.
        b'/' => bytes.get(i + 1) != Some(&b'/'),
        b' ' | b',' | b'!' | b'?' | b':' | b';' | b'-' | b'(' | b')' => true,
        _ => !byte.is_ascii() || byte.is_ascii_alphanumeric(),
    })
}

pub(super) fn render(id: &str, source: &str, language: Option<&str>) -> Result<Option<Arc<Value>>> {
    // Keep the source segment, but never build a widget for invisible prose.
    // An empty slots array is distinct from not enabling inline rendering.
    let visible = |html: String, slots: Option<Value>| {
        (!html.trim().is_empty()).then(|| Arc::new(ui::rich_text(id, html).maybe("inlines", slots)))
    };
    if literal_paragraph(source) {
        let mut html = String::with_capacity(source.len() + 7);
        html.push_str("<p>");
        html.push_str(source);
        html.push_str("</p>");
        return Ok(visible(html, None));
    }
    let mut maths = Vec::new();
    if language.is_some()
        && let Some(guarded) = guarded_source(source)?
    {
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_text = true;
        let root = markdown::to_mdast(&guarded, &options).map_err(|error| anyhow!("{error}"))?;
        visit_inlines(&root, &mut |node| {
            if let Node::InlineMath(math) = node
                && let Some(span) = math_span(math, source)
            {
                maths.push(span);
            }
            maths.len() < MAX_INLINES
        });
    }
    if maths.is_empty() {
        return Ok(visible(compile(source)?, None));
    }
    // Plain tokens are introduced only at parser-approved text positions. They
    // cannot collide with authored text, cannot become attributes (image alt
    // trees are excluded), and retain punctuation at the original boundaries.
    // The GFM compiler continues to suppress all authored raw HTML.
    let prefix = token_prefix(source);
    // GFM only needs short placeholders, not the formula bodies. The
    // parser gave us non-overlapping spans and at most MAX_INLINES of them.
    let rewritten_len = maths.iter().enumerate().fold(source.len(), |len, (index, math)| {
        let digits = index.max(1).ilog10() as usize + 1;
        len - math.range.len() + prefix.len() + digits + 1
    });
    let mut rewritten = String::with_capacity(rewritten_len);
    let mut end = 0;
    for (index, math) in maths.iter().enumerate() {
        rewritten.push_str(&source[end..math.range.start]);
        write!(&mut rewritten, "{prefix}{index}:").expect("writing to a String");
        end = math.range.end;
    }
    rewritten.push_str(&source[end..]);
    #[cfg(test)]
    REWRITTEN_SIZE.set((rewritten.len(), rewritten.capacity()));
    let html = compile(&rewritten)?.into_boxed_str();
    // Expansion can grow the final HTML back to the original source size
    // or larger. It only needs the compiled HTML and the original slices.
    drop(rewritten);
    // HTML order may differ from source order (GFM footnotes). Unreferenced
    // footnote definitions emit nothing. Scan once and retain only visible
    // slots instead of assuming all parser nodes survive in source order.
    let math_count = maths.len();
    let placeholders = html.match_indices(&prefix).filter_map(|(start, token)| {
        let index_start = start + token.len();
        let length = html[index_start..].find(':')?;
        let end = index_start + length + 1;
        let index = html[index_start..end - 1].parse::<usize>().ok()?;
        (index < math_count).then_some((start..end, index))
    });
    // Size only the fallbacks that actually reached the compiled HTML.
    // Unreferenced footnotes do not require any body or output allocation.
    let expanded_len = placeholders.clone().fold(html.len(), |len, (token, index)| {
        let text = &source[maths[index].range.clone()];
        len - token.len() + fallback_len(index, text)
    });
    let mut output = String::with_capacity(if expanded_len == html.len() {
        0
    } else {
        expanded_len
    });
    let mut cursor = 0;
    let mut slot_count = 0;
    for (token, index) in placeholders {
        let math = &mut maths[index];
        let slot = math.slot.get_or_insert_with(|| {
            slot_count += 1;
            format!("inline-{index}").into_boxed_str()
        });
        output.push_str(&html[cursor..token.start]);
        push_inline_fallback(&mut output, slot, &source[math.range.clone()]);
        cursor = token.end;
    }
    let html = if cursor != 0 {
        output.push_str(&html[cursor..]);
        #[cfg(test)]
        EXPANDED_SIZE.set((output.len(), output.capacity()));
        drop(html);
        output
    } else {
        html.into_string()
    };
    // The parser validated single-dollar ranges in source order. Only visible
    // slots need a wire object, regardless of the order of HTML footnotes.
    let mut inlines = Vec::with_capacity(slot_count);
    for Math { range, slot } in maths {
        if let Some(slot) = slot {
            inlines.push(
                json!({})
                    .with("id", String::from(slot))
                    .with("language", language.unwrap())
                    .with("source", &source[range.start + 1..range.end - 1]),
            );
        }
    }
    Ok(visible(html, Some(Value::Array(inlines))))
}

// Both parses must skip image alt text: attributes cannot host inline slots.
// A visitor returning false stops the entire walk at the inline limit.
fn visit_inlines(node: &Node, visit: &mut impl FnMut(&Node) -> bool) -> bool {
    match node {
        Node::Image(_) | Node::ImageReference(_) => true,
        Node::Text(_) | Node::InlineMath(_) => visit(node),
        _ => node
            .children()
            .is_none_or(|children| children.iter().all(|child| visit_inlines(child, visit))),
    }
}

// Run the same escape check on the whole input and on each parser text span.
// Only the backslashes immediately preceding a dollar affect its parity.
fn unescaped_dollars(source: &str) -> impl Iterator<Item = usize> + '_ {
    source.match_indices('$').filter_map(|(offset, _)| {
        let slashes = offset - source[..offset].trim_end_matches('\\').len();
        (slashes % 2 == 0).then_some(offset)
    })
}

// Markdown-rs permits whitespace next to math delimiters. Rejecting its first
// "$100 then $" node afterwards loses the following "$x$" opener. Protect
// nonmatching delimiters before that parse, with byte-for-byte offsets intact.
// The ordinary GFM tree supplies text positions: code, image attributes, HTML,
// link destinations and escaped dollars cannot open a native inline slot.
fn guarded_source(source: &str) -> Result<Option<Cow<'_, str>>> {
    // Escaped/currency-only input needs no buffer. The common single complete
    // formula also needs no context tree: its delimiters bound the whole input.
    let mut dollars = unescaped_dollars(source);
    let Some((open, close)) = dollars.next().zip(dollars.next()) else {
        return Ok(None);
    };
    if inline_body(source).is_some_and(|body| !body.contains(['$', '\r', '\n']))
        || plain_formula_paragraph(source, open, close)
    {
        return Ok(Some(Cow::Borrowed(source)));
    }
    #[cfg(test)]
    GUARDED_GFM_PARSE_COUNT.set(GUARDED_GFM_PARSE_COUNT.get() + 1);
    let root = markdown::to_mdast(source, &markdown::ParseOptions::gfm())
        .map_err(|error| anyhow!("{error}"))?;
    // An all-formula prefix needs no offsets. Keep accepted delimiters only
    // from the first gap with a literal dollar, in source order.
    let mut cursor = 0;
    let mut accepted = Vec::new();
    let mut opener = None;
    visit_inlines(&root, &mut |node| {
        if let Node::Text(text) = node
            && let Some(pos) = &text.position
        {
            let raw = &source[pos.start.offset..pos.end.offset];
            for index in unescaped_dollars(raw) {
                let offset = pos.start.offset + index;
                let before = raw[..index].chars().next_back();
                let after = raw[index + 1..].chars().next();
                let single = before != Some('$') && after != Some('$');
                if let Some(start) = opener.take()
                    && single
                    && before.is_some_and(|c| !c.is_whitespace())
                    && !after.is_some_and(|c| c.is_ascii_digit())
                    && !source[start + 1..offset].contains(['\r', '\n'])
                {
                    for delimiter in [start, offset] {
                        if accepted.is_empty() && !source[cursor..delimiter].contains('$') {
                            cursor = delimiter + 1;
                        } else {
                            accepted.push(delimiter);
                        }
                    }
                } else if single && after.is_some_and(|c| !c.is_whitespace()) {
                    // A fresh opener after whitespace supersedes a currency opener.
                    opener = Some(offset);
                }
            }
        }
        true
    });
    drop(root);
    if cursor == 0 && accepted.is_empty() {
        return Ok(None);
    }
    // Delay the copy until the GFM tree is gone. '%' preserves the byte
    // offset and ASCII punctuation class; it is never user output.
    let mut guarded = Cow::Borrowed(source);
    let mut accepted = accepted.into_iter().peekable();
    for (index, _) in source[cursor..].match_indices('$') {
        let at = cursor + index;
        if accepted.next_if_eq(&at).is_none() {
            guarded.to_mut().replace_range(at..at + 1, "%");
        }
    }
    Ok(Some(guarded))
}

// A single formula embedded in one plain paragraph needs no preliminary
// GFM tree: the same two delimiters necessarily live in a text node.
// Keep this deliberately narrow; links, escape sequences, any other
// dollar, punctuation with Markdown semantics and additional lines use
// the original parser. The subsequent math parse still owns the spans.
fn plain_formula_paragraph(source: &str, open: usize, close: usize) -> bool {
    source.starts_with(char::is_alphabetic)
        && inline_body(&source[open..=close]).is_some()
        && !source
            .as_bytes()
            .get(close + 1)
            .is_some_and(u8::is_ascii_digit)
        && source.char_indices().all(|(offset, ch)| match ch {
            '$' => offset == open || offset == close,
            ' ' | ',' | '!' | '?' | ':' | ';' | '(' | ')' | '-' | '+' | '^' | '=' => true,
            ch => ch.is_alphanumeric(),
        })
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

#[cfg(test)]
thread_local! {
    static INLINE_COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn compile(source: &str) -> Result<String> {
    #[cfg(test)]
    INLINE_COMPILES.set(INLINE_COMPILES.get() + 1);
    markdown::to_html_with_options(source, &markdown::Options::gfm())
        .map_err(|error| anyhow!("{error}"))
}

// The borrowed fast path and parser spans agree on what can border a formula.
// Interior dollar policy still depends on whether parsing established the span.
fn inline_body(source: &str) -> Option<&str> {
    let body = source.strip_prefix('$')?.strip_suffix('$')?;
    let edge = |c: char| c != '$' && !c.is_whitespace();
    (body.starts_with(edge) && body.ends_with(edge)).then_some(body)
}

fn math_span(math: &InlineMath, source: &str) -> Option<Math> {
    let position = math.position.as_ref()?;
    let range = position.start.offset..position.end.offset;
    // Single-dollar inline syntax only; display blocks are routed separately.
    // Trim guards avoid swallowing "$100 and $20".
    let body = inline_body(source.get(range.clone())?)?;
    if math.value.len() > MAX_SOURCE
        || body.len() > MAX_SOURCE
        || body.contains(['\r', '\n'])
        || source[range.end..].starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    Some(Math { range, slot: None })
}

const FALLBACK_OPEN: &str = "<span data-content=\"";
const FALLBACK_BODY: &str = "\">";
const FALLBACK_CLOSE: &str = "</span>";

fn fallback_len(index: usize, source: &str) -> usize {
    let slot_len = "inline-".len() + index.max(1).ilog10() as usize + 1;
    // TEXT escaping expands only these ASCII bytes, independent of UTF-8.
    let extra = source.bytes().map(|byte| match byte {
        b'&' => 4,
        b'<' | b'>' => 3,
        _ => 0,
    }).sum::<usize>();
    FALLBACK_OPEN.len() + slot_len + FALLBACK_BODY.len() + source.len() + extra + FALLBACK_CLOSE.len()
}

fn push_inline_fallback(html: &mut String, slot: &str, source: &str) {
    html.push_str(FALLBACK_OPEN);
    html.push_str(slot);
    html.push_str(FALLBACK_BODY);
    super::escape::push::<{ super::escape::TEXT }>(source, html, "");
    html.push_str(FALLBACK_CLOSE);
}

#[cfg(test)]
thread_local! {
    static EXPANDED_SIZE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    fn math(source: &str) -> Arc<Value> {
        render("prose-0", source, Some("latex")).unwrap().unwrap()
    }

    #[test]
    fn long_formulas_do_not_reserve_their_source_size_for_gfm_placeholders() {
        let expression = format!("{}x", "x+".repeat(8191));
        let source = format!("Given ${expression}$ then ").repeat(64);
        let widget = math(&source);
        let slots = widget["inlines"].as_array().unwrap();
        assert_eq!(slots.len(), 64);
        assert!(slots.iter().all(|slot| slot["source"] == expression));
        assert!(widget["html"].as_str().unwrap().contains(r#"data-content="inline-63""#));
        let (len, capacity) = REWRITTEN_SIZE.get();
        assert!(source.len() > 1024 * 1024 && len < 4096);
        assert_eq!(capacity, len, "GFM placeholder buffer reserved {capacity} bytes for {len}");
    }

    #[test]
    fn visible_inline_fallbacks_do_not_keep_geometric_html_slack() {
        let expression = "x + α < β & x > γ + ".repeat(640) + "ζ";
        let source = format!("Given ${expression}$ then ").repeat(53);
        let widget = math(&source);
        let slots = widget["inlines"].as_array().unwrap();
        assert_eq!(slots.len(), 53);
        assert!(slots.iter().all(|slot| slot["source"] == expression));
        let html = widget["html"].as_str().unwrap();
        assert!(html.contains("x + α &lt; β &amp; x &gt; γ"));
        assert_eq!(html.matches("data-content=").count(), 53);
        let (len, capacity) = EXPANDED_SIZE.get();
        assert_eq!(len, html.len());
        assert!(len > 1024 * 1024);
        eprintln!("inline fallback HTML: {len} bytes, capacity {capacity}");
        assert_eq!(capacity, len);
    }

    #[test]
    fn plain_prose_keeps_one_inline_slot_without_building_a_preflight_tree() {
        let mut renders = 0;
        GUARDED_GFM_PARSE_COUNT.set(0);
        for (left, right) in [
            ("This gives ", " as the result"),
            ("Итого ", " на строке"),
            ("Answer: ", " !"),
        ] {
            for body in ["x", "x^2 + y^2 = 1", "F(x) = 42"] {
                let source = format!("{left}${body}${right}");
                let widget = math(&source);
                assert_eq!(widget["inlines"].as_array().unwrap().len(), 1);
                assert_eq!(widget["inlines"][0]["source"], body);
                assert!(widget["html"].as_str().unwrap().contains("inline-0"));
                renders += 1;
            }
        }
        let parses = GUARDED_GFM_PARSE_COUNT.get();
        eprintln!("{renders} ordinary formula renders, preflight GFM trees built: {parses}");
        assert_eq!(parses, 0);
    }

    #[test]
    fn link_and_markup_contexts_keep_gfm_preflight() {
        let inputs = [
            "See [label $10](https://example.org) and $x$",
            "See `$example$` and $x$",
            "Price $100 then $2",
            "See $x$2",
            "See $x$\nnext",
            "See $x$ and www.example.org",
            "See $x$ then $y$",
        ];
        GUARDED_GFM_PARSE_COUNT.set(0);
        for source in inputs {
            guarded_source(source).unwrap();
        }
        assert_eq!(GUARDED_GFM_PARSE_COUNT.get(), inputs.len());
    }

    #[test]
    fn literal_paragraph_matches_gfm_and_defers_ambiguous_text() {
        for source in [
            "Привет, мир!",
            "Hello 🦀 (42).",
            "答案是 3.14",
            "e\u{301}lan",
        ] {
            assert!(literal_paragraph(source));
            assert_eq!(math(source)["html"], compile(source).unwrap());
        }
        for source in [
            "a WwW.example.org",
            "a https://example.org",
            "abc@example.org",
            "a & b",
            "a <b>",
            "a $x$",
            "a **b**",
            "a\n---",
            "a ",
            "1. item",
        ] {
            assert!(!literal_paragraph(source), "{source:?}");
        }
        for byte in 0..=127u8 {
            let source = format!("Answer {} here", char::from(byte));
            if literal_paragraph(&source) {
                assert_eq!(math(&source)["html"], compile(&source).unwrap(), "{byte}");
            }
        }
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
    fn masked_gaps_preserve_utf8_and_leave_only_approved_delimiters() {
        let source = r"Цена $12 и $α$ `$skip$` потом $β$ и \$";
        let guarded = guarded_source(source).unwrap().unwrap();
        assert_eq!(guarded, r"Цена %12 и $α$ `%skip%` потом $β$ и \%");
        assert_eq!(guarded.len(), source.len());
        assert!(matches!(
            guarded_source("$α$ и $β$").unwrap(),
            Some(Cow::Borrowed(_))
        ));
        assert!(guarded_source("Цена $12 и `$skip$`").unwrap().is_none());
    }

    #[test]
    fn disabled_provider_and_tex_registration_keep_generic_policy() {
        let fallback = render("a", "Энергия $E=mc^2$", None).unwrap().unwrap();
        assert_eq!(fallback["html"], "<p>Энергия $E=mc^2$</p>");
        assert!(fallback.get("inlines").is_none());
        let tex = render("a", "$x$", Some("tex")).unwrap().unwrap();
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
        let hidden = render("a", "[^unused]: Hidden $z$", Some("latex")).unwrap();
        assert!(hidden.is_none());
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
        let node = super::render("links", "https://example.com/a?q=1&b=2 and [**label**](https://example.org/path) and `https://code.example` and [file](/tmp/fixture.rs:12)", None).unwrap().unwrap();
        let html = node["html"].as_str().unwrap();
        assert!(html.contains("<a href=\"https://example.com/a?q=1&amp;b=2\">"));
        assert!(html.contains("<a href=\"https://example.org/path\"><strong>label</strong></a>"));
        assert!(html.contains("<code>https://code.example</code>"));
        assert!(!html.contains("href=\"https://code.example"));
        assert!(html.contains("href=\"/tmp/fixture.rs:12\""));
    }
}

#[cfg(test)]
thread_local! {
    static REWRITTEN_SIZE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static GUARDED_GFM_PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn plain_paths_keep_the_literal_prose_projection() {
    let long = format!("Файлы {}готовы", "src/crates/main.rs, ".repeat(4096));
    let inputs = [
        "Открой src/crates/main.rs потом doc/setup.md",
        "Release 09/2026 включает docs/install",
        "Use example.test/path without an explicit protocol",
        "Локальный путь /usr/share/app, затем том",
        long.as_str(),
    ];
    INLINE_COMPILES.set(0);
    for input in inputs {
        let root = render("fixture", input, None).unwrap().unwrap();
        let expected = markdown::to_html_with_options(input, &markdown::Options::gfm()).unwrap();
        assert_eq!(root["html"], expected);
    }
    let compiles = INLINE_COMPILES.get();
    eprintln!("{} path paragraphs used {compiles} Markdown compiles", inputs.len());
    assert_eq!(compiles, 0);

    for authored in [
        "Open https://example.test/path",
        "Ссылка HTTP://example.test/path",
        "Рядом www.example.test/path",
        "Опция **docs/path**",
        "Строка <test/>",
        "Путь //server/share",
    ] {
        let root = render("fixture", authored, None).unwrap().unwrap();
        let expected = markdown::to_html_with_options(authored, &markdown::Options::gfm()).unwrap();
        assert_eq!(root["html"], expected, "{authored}");
    }
    assert_eq!(INLINE_COMPILES.get(), 6, "links and ambiguous markup still go through GFM");
}
