//! GFM policy, retained segment conversions and closed-fence routing.
use std::sync::{Arc, Weak};
use std::vec::IntoIter;

use super::{RenderLanguages, fences, inlines};
use proteus_extension::{Content, Result, Value, ValueExt, json, ui, ui::Node as _};

const MAX_PROSE_SECTIONS: usize = 128;

#[derive(Default)]
pub(super) struct Document {
    last_input: Weak<Content>,
    segments: Vec<Segment>,
    unchanged_children: Option<Arc<Vec<Arc<Value>>>>,
    prefix: Prefix,
    languages: Vec<String>,
    definitions: String,
    #[cfg(test)]
    parsed_bytes: usize,
    #[cfg(test)]
    column_builds: std::cell::Cell<usize>,
}

#[derive(Default)]
struct Prefix {
    bytes: usize,
    hash: u64,
    first_footnote: Option<usize>,
    segments: usize,
    blocks: usize,
    definition_bytes: usize,
    inside_prose: bool,
    deferred_cut: bool,
    prose_sections: usize,
}

impl Prefix {
    // Record the last reusable cut. Its hash and reference boundary are finished
    // only once, when no later fence or prose boundary can supersede it.
    fn advance(&mut self, bytes: usize, segments: usize, blocks: usize, inside_prose: bool) {
        self.bytes = bytes;
        self.segments = segments;
        self.blocks = blocks;
        self.inside_prose = inside_prose;
    }

    // Once the fingerprint is verified, the prefix's first marker is still
    // valid. If it had none, only the editable tail and a possible crossing
    // marker matter. An ASCII '[' is itself a UTF-8 boundary.
    fn footnote_search_start(&self, source: &str) -> usize {
        let bytes = source.as_bytes();
        if self.bytes > 0 && bytes[self.bytes - 1] == b'[' {
            self.bytes - 1
        } else {
            self.bytes
        }
    }

    fn find_footnote(&self, source: &str) -> Option<usize> {
        self.first_footnote.or_else(|| {
            let start = self.footnote_search_start(source);
            source[start..].find("[^").map(|offset| start + offset)
        })
    }

    // Only a cached block can depend on the complete renderer registry.
    // The tail is always parsed with the current registry. Reusable prose
    // depends solely on which inline math renderer is selected.
    fn language_key<'a>(&self, policy: &'a RenderLanguages<'a>) -> &'a [&'a str] {
        if self.blocks == 0 {
            policy.math.as_slice()
        } else {
            policy.enabled
        }
    }
}

// Block routing reads membership; inline math chooses latex before tex
// independently of registration order. Duplicate registrations likewise
// cannot alter an output node. The host still owns contributor selection.
fn same_registrations(previous: &[String], next: &[&str]) -> bool {
    const SHORT: usize = 16;
    if previous.len().max(next.len()) <= SHORT {
        previous.iter().all(|name| next.contains(&name.as_str()))
            && next.iter().all(|name| previous.iter().any(|old| old == *name))
    } else {
        use std::collections::HashSet;
        let previous: HashSet<_> = previous.iter().map(String::as_str).collect();
        let next: HashSet<_> = next.iter().copied().collect();
        previous == next
    }
}

enum Segment {
    // A reference declaration or whitespace can emit no visible prose node.
    Prose {
        id: ProseId,
        // None only when the immutable HTML node already contains the exact
        // authored bytes as a paragraph and cannot depend on reference definitions.
        source: Option<ProseText>,
        node: Option<Arc<Value>>,
    },
    // A code fence or child surface already owns its ID in the widget.
    Widget(Arc<Value>),
}

// Only a whole-document segment shares the existing input. A tiny
// fragment must not pin a large preceding file or fenced code block.
enum ProseText {
    Fragment(String),
    Whole(Arc<Content>),
}

impl ProseText {
    fn new(input: &Arc<Content>, source: &str) -> Self {
        if source.len() == input.source.len() {
            Self::Whole(input.clone())
        } else {
            Self::Fragment(source.to_owned())
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Fragment(text) => text,
            Self::Whole(input) => &input.source,
        }
    }
}

impl Segment {
    fn use_input(&mut self, input: &Arc<Content>, text: &str) {
        if let Self::Prose {
            source: Some(cached),
            ..
        } = self
            && (matches!(cached, ProseText::Whole(_)) || text.len() == input.source.len())
        {
            // The rendered node still matches; the input may be a new
            // revision or the same text at the start of a fenced document.
            *cached = ProseText::new(input, text);
        }
    }

    fn prose_source(&self) -> Option<&str> {
        match self {
            Self::Prose { source, node, .. } => source
                .as_ref()
                .map(ProseText::as_str)
                .or_else(|| node.as_deref().and_then(paragraph_body)),
            Self::Widget(_) => None,
        }
    }

    fn node(&self) -> Option<&Arc<Value>> {
        match self {
            Self::Prose { node, .. } => node.as_ref(),
            Self::Widget(node) => Some(node),
        }
    }
}

// This is an exact comparison against our own generated node, not an HTML decoder.
fn paragraph_body(node: &Value) -> Option<&str> {
    node.get("html")?
        .as_str()?
        .strip_prefix("<p>")?
        .strip_suffix("</p>")
}

/// One normalized header, followed by at most one temporary prose fragment.
struct Definitions {
    text: String,
    header_len: usize,
}

// Even a shortcut reference needs a closing bracket after its opener.
// A lone bracket is common in shell examples and unfinished streamed text.
fn reads_definitions(source: &str) -> bool {
    source.split_once('[').is_some_and(|(_, tail)| tail.contains(']'))
}

impl Definitions {
    fn prepare(mut text: String, keep: usize, tail: String) -> (Self, bool) {
        // The verified prefix already contains its complete canonical lines.
        let changed = text[keep..] != tail;
        if changed {
            if keep == 0 {
                text = tail;
            } else {
                text.truncate(keep);
                text.reserve_exact(tail.len());
                text.push_str(&tail);
            }
        }
        (
            Self {
                header_len: text.len(),
                text,
            },
            changed,
        )
    }

    fn for_prose<'a>(&'a mut self, source: &'a str) -> &'a str {
        if self.header_len == 0 || !reads_definitions(source) {
            return source;
        }
        if self.text.len() == self.header_len {
            self.text.reserve_exact(source.len() + 1);
        }
        self.text.truncate(self.header_len);
        self.text.push('\n');
        self.text.push_str(source);
        &self.text
    }

    fn finish(mut self) -> String {
        // The document must not retain the last fragment or its reservation.
        self.text.truncate(self.header_len);
        self.text.shrink_to_fit();
        self.text
    }
}

impl Document {
    #[cfg(test)]
    pub fn render(&mut self, source: &str, languages: &[String]) -> Result<Value> {
        let mut input = test_input(source);
        Arc::get_mut(&mut input).unwrap().context = json!({"languages": languages});
        let root = self.render_shared(&input)?;
        Ok(serde_json::to_value(root)?)
    }

    pub fn render_shared(&mut self, input: &Arc<Content>) -> Result<ui::SharedColumn> {
        // The SDK reuses this immutable payload on callbacks that didn't
        // deliver new text or renderer policy. Neither parse nor hash it again.
        if self.last_input.as_ptr() == Arc::as_ptr(input) {
            #[cfg(test)]
            {
                self.parsed_bytes = 0;
            }
            // A repeated callback still publishes the full column on wire,
            // but need not allocate and clone all of its child handles.
            if self.unchanged_children.is_none() {
                self.unchanged_children = Some(Arc::new(self.children()));
            }
            return Ok(ui::SharedColumn::with_shared_children(
                "medium",
                Arc::clone(self.unchanged_children.as_ref().expect("children built")),
            ));
        }
        // An error or unwind can retire the previous segments. A failed render
        // must not make either snapshot eligible to reuse their replacement.
        self.last_input = Weak::new();
        self.unchanged_children = None;
        let root = self.render_input(input)?;
        // One prose segment already has its own fast path. Don't make the
        // SDK replace its Content allocation on every plain-prose update.
        if !matches!(self.segments.as_slice(), [Segment::Prose { .. }]) {
            self.last_input = Arc::downgrade(input);
        }
        Ok(root)
    }

    fn render_input(&mut self, input: &Arc<Content>) -> Result<ui::SharedColumn> {
        let source = input.source.as_str();
        let languages = input
            .context
            .list("languages")
            .iter()
            .filter_map(Value::as_str);
        // The entire source was already classified as prose, with no routed
        // block. Only its inline math slots depend on a registered renderer.
        if let [segment] = self.segments.as_mut_slice()
            && segment.prose_source() == Some(source)
            && RenderLanguages::math_renderer(self.languages.iter().map(String::as_str))
                == RenderLanguages::math_renderer(languages.clone())
        {
            #[cfg(test)]
            {
                self.parsed_bytes = 0;
            }
            segment.use_input(input, source);
            return Ok(self.root());
        }
        // The parse path needs frequent lookups; cache hits don't build this list.
        let mut languages: Vec<_> = languages.collect();
        // Fences depend on membership and inline math has an explicit
        // preference. Registry order and duplicates cannot change a widget.
        languages.sort_unstable();
        languages.dedup();
        let policy = RenderLanguages::new(&languages);
        let had_blocks = self.prefix.blocks != 0;
        let key = self.prefix.language_key(&policy);
        let registry_changed = self.languages != key;
        let policy_changed = registry_changed
            && (!had_blocks || !same_registrations(&self.languages, key));
        use std::hash::{Hash, Hasher};
        fn fingerprint(source: &str) -> u64 {
            let mut hash = std::hash::DefaultHasher::new();
            source.hash(&mut hash);
            hash.finish()
        }
        let mut old = std::mem::take(&mut self.segments);
        // The SDK can recover from an extension error or unwind. Never leave a
        // prefix pointing into segments that have already moved out of the cache.
        let mut prefix = std::mem::take(&mut self.prefix);
        if policy_changed {
            // None of the old nodes may be reused with a different renderer
            // policy. Release their source and widgets before parsing.
            old = Vec::new();
        }
        let prefix_matches = prefix.bytes > 0
            && !policy_changed
            // The fingerprint excludes this lookahead byte. Recheck the
            // ended-line condition that made the closing fence cacheable.
            && ((prefix.inside_prose && source.len() > prefix.bytes)
                || matches!(source.as_bytes().get(prefix.bytes), Some(b'\r' | b'\n')))
            && source
                .get(..prefix.bytes)
                .is_some_and(|bytes| {
                    // The parser treats a BOM at the start of a slice as a
                    // document marker, but it's literal inside this input.
                    !source[prefix.bytes..].starts_with('\u{feff}')
                        && fingerprint(bytes) == prefix.hash
                });
        if !prefix_matches {
            prefix = Prefix::default();
        }
        // Footnotes have numbering and back links scoped to one HTML fragment.
        let first_footnote = prefix.find_footnote(source);
        let budget = if first_footnote.is_some() {
            0
        } else {
            MAX_PROSE_SECTIONS
        };
        // A footnote in the edited tail can change how earlier prose is split.
        if (budget == 0 && prefix.prose_sections != 0) || (budget != 0 && prefix.deferred_cut) {
            prefix = Prefix::default();
        }
        // The merge can reuse prose only. Drop every unverified widget before
        // parsing its replacement, even when a paragraph follows the fence.
        old.extract_if(prefix.segments.., |piece| {
            matches!(piece, Segment::Widget(_))
        })
        .for_each(drop);
        let mut parsed = fences::parse(
            &source[prefix.bytes..],
            budget - prefix.prose_sections,
            &policy,
            prefix.inside_prose,
        );
        // A prose split depends on the next block still starting here. The
        // suffix can change from a paragraph to a table after one appended line.
        if prefix.inside_prose && !parsed.prose_at_start {
            prefix = Prefix::default();
            // A table can invalidate a paragraph split without introducing
            // any routed block. Only prose is reusable; release old widgets
            // before reparsing. Keep the allocation order for block edits.
            if parsed.blocks.is_empty() {
                old.retain(|piece| matches!(piece, Segment::Prose { .. }));
            }
            parsed = fences::parse(source, budget, &policy, false);
        }
        let boundary = prefix.bytes;
        let ordinal = prefix.blocks;
        let (mut definitions, definitions_changed) = Definitions::prepare(
            std::mem::take(&mut self.definitions),
            prefix.definition_bytes,
            parsed.definitions,
        );
        let mut pieces = if boundary != 0 {
            // Preserve the allocation holding completed segments. Only the
            // unverified tail moves into the list of reuse candidates.
            let tail = old.split_off(prefix.segments);
            std::mem::replace(&mut old, tail)
        } else {
            Vec::new()
        };
        if definitions_changed {
            // A changed definition invalidates possible readers, not unrelated
            // tail prose. Normal reuse still requires the same ID and exact text.
            old.retain(|piece| piece.prose_source().is_some_and(|s| !reads_definitions(s)));
            for piece in &mut pieces {
                if let Segment::Prose {
                    id,
                    source: Some(source),
                    node,
                } = piece
                    && reads_definitions(source.as_str())
                {
                    let prose = definitions.for_prose(source.as_str());
                    *node = inlines::render(&id.widget_id(), prose, policy.math)?;
                }
            }
        }
        let mut old = old.into_iter();
        let mut start = boundary;
        let mut blocks = ordinal;
        // A closing fence is immutable only once its line has ended. Parse
        // just the tail on streamed appends; an edit or provider change
        // invalidates the prefix and runs a full document parse.
        #[cfg(test)]
        {
            self.parsed_bytes = source.len() - boundary;
        }
        let mut inside_prose = prefix.inside_prose;
        let mut render_prose = |blocks, start, end, inside_prose| {
            segment(
                &mut old,
                ProseId::new(blocks, start, inside_prose),
                &source[start..end],
                input,
                &mut definitions,
                policy.math,
            )
        };
        let mut pending = parsed.blocks.into_iter();
        let tail = fences::SectionEnd {
            offset: source.len() - boundary,
            blocks: pending.len(),
        };
        prefix.prose_sections += parsed.prose_breaks.len();
        let mut emitted = 0;
        for section in parsed.prose_breaks.into_iter().chain([tail]) {
            // Ordinals can skip an unfinished formula; the parser's rank
            // counts only blocks that actually produced a widget.
            for block in pending.by_ref().take(section.blocks - emitted) {
                let begin = boundary + block.range.start;
                if start < begin {
                    pieces.push(render_prose(blocks, start, begin, inside_prose)?);
                }
                let end = boundary + block.range.end;
                let index = ordinal + block.ordinal;
                let id = format!("code-{index}");
                let node = match block.body {
                    fences::Body::Code(source) => {
                        let source = source.into_owned();
                        json!({"type":"code"})
                            .with("id", id)
                            // Preserve compact storage for owned parser output.
                            .with("text", String::from(source.into_boxed_str()))
                            .with("language", block.language)
                            .with("embedded", true)
                    }
                    fences::Body::Child(source) => ui::content(&id, &block.language, source),
                };
                pieces.push(Segment::Widget(Arc::new(node)));
                start = end;
                blocks = index + 1;
                inside_prose = false;
                if block.range.end == parsed.retained_end {
                    prefix.advance(end, pieces.len(), blocks, inside_prose);
                }
            }
            emitted = section.blocks;
            let end = boundary + section.offset;
            if start < end || pieces.is_empty() {
                pieces.push(render_prose(blocks, start, end, inside_prose)?);
            }
            start = end;
            inside_prose = true;
            if section.offset == parsed.retained_end && end < source.len() {
                prefix.advance(end, pieces.len(), blocks, inside_prose);
            }
        }
        self.definitions = definitions.finish();
        if prefix.bytes > boundary {
            // The editable tail will be routed again anyway. Preserve a skipped
            // cut only when a subsequent block actually locked it in the prefix.
            prefix.deferred_cut |= budget == 0
                && parsed
                    .deferred_cut
                    .is_some_and(|cut| cut < prefix.bytes - boundary);
            prefix.hash = fingerprint(&source[..prefix.bytes]);
            prefix.first_footnote = first_footnote.filter(|&start| start + 1 < prefix.bytes);
            prefix.definition_bytes += parsed.retained_definitions;
        }
        self.segments = pieces;
        if registry_changed || had_blocks != (prefix.blocks != 0) {
            self.languages = prefix
                .language_key(&policy)
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
        }
        self.prefix = prefix;
        Ok(self.root())
    }

    fn root(&self) -> ui::SharedColumn {
        ui::SharedColumn::new("medium", self.children())
    }

    fn children(&self) -> Vec<Arc<Value>> {
        #[cfg(test)]
        self.column_builds.set(self.column_builds.get() + 1);
        let visible = self.segments.iter().filter_map(Segment::node);
        if self.segments.len() < 256 {
            return visible.cloned().collect();
        }
        // The column can keep this vector across idle redraws. Count only
        // visible nodes; invisible whitespace and definitions need no slots.
        let mut children = Vec::with_capacity(visible.clone().count());
        children.extend(visible.cloned());
        children
    }

}

// Cache identity is the source position; only a freshly rendered widget needs
// to own its public string ID.
// Document order: a block's initial prose precedes its increasing byte offsets.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ProseId {
    block: usize,
    continuation_at: Option<usize>,
}

impl ProseId {
    fn new(block: usize, start: usize, inside_prose: bool) -> Self {
        Self {
            block,
            continuation_at: inside_prose.then_some(start),
        }
    }

    fn widget_id(self) -> String {
        let block = self.block;
        match self.continuation_at {
            Some(start) => format!("prose-{block}-{start}"),
            None => format!("prose-{block}"),
        }
    }
}

fn segment(
    old: &mut IntoIter<Segment>,
    id: ProseId,
    source: &str,
    input: &Arc<Content>,
    definitions: &mut Definitions,
    math_language: Option<&str>,
) -> Result<Segment> {
    // Merge two ordered tails. Never scan past a future candidate: an edit
    // may change the prose cuts but leave the next block untouched.
    while let Some(piece) = old.as_slice().first() {
        if let Segment::Prose { id: key, .. } = piece
            && *key >= id
        {
            if *key == id
                && let Some(mut previous) = old.next()
                && previous.prose_source() == Some(source)
            {
                previous.use_input(input, source);
                return Ok(previous);
            }
            break;
        }
        old.next();
    }
    let prose = definitions.for_prose(source);
    let node = inlines::render(&id.widget_id(), prose, math_language)?;
    let verbatim =
        node.as_deref().and_then(paragraph_body) == Some(source) && !reads_definitions(source);
    Ok(Segment::Prose {
        id,
        source: (!verbatim).then(|| ProseText::new(input, source)),
        node,
    })
}

#[cfg(test)]
fn test_input(source: &str) -> Arc<Content> {
    Arc::new(Content {
        language: "text/markdown".into(),
        source: source.to_owned(),
        context: Value::Null,
        source_revision: None,
    })
}

#[cfg(test)]
mod boundary_tests;

#[cfg(test)]
mod tests {
    use super::*;
    fn render(source: &str) -> Value {
        Document::default()
            .render(source, &["mermaid".into()])
            .unwrap()
    }
    fn html(source: &str) -> String {
        render(source)["children"][0]["html"]
            .as_str()
            .unwrap()
            .into()
    }

    #[test]
    fn mounted_fenced_content_reuses_the_exact_snapshot_without_reparsing() {
        let source = format!("```mermaid\nA-->B\n```\n\n{}", "z".repeat(256 * 1024));
        let mut doc = Document::default();
        let input = test_input(&source);
        let original = serde_json::to_value(doc.render_shared(&input).unwrap()).unwrap();
        assert_eq!(original["children"][0]["type"], "code");
        assert_eq!(doc.parsed_bytes, source.len());

        let mut repeated = 0;
        for _ in 0..4 {
            let root = doc.render_shared(&input).unwrap();
            assert_eq!(serde_json::to_value(root).unwrap(), original);
            repeated += doc.parsed_bytes;
        }
        assert_eq!(
            repeated, 0,
            "unchanged mounted snapshot reparsed {repeated} bytes"
        );

        let mut updated = test_input(&source);
        Arc::get_mut(&mut updated).unwrap().context = json!({"languages":["mermaid"]});
        let root = doc.render_shared(&updated).unwrap();
        let root = serde_json::to_value(root).unwrap();
        assert_eq!(root["children"][0]["type"], "content");
        let previous = Arc::downgrade(&input);
        drop(input);
        assert!(previous.upgrade().is_none());

        let prose = test_input("One paragraph uses the existing prose fast path.");
        doc.render_shared(&prose).unwrap();
        assert_eq!(Arc::weak_count(&prose), 0);
    }

    #[test]
    fn exact_paragraphs_borrow_their_rendered_bytes_but_edits_keep_source_identity() {
        let mut doc = Document::default();
        let plain = "Простой текст без преобразований. ".repeat(1024);
        let plain = plain.trim_end();
        let root = doc.render(plain, &[]).unwrap();
        assert!(matches!(
            doc.segments[0],
            Segment::Prose { source: None, .. }
        ));
        assert_eq!(doc.segments[0].prose_source(), Some(plain));
        let first = Arc::clone(doc.segments[0].node().unwrap());
        assert_eq!(doc.render(plain, &[]).unwrap(), root);
        assert!(Arc::ptr_eq(&first, doc.segments[0].node().unwrap()));
        for edited in [
            "**bold**",
            "a & b",
            "[literal]",
            "two\n\nparagraphs",
            "a\r\n",
        ] {
            let expected = Document::default().render(edited, &[]).unwrap();
            assert_eq!(doc.render(edited, &[]).unwrap(), expected);
            assert_eq!(doc.segments[0].prose_source(), Some(edited));
            assert!(matches!(
                doc.segments[0],
                Segment::Prose {
                    source: Some(_),
                    ..
                }
            ));
        }
    }

    #[test]
    fn full_prose_shares_exact_input_and_releases_replaced_metadata() {
        let source = format!("**Привет** {}", "аб & Ж ".repeat(73_000));
        let mut doc = Document::default();
        let first = test_input(&source);
        let original = Arc::downgrade(&first);
        doc.render_shared(&first).unwrap();
        let [segment] = doc.segments.as_slice() else {
            panic!("one synthetic paragraph");
        };
        let cached = segment.prose_source().expect("original markup is retained");
        assert_eq!(cached.len(), source.len());
        assert_eq!(cached.as_ptr(), first.source.as_ptr());
        let root = Arc::clone(segment.node().unwrap());
        drop(first);

        let mut refresh = test_input(&source);
        Arc::get_mut(&mut refresh).unwrap().context = json!({"fixture":"updated metadata"});
        doc.render_shared(&refresh).unwrap();
        assert!(original.upgrade().is_none());
        assert_eq!(doc.parsed_bytes, 0);
        assert_eq!(
            doc.segments[0].prose_source().unwrap().as_ptr(),
            refresh.source.as_ptr()
        );
        assert!(Arc::ptr_eq(doc.segments[0].node().unwrap(), &root));

        let fenced = test_input(&format!(
            "{source}

```text
example
```
"
        ));
        let old = Arc::downgrade(&refresh);
        drop(refresh);
        doc.render_shared(&fenced).unwrap();
        assert!(
            old.upgrade().is_none(),
            "a fragment cannot keep a previous document alive"
        );
        assert_eq!(
            Arc::strong_count(&fenced),
            1,
            "a fragment cannot pin the whole replacement"
        );
        assert!(matches!(
            doc.segments[0],
            Segment::Prose {
                source: Some(ProseText::Fragment(_)),
                ..
            }
        ));
    }

    #[test]
    fn prose_with_only_opening_brackets_does_not_reparse_the_reference_table() {
        let header: String = (0..1024)
            .map(|i| format!("[ref-{i}]: <https://example.test/{}>\n", "prefix".repeat(20)))
            .collect();
        assert!(header.len() > 128 * 1024);
        let (mut definitions, _) = Definitions::prepare(String::new(), 0, header.clone());
        let source = "The shell builtin `[` is a command, not a reference.";
        let full = format!("{header}\n{source}");
        let old = inlines::render("same", &full, None).unwrap();
        let selected = definitions.for_prose(source);
        assert_eq!(inlines::render("same", selected, None).unwrap(), old);
        assert_eq!(selected.len(), source.len(), "prepended an unused definition table");
        assert_eq!(selected.as_ptr(), source.as_ptr());

        let link = definitions.for_prose("See [ref-42] for details.");
        let widget = inlines::render("same", link, None).unwrap().unwrap();
        assert!(widget["html"].as_str().unwrap().contains("href=\"https://example.test/"));
    }

    #[test]
    fn changing_reference_target_keeps_independent_tail_prose() {
        let mut doc = Document::default();
        let source = "[doc]: /old\n\n```rs\n1\n```\n\nIndependent shell example with `[`\n\n```rs\n2\n```\n\nRead [doc]";
        let capture = |doc: &Document, needle: &str| {
            let piece = doc
                .segments
                .iter()
                .find(|s| {
                    s.prose_source()
                        .is_some_and(|source| source.contains(needle))
                })
                .unwrap();
            Arc::clone(piece.node().unwrap())
        };
        doc.render(source, &[]).unwrap();
        let unaffected = capture(&doc, "Independent");
        let link = capture(&doc, "Read [doc]");
        let edited = source.replace("/old", "/new");
        let warm = doc.render(&edited, &[]).unwrap();
        assert_eq!(warm, Document::default().render(&edited, &[]).unwrap());
        assert!(Arc::ptr_eq(&unaffected, &capture(&doc, "Independent")));
        assert!(!Arc::ptr_eq(&link, &capture(&doc, "Read [doc]")));
        let changed = capture(&doc, "Read [doc]");
        assert!(changed["html"].as_str().unwrap().contains("href=\"/new\""));
    }

    #[test]
    fn editing_before_fences_reuses_later_prose_in_source_order() {
        let source = "First\n\n```rs\na\n```\n\nMiddle\n\n```rs\nb\n```\n\nLast";
        let mut doc = Document::default();
        doc.render(source, &[]).unwrap();
        let prose = |doc: &Document| {
            doc.segments
                .iter()
                .filter_map(|s| match s {
                    Segment::Prose { node, .. } => Some(Arc::clone(node.as_ref().unwrap())),
                    Segment::Widget(_) => None,
                })
                .collect::<Vec<_>>()
        };
        let before = prose(&doc);
        let edited = source.replacen("First", "Other", 1);
        let actual = doc.render(&edited, &[]).unwrap();
        let after = prose(&doc);
        assert_eq!(actual, Document::default().render(&edited, &[]).unwrap());
        assert_eq!(after.len(), 3);
        assert!(!Arc::ptr_eq(&before[0], &after[0]));
        assert!(Arc::ptr_eq(&before[1], &after[1]));
        assert!(Arc::ptr_eq(&before[2], &after[2]));

        // Add, shift and remove an extra prose section before the first fence.
        let long = "x".repeat(fences::PROSE_SECTION_BYTES);
        for prefix in [
            format!("{long}\n\nOther"),
            format!("{long}!\n\nOther"),
            "Other".into(),
        ] {
            let changed = source.replacen("First", &prefix, 1);
            let warm = doc.render(&changed, &[]).unwrap();
            assert_eq!(warm, Document::default().render(&changed, &[]).unwrap());
            let current = prose(&doc);
            assert_eq!(current.len(), if prefix == "Other" { 3 } else { 4 });
            for (new, initial) in current.iter().rev().zip(before.iter().rev()).take(2) {
                assert!(Arc::ptr_eq(new, initial));
            }
        }
    }

    #[test]
    fn code_and_content_retain_widget_ids_after_reference_update() {
        let source = "Text [late]\n\n```text\nplain\n```\n\n```mermaid\nA --> B\n```\n\nTail";
        let languages = ["mermaid".into()];
        let mut document = Document::default();
        let first = document.render(source, &languages).unwrap();
        assert_eq!(first["children"][1]["type"], "code");
        assert_eq!(first["children"][1]["id"], "code-0");
        assert_eq!(first["children"][2]["type"], "content");
        assert_eq!(first["children"][2]["id"], "code-1");
        fn code_widgets(document: &Document) -> Vec<Arc<Value>> {
            document
                .segments
                .iter()
                .filter_map(Segment::node)
                .filter(|widget| matches!(widget["type"].as_str(), Some("code" | "content")))
                .cloned()
                .collect()
        }
        let reused = code_widgets(&document);
        assert_eq!(reused.len(), 2);

        let extended = format!("{source}…\n\n[late]: /notes");
        let warm = document.render(&extended, &languages).unwrap();
        assert!(
            warm["children"][0]["html"]
                .as_str()
                .unwrap()
                .contains("href=\"/notes\"")
        );
        assert_eq!(first["children"][1], warm["children"][1]);
        assert_eq!(first["children"][2], warm["children"][2]);
        assert_eq!(
            warm,
            Document::default().render(&extended, &languages).unwrap()
        );
        for (after, before) in code_widgets(&document).iter().zip(reused) {
            assert!(Arc::ptr_eq(after, &before));
        }
    }

    #[test]
    fn long_prose_reuses_finished_sections_and_resolves_late_references() {
        for eol in ["\n", "\r\n", "\r"] {
            let first = format!("{} [late]{eol}{eol}", "Начало с **форматом**. ".repeat(110));
            let source = format!("{first}### Второй раздел{eol}{eol}Хвост");
            let mut document = Document::default();
            document.render(&source, &[]).unwrap();
            let finished = Arc::clone(document.segments[0].node().unwrap());
            let extended = format!("{source} ещё немного");
            let result = document.render(&extended, &[]).unwrap();
            assert!(Arc::ptr_eq(&finished, document.segments[0].node().unwrap()));
            assert_eq!(document.parsed_bytes, extended.len() - first.len());
            assert_eq!(result, Document::default().render(&extended, &[]).unwrap());

            let linked = format!("{extended}{eol}{eol}[late]: https://example.org");
            let result = document.render(&linked, &[]).unwrap();
            assert!(
                result["children"][0]["html"]
                    .as_str()
                    .unwrap()
                    .contains("https://example.org")
            );
            assert_eq!(result, Document::default().render(&linked, &[]).unwrap());
        }
    }

    #[test]
    fn footnotes_recombine_prose_before_resolving_links() {
        let first = format!("{}\n\n", "Первый абзац. ".repeat(200));
        let source = format!("{first}Второй абзац");
        let mut document = Document::default();
        assert_eq!(
            document.render(&source, &[]).unwrap()["children"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let footnote = format!("{source}[^note]\n\n[^note]: пояснение");
        let result = document.render(&footnote, &[]).unwrap();
        assert_eq!(result, Document::default().render(&footnote, &[]).unwrap());
        assert_eq!(result["children"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn embedded_code_preserves_closed_bytes_and_the_parsed_open_fence() {
        let root = render("~~~RuSt\r\n  î = 'пример';\r\n~~~\r\n\r\n```TEXT\n  пример");
        let code: Vec<_> = root["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|child| child["type"] == "code")
            .collect();
        assert_eq!(code.len(), 2);
        assert_eq!(
            *code[0],
            json!({"type":"code","id":"code-0","language":"rust",
                   "text":"  î = 'пример';\r\n","embedded":true})
        );
        assert_eq!(
            *code[1],
            json!({"type":"code","id":"code-1","language":"text",
                   "text":"  пример","embedded":true})
        );
    }

    #[test]
    fn returned_roots_are_independent_of_retained_nodes_and_streamed_replacements() {
        let mut document = Document::default();
        let source = "```mermaid\nA-->B\n```\n\nПривет **мир**";
        let languages = vec!["mermaid".into()];
        let mut root = document.render(source, &languages).unwrap();
        let retained = document.segments[0].node().unwrap()["source"]
            .as_str()
            .unwrap()
            .as_ptr();
        assert_ne!(
            root["children"][0]["source"].as_str().unwrap().as_ptr(),
            retained
        );
        root["children"][0]["source"] = json!("caller edit");
        let intact = document.render(source, &languages).unwrap();
        assert_eq!(intact["children"][0]["source"], "A-->B\n");
        assert_eq!(
            document.segments[0].node().unwrap()["source"]
                .as_str()
                .unwrap()
                .as_ptr(),
            retained
        );
        let snapshot = intact.to_string();
        let appended = document
            .render(&format!("{source} и дальше"), &languages)
            .unwrap();
        assert!(all_html(&appended).contains("и дальше"));
        assert_eq!(intact.to_string(), snapshot);
        assert_eq!(
            document.segments[0].node().unwrap()["source"]
                .as_str()
                .unwrap()
                .as_ptr(),
            retained
        );
    }

    #[test]
    fn unchanged_single_prose_reuses_exact_source_without_parsing() {
        let languages = vec!["mermaid".into(), "latex".into(), "md".into()];
        for source in [
            "",
            "# Привет 🦀\r\n\r\n**жирный**, ~~старый~~ и `x < 2`\r\n",
            "- [x] готово\n- [ ] осталось\n\n| А | Б |\n| - | - |\n| 1 | 2 |",
            "[api]: https://example.com/first \"API\"\n\n[docs][api]\n\n[api]: https://example.com/second",
            "> [nested]: https://example.com/nested\n\n[nested]\n\n> ```mermaid\n> А-->Б\n> ```",
            "$$\n\\frac{1}{",
            "$$\nx^2\n$$ invalid",
            "> $$\n> x^2\n> $$",
            "The price is $5 and `$$` stays literal.",
        ] {
            let mut document = Document::default();
            let first = document.render(source, &languages).unwrap();
            assert_eq!(document.parsed_bytes, source.len());
            assert_eq!(document.segments.len(), 1);
            assert_eq!(document.segments[0].prose_source(), Some(source));
            document.parsed_bytes = usize::MAX;
            assert_eq!(document.render(source, &languages).unwrap(), first);
            assert_eq!(document.parsed_bytes, 0);
        }
    }

    #[test]
    fn unchanged_inline_math_reuses_slots_and_provider_changes_revalidate() {
        let source = "Price $100 then **$x$** and $y$. Literal `$z$`, \\$a\\$ and emoji 🟢.\n\n| Formula |\n| --- |\n| $E=mc^2$ |";
        let enabled = vec!["latex".into(), "mermaid".into()];
        let disabled = vec!["mermaid".into()];
        let mut document = Document::default();
        let first = document.render(source, &enabled).unwrap();
        assert_eq!(first["children"][0]["inlines"].as_array().unwrap().len(), 3);
        assert_eq!(first["children"][0]["inlines"][0]["source"], "x");
        assert_eq!(first["children"][0]["inlines"][1]["source"], "y");
        let retained_node = Arc::clone(document.segments[0].node().unwrap());
        for _ in 0..3 {
            assert_eq!(document.render(source, &enabled).unwrap(), first);
            assert_eq!(document.parsed_bytes, 0);
            assert!(Arc::ptr_eq(
                document.segments[0].node().unwrap(),
                &retained_node
            ));
        }
        let without_provider = document.render(source, &disabled).unwrap();
        assert_eq!(document.parsed_bytes, source.len());
        assert_eq!(
            without_provider,
            Document::default().render(source, &disabled).unwrap()
        );
        assert!(without_provider["children"][0]["inlines"].is_null());
        assert!(all_html(&without_provider).contains("$E=mc^2$"));
        assert_eq!(
            document.render(source, &disabled).unwrap(),
            without_provider
        );
        assert_eq!(document.parsed_bytes, 0);
        assert_eq!(document.render(source, &enabled).unwrap(), first);
        assert_eq!(document.parsed_bytes, source.len());
        let edited = source.replace("$y$", "$y_1$");
        let result = document.render(&edited, &enabled).unwrap();
        assert_eq!(document.parsed_bytes, edited.len());
        assert_eq!(
            result,
            Document::default().render(&edited, &enabled).unwrap()
        );
        assert_eq!(result["children"][0]["inlines"][1]["source"], "y_1");
    }

    #[test]
    fn unchanged_prose_ignores_unrelated_registry_changes_but_still_parses_edits() {
        let source = "Ссылка [docs][api].\n\n[api]: https://example.com/first";
        let mut document = Document::default();
        for (i, languages) in [
            vec!["mermaid".into(), "json".into()],
            vec!["json".into(), "mermaid".into()],
            vec!["json".into()],
            vec![],
        ]
        .into_iter()
        .enumerate()
        {
            let result = document.render(source, &languages).unwrap();
            assert_eq!(document.parsed_bytes, if i == 0 { source.len() } else { 0 });
            assert_eq!(
                result,
                Document::default().render(source, &languages).unwrap()
            );
            assert_eq!(document.render(source, &languages).unwrap(), result);
            assert_eq!(document.parsed_bytes, 0);
        }
        let edited = source.replace("example.com/first", "example.com/second");
        let result = document.render(&edited, &[]).unwrap();
        assert_eq!(document.parsed_bytes, edited.len());
        assert_eq!(result, Document::default().render(&edited, &[]).unwrap());
        assert!(all_html(&result).contains("example.com/second"));
        assert!(!all_html(&result).contains("example.com/first"));
    }

    #[test]
    fn single_prose_cache_follows_math_preference_and_edited_fence_routing() {
        let source = "Формула $x$ и `svg`.";
        let mut document = Document::default();
        let mut last = None;
        for (names, should_reparse) in [
            (vec!["tex", "svg"], true),
            (vec!["json", "tex"], false),
            (vec!["tex", "latex"], true),
            (vec!["latex", "tex", "latex", "svg"], false),
            (vec!["tex"], true),
            (vec!["md"], true),
            (vec!["svg"], false),
        ] {
            let names = names.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let warm = document.render(source, &names).unwrap();
            assert_eq!(warm, Document::default().render(source, &names).unwrap());
            assert_eq!(
                document.parsed_bytes,
                if should_reparse { source.len() } else { 0 }
            );
            if !should_reparse {
                assert_eq!(Some(&warm), last.as_ref());
            }
            last = Some(warm);
        }
        // This edit introduces a block. The full current policy applies even
        // though the preceding equivalent prose hit did not update the cache.
        let edited = format!("{source}\n\n```svg\nexample\n```");
        for names in [vec!["svg".to_owned()], vec![]] {
            let warm = document.render(&edited, &names).unwrap();
            assert_eq!(warm, Document::default().render(&edited, &names).unwrap());
            assert_eq!(
                warm["children"][1]["type"],
                if names.is_empty() { "code" } else { "content" }
            );
        }
    }

    #[test]
    fn only_a_reusable_block_keeps_the_full_renderer_registry() {
        let mut document = Document::default();
        let names = ["svg", "tex", "latex", "mermaid"].map(str::to_owned);
        for (text, expected) in [
            ("Проза $x$.", &["latex"][..]),
            ("~~~svg\nx\n~~~", &["latex"][..]), // still at EOF
            ("~~~svg\nx\n~~~\n", &["latex", "mermaid", "svg", "tex"][..]),
            ("Снова $x$.", &["latex"][..]),
        ] {
            let warm = document.render(text, &names).unwrap();
            assert_eq!(warm, Document::default().render(text, &names).unwrap());
            assert_eq!(document.languages, expected);
        }
        document.render("Без формул", &["svg".into()]).unwrap();
        assert!(document.languages.is_empty());
    }

    #[test]
    fn equivalent_registry_keeps_the_finished_fence_when_the_tail_grows() {
        let code = "A-->B\n".repeat(2048);
        let source = format!("```mermaid\n{code}```\nTail");
        let updated = format!("{source} continued");
        let initial = ["mermaid", "tex", "latex", "svg"].map(str::to_owned);
        let reordered = ["svg", "latex", "mermaid", "tex", "latex"].map(str::to_owned);
        let mut document = Document::default();
        let first = document.render(&source, &initial).unwrap();
        let actual = document.render(&updated, &reordered).unwrap();
        assert_eq!(first["children"][0], actual["children"][0]);
        assert_eq!(
            actual,
            Document::default().render(&updated, &reordered).unwrap()
        );
        assert_eq!(document.parsed_bytes, "\nTail continued".len());
    }

    #[test]
    fn a_wide_stable_markdown_column_keeps_only_visible_child_slots() {
        let initial = "~~~rust\nlet _ = 1;\n~~~\n\n".repeat(2049);
        let input = test_input(&initial);
        let mut document = Document::default();
        let first = document.render_shared(&input).unwrap();
        let repeated = document.render_shared(&input).unwrap();
        let children = document.unchanged_children.as_ref().unwrap();
        assert_eq!(children.len(), 2049);
        assert_eq!(serde_json::to_vec(&first).unwrap(), serde_json::to_vec(&repeated).unwrap());
        assert_eq!(children.capacity(), children.len(), "unused child slots");
    }

    #[test]
    fn repeated_rich_snapshot_keeps_the_visible_child_list() {
        let initial = "~~~rust\nlet _ = 1;\n~~~\n\n".repeat(768);
        let input = test_input(&initial);
        let mut document = Document::default();
        let expected = serde_json::to_vec(&document.render_shared(&input).unwrap()).unwrap();
        // Let the first idle redraw establish the immutable child list.
        assert_eq!(serde_json::to_vec(&document.render_shared(&input).unwrap()).unwrap(), expected);
        let built = document.column_builds.get();
        for _ in 0..32 {
            let repeated = document.render_shared(&input).unwrap();
            assert_eq!(serde_json::to_vec(&repeated).unwrap(), expected);
        }
        let rebuilds = document.column_builds.get() - built;
        assert_eq!(rebuilds, 0, "reassembled a 768-child column on stable input");
        let changed = test_input(&format!("{initial}A new tail."));
        let actual = serde_json::to_vec(&document.render_shared(&changed).unwrap()).unwrap();
        assert_ne!(actual, expected);
        assert_eq!(actual, serde_json::to_vec(&Document::default().render_shared(&changed).unwrap()).unwrap());
    }

    #[test]
    fn equivalent_registry_reorder_keeps_closed_fence_prefix_mounted() {
        let before_languages = ["svg", "tex", "latex", "mermaid", "svg"].map(str::to_owned);
        let after_languages = ["latex", "mermaid", "svg", "tex"].map(str::to_owned);
        let initial = format!(
            "~~~svg\n{}~~~\n\nMath is $x$.\n\nTail",
            "content for the closed figure 🧪\n".repeat(2048)
        );
        let mut doc = Document::default();
        doc.render(&initial, &before_languages).unwrap();
        assert!(doc.prefix.bytes > 64 * 1024);
        let previous = Arc::clone(doc.segments[0].node().unwrap());
        let edited = format!("{initial} grows");
        let actual = doc.render(&edited, &after_languages).unwrap();
        assert_eq!(actual, Document::default().render(&edited, &after_languages).unwrap());
        assert!(
            doc.parsed_bytes < 64, "equivalent registrations reparsed {} bytes",
            doc.parsed_bytes
        );
        assert!(Arc::ptr_eq(&previous, doc.segments[0].node().unwrap()));
        assert_eq!(doc.languages, after_languages);

        let removed_svg = ["mermaid", "latex", "tex"].map(str::to_owned);
        let actual = doc.render(&edited, &removed_svg).unwrap();
        assert_eq!(actual, Document::default().render(&edited, &removed_svg).unwrap());
        assert!(!Arc::ptr_eq(&previous, doc.segments[0].node().unwrap()));
        assert_eq!(doc.parsed_bytes, edited.len());
    }

    #[test]
    fn changed_source_retains_equal_language_allocations() {
        let languages = ["md", "markdown", "mermaid", "json-render", "svg"].map(str::to_owned);
        let mut document = Document::default();
        document
            .render("~~~svg\nx\n~~~\nНачало", &languages)
            .unwrap();
        let retained = document.languages.as_ptr();
        let names: Vec<_> = document
            .languages
            .iter()
            .map(|name| name.as_ptr())
            .collect();

        let edited = "~~~svg\ny\n~~~\nНачало и **продолжение** 🧪";
        let same_languages = languages.clone();
        let warm = document.render(edited, &same_languages).unwrap();
        let cold = Document::default().render(edited, &languages).unwrap();
        assert_eq!(warm.to_string(), cold.to_string());
        assert_eq!(document.parsed_bytes, edited.len());
        assert_eq!(document.languages.as_ptr(), retained);
        assert!(
            document
                .languages
                .iter()
                .map(|name| name.as_ptr())
                .eq(names)
        );
    }

    #[test]
    fn root_code_and_streaming_transitions_do_not_hit_prose_reuse() {
        let languages = vec!["mermaid".into()];
        let mut document = Document::default();
        for source in [
            "До",
            "До\n\n```mermaid\nА-->Б",
            "До\n\n```mermaid\nА-->Б\n```",
            "До\n\n```mermaid\nА-->Б\n``` больше не закрытие",
            "```mermaid\nА-->Б\n```",
            "    indented code",
            "Снова только абзац",
        ] {
            let result = document.render(source, &languages).unwrap();
            assert_eq!(document.parsed_bytes, source.len());
            assert_eq!(
                result,
                Document::default().render(source, &languages).unwrap()
            );
            let prose_only =
                document.segments.len() == 1 && document.segments[0].prose_source() == Some(source);
            assert_eq!(document.render(source, &languages).unwrap(), result);
            assert_eq!(
                document.parsed_bytes,
                if prose_only { 0 } else { source.len() }
            );
        }
    }

    #[test]
    fn math_and_literal_markdown_transitions_revalidate_after_prose_noop() {
        let languages = vec![
            "mermaid".into(),
            "latex".into(),
            "tex".into(),
            "md".into(),
            "markdown".into(),
        ];
        let mut document = Document::default();
        for (source, has_content) in [
            ("Before", false),
            ("$$\nx^2", false),
            ("$$\nx^2\n$$", true),
            ("$$\nx^2\n$$ invalid", false),
            ("```md\n# Literal heading\n```", false),
            (
                "````markdown\n```mermaid\nА-->Б\n```\n\n$$\nx^2\n$$\n````",
                false,
            ),
            ("After\n\n- [x] semantic checkbox", false),
        ] {
            // These closing fences end at EOF: no immutable line prefix can
            // hide a false no-op when a closer or a literal example changes.
            let root = document.render(source, &languages).unwrap();
            assert_eq!(document.parsed_bytes, source.len());
            assert_eq!(
                root,
                Document::default().render(source, &languages).unwrap()
            );
            assert_eq!(
                root["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|node| node["type"] == "content"),
                has_content,
            );
            let prose_only =
                document.segments.len() == 1 && document.segments[0].prose_source() == Some(source);
            document.parsed_bytes = usize::MAX;
            assert_eq!(document.render(source, &languages).unwrap(), root);
            assert_eq!(
                document.parsed_bytes,
                if prose_only { 0 } else { source.len() }
            );
        }
    }

    #[test]
    fn gfm_keeps_cyrillic_heading_styles_lists_table_and_links() {
        let output = html(
            "# Привет 🦀\n\n**жирный** и *курсив*, ~~старый~~, `x < 2`\n\n- один\n- два\n\n| А | Б |\n| - | - |\n| 1 | 2 |\n\n[ссылка](https://example.com)",
        );
        for fragment in [
            "<h1>Привет 🦀</h1>",
            "<strong>жирный</strong>",
            "<em>курсив</em>",
            "<del>старый</del>",
            "<code>x &lt; 2</code>",
            "<ul>",
            "<table>",
            "href=\"https://example.com\"",
        ] {
            assert!(output.contains(fragment), "{fragment}: {output}");
        }
    }

    #[test]
    fn task_status_survives_as_semantic_native_checkboxes() {
        let output = html("- [x] готово\n- [ ] осталось");
        assert!(
            output.contains("<input type=\"checkbox\" disabled=\"\" checked=\"\" /> готово"),
            "{output}"
        );
        assert!(
            output.contains("<input type=\"checkbox\" disabled=\"\" /> осталось"),
            "{output}"
        );
        assert!(!output.contains('☑') && !output.contains('☐'));
    }

    #[test]
    fn registered_closed_fences_route_exact_unicode_source_and_unknown_code_stays_native() {
        let output = render(
            "До\n\n```mermaid\nflowchart LR\n А-->Б\n```\n\n```rust\nlet x = \"<>&\";\n```\n\n```mermaid\nunfinished",
        );
        let children = output["children"].as_array().unwrap();
        let visual = children
            .iter()
            .find(|node| node["type"] == "content")
            .unwrap();
        assert_eq!(visual["source"], "flowchart LR\n А-->Б\n");
        let codes = children
            .iter()
            .filter(|node| node["type"] == "code")
            .collect::<Vec<_>>();
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0]["text"], "let x = \"<>&\";\n");
        assert_eq!(codes[1]["text"], "unfinished");
    }

    #[test]
    fn nested_or_invalid_closing_fences_are_not_routed() {
        for source in [
            "> ```mermaid\n> x\n> ```",
            "- item\n\n  ```mermaid\n  x\n  ```",
            "```mermaid\nx\n``` invalid",
        ] {
            assert!(
                render(source)["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|node| node["type"] != "content")
            );
        }
    }

    #[test]
    fn append_keeps_finished_child_identity_and_updates_only_tail() {
        let mut document = Document::default();
        let before = "```mermaid\nflowchart LR\n A-->B\n```\n\nначало";
        let first = document.render(before, &["mermaid".into()]).unwrap();
        let second = document
            .render(&format!("{before} продолжение"), &["mermaid".into()])
            .unwrap();
        assert_eq!(first["children"][0], second["children"][0]);
        assert_eq!(first["children"][1]["id"], second["children"][1]["id"]);
        assert!(
            second["children"][1]["html"]
                .as_str()
                .unwrap()
                .contains("начало продолжение")
        );
        let disabled = document.render(before, &[]).unwrap();
        assert_eq!(disabled["children"][0]["type"], "code");
    }

    #[test]
    fn adjacent_fences_have_one_gap_without_discarding_streaming_segments() {
        let languages = vec!["mermaid".into(), "md".into()];
        for separator in ["\n", "\n\n", "\r\n\r\n", "\n \t\n\n"] {
            let first = "```rust\nfn main() {}\n```\n";
            let second = format!("{first}{separator}```md\n# Literal\n```\n");
            let third = format!("{second}{separator}```mermaid\nA-->B\n```\n");
            let mut document = Document::default();
            let initial = document.render(first, &languages).unwrap();
            for (source, count) in [
                (first.to_owned(), 1),
                (format!("{first}{separator}"), 1),
                (second, 2),
                (third.clone(), 3),
                (format!("{third}\nХвост"), 4),
            ] {
                let result = document.render(&source, &languages).unwrap();
                assert_eq!(result["gap"], "medium");
                let children = result["children"].as_array().unwrap();
                assert_eq!(children.len(), count, "{source:?}: {result}");
                assert_eq!(children[0], initial["children"][0]);
                assert_eq!(
                    result,
                    Document::default().render(&source, &languages).unwrap()
                );
            }
            // Empty prose still contributes to retained-prefix indices, even
            // though only the three fences and visible tail reach the UI.
            assert!(document.prefix.segments > 3);
            assert!(document.segments.len() > 4);
            assert!(document.parsed_bytes < 32);
        }
    }

    #[test]
    fn empty_prose_emits_no_gap_child_but_remains_available_for_exact_reuse() {
        for source in ["", " \t\n\r\n", "[api]: https://example.com\n"] {
            let mut document = Document::default();
            let first = document.render(source, &[]).unwrap();
            assert_eq!(first["gap"], "medium");
            assert_eq!(first["children"], json!([]));
            assert_eq!(document.segments.len(), 1);
            assert_eq!(document.segments[0].prose_source(), Some(source));
            assert!(document.segments[0].node().is_none());
            assert_eq!(document.render(source, &[]).unwrap(), first);
            assert_eq!(document.parsed_bytes, 0);
        }
    }

    #[test]
    fn large_finished_source_is_not_reparsed_during_tail_streaming() {
        let languages = vec!["mermaid".into()];
        let source = format!("```mermaid\n{}\n```\n\nХвост", " А-->Б\n".repeat(10_000));
        let mut document = Document::default();
        document.render(&source, &languages).unwrap();
        let next = format!("{source} продолжается\n\n```rust\nfn main() {{}}\n```\n");
        let incremental = document.render(&next, &languages).unwrap();
        assert!(
            document.parsed_bytes < 128,
            "parsed {} bytes",
            document.parsed_bytes
        );
        assert_eq!(
            incremental,
            Document::default().render(&next, &languages).unwrap()
        );
        let edited = next.replace("А-->Б", "А-->В");
        assert_eq!(
            document.render(&edited, &languages).unwrap(),
            Document::default().render(&edited, &languages).unwrap()
        );
        assert_eq!(document.parsed_bytes, edited.len());
    }

    fn all_html(root: &Value) -> String {
        root["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|node| node["html"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_single_line_reference_label_is_not_normalized_twice() {
        let mut document = Document::default();
        for ending in ["\n", "\r", "\r\n"] {
            let fence = format!("{ending}{ending}~~~text{ending}x{ending}~~~{ending}{ending}");
            let reads = "[F][red green blue] [I][redgreenblue]";
            let first = format!("[red green blue]: /first{fence}{reads}");
            let last = format!("[red green blue]: /last{fence}{reads}");
            let duplicate =
                format!("[red green blue]: /first{ending}[red green blue]: /second{fence}{reads}");
            let removed = format!("{fence}{reads}");
            for (text, expected) in [
                (&first, Some("/first")),
                (&duplicate, Some("/first")),
                (&last, Some("/last")),
                (&removed, None),
                (&first, Some("/first")),
            ] {
                let warm = document.render(text, &[]).unwrap();
                assert_eq!(warm, Document::default().render(text, &[]).unwrap());
                let html = all_html(&warm);
                let direct =
                    markdown::to_html_with_options(text, &markdown::Options::gfm()).unwrap();
                assert!(!html.contains(">I</a>"), "{html}");
                assert!(!direct.contains(">I</a>"), "{direct}");
                if let Some(target) = expected {
                    let link = format!("<a href=\"{target}\">F</a>");
                    assert!(direct.contains(&link) && html.contains(&link), "{html}");
                } else {
                    assert!(!html.contains(">F</a>"), "{html}");
                }
            }
        }
    }

    #[test]
    fn references_before_and_after_fences_share_the_whole_document_scope() {
        let fence = "\n\n```rust\nfn main() {}\n```\n\n";
        for source in [
            format!("Ссылка [docs][api].{fence}[api]: https://example.com/api"),
            format!("[api]: https://example.com/api{fence}Ссылка [docs][api]."),
        ] {
            let result = render(&source);
            let html = all_html(&result);
            assert!(
                html.contains("href=\"https://example.com/api\">docs</a>"),
                "{html}"
            );
            assert!(!html.contains("[api]:"), "{html}");
            assert_eq!(
                result["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|node| node["type"] == "code")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn streamed_definitions_invalidate_reference_prose_without_reparsing_finished_code() {
        let mut document = Document::default();
        let source = format!(
            "Ссылка [docs][api].\n\n```rust\n{}\n```\n\n",
            "fn main() {}\n".repeat(10_000)
        );
        let initial = document.render(&source, &[]).unwrap();
        assert!(!all_html(&initial).contains("href="));
        let defined = format!("{source}[api]: https://example.com/first \"API\"\n");
        let first = document.render(&defined, &[]).unwrap();
        assert!(all_html(&first).contains("href=\"https://example.com/first\" title=\"API\""));
        assert_eq!(initial["children"][1], first["children"][1]);
        assert!(document.parsed_bytes < 128);
        let edited = defined.replace("example.com/first", "example.com/second");
        let second = document.render(&edited, &[]).unwrap();
        assert!(all_html(&second).contains("href=\"https://example.com/second\""));
        assert!(!all_html(&second).contains("example.com/first"));
        assert!(document.parsed_bytes < 128);
        assert_eq!(second, Document::default().render(&edited, &[]).unwrap());
        // A second finished block advances the prefix past the definition.
        // Later references must still use its retained document-wide table.
        let finished = format!("{edited}\n```rust\nlet tail = 1;\n```\n\n");
        document.render(&finished, &[]).unwrap();
        let last = format!("{finished}Ещё [docs][api].");
        let result = document.render(&last, &[]).unwrap();
        assert_eq!(
            all_html(&result)
                .matches("href=\"https://example.com/second\"")
                .count(),
            2
        );
        assert!(document.parsed_bytes < 128);
        assert_eq!(result, Document::default().render(&last, &[]).unwrap());
    }

    #[test]
    fn reference_table_updates_long_and_short_prose_around_closed_code() {
        let prefix = format!(
            "{} [doc].\n\n```text\ncode\n```\n\n[doc].\n\n```text\nother\n```\n\n",
            "Длинный префикс. ".repeat(100)
        );
        let first = format!("{prefix}[doc]: /old\n");
        let last = format!("{prefix}[doc]: /new\n");
        let mut document = Document::default();
        assert_eq!(
            all_html(&document.render(&first, &[]).unwrap())
                .matches("href=\"/old\"")
                .count(),
            2
        );
        let updated = document.render(&last, &[]).unwrap();
        assert_eq!(all_html(&updated).matches("href=\"/new\"").count(), 2);
        assert!(!all_html(&updated).contains("/old"));
        assert_eq!(updated, Document::default().render(&last, &[]).unwrap());
    }

    #[test]
    fn references_preserve_first_definition_titles_and_container_definitions() {
        let source = "[api]: https://example.com/first?x=1&y=2 \"A & B\"\n\n```rust\n// [api]: https://invalid.example\n```\n\n[docs][api]\n\n[api]: https://example.com/second\n\n> [nested]: https://example.com/nested\n\n[nested]";
        let result = all_html(&render(source));
        assert!(
            result.contains("href=\"https://example.com/first?x=1&amp;y=2\" title=\"A &amp; B\""),
            "{result}"
        );
        assert!(!result.contains("example.com/second"), "{result}");
        assert!(
            result.contains("href=\"https://example.com/nested\""),
            "{result}"
        );
    }

    #[test]
    fn closing_at_eof_is_revalidated_when_append_changes_the_line() {
        let languages = vec!["mermaid".into()];
        let mut document = Document::default();
        let before = "```mermaid\nА-->Б\n```";
        assert_eq!(
            document.render(before, &languages).unwrap()["children"][0]["type"],
            "content"
        );
        let after = format!("{before} больше не закрытие");
        assert_eq!(
            document.render(&after, &languages).unwrap()["children"][0]["type"],
            "code"
        );
    }

    #[test]
    fn longer_fence_and_crlf_preserve_inner_source() {
        let output = render("~~~~mermaid\r\n```inner\r\nА\r\n```\r\n~~~~\r\n");
        assert_eq!(output["children"][0]["source"], "```inner\r\nА\r\n```\r\n");
    }

    #[test]
    fn conventional_display_math_routes_exact_cyrillic_source_to_registered_renderer() {
        let formula = "\\text{Настроение} =\n\\frac{\\text{кофе} + \\text{интересные задачи}}\n{1 + \\text{количество багов}}\n";
        let source = format!("### Формула настроения\n\n$$\n{formula}$$\n\nПосле");
        for language in ["latex", "tex"] {
            let root = Document::default()
                .render(&source, &[language.into()])
                .unwrap();
            assert_eq!(root["children"][1]["type"], "content");
            assert_eq!(root["children"][1]["language"], language);
            assert_eq!(root["children"][1]["source"], formula);
            assert!(
                root["children"][0]["html"]
                    .as_str()
                    .unwrap()
                    .contains("Формула настроения")
            );
            assert_eq!(root["children"][2]["html"], "<p>После</p>");
        }
        let fallback = Document::default().render(&source, &[]).unwrap();
        assert_eq!(fallback["children"][1]["type"], "code");
        assert_eq!(fallback["children"][1]["text"], formula);
        assert_eq!(fallback["children"][1]["embedded"], true);
    }

    #[test]
    fn one_language_policy_routes_inline_and_display_math_but_not_markdown_examples() {
        let source = "До $x$.\n\n$$\ny\n$$\n\n```markdown\nФормула: $z$\n```";
        let mut doc = Document::default();
        for (names, expected) in [
            (&["tex", "markdown"][..], "tex"),
            (&["tex", "latex", "markdown"][..], "latex"),
            (&["latex", "tex", "markdown"][..], "latex"),
        ] {
            let languages = names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>();
            let root = doc.render(source, &languages).unwrap();
            assert_eq!(root["children"][0]["inlines"][0]["language"], expected);
            assert_eq!(root["children"][1]["type"], "content");
            assert_eq!(root["children"][1]["language"], expected);
            assert_eq!(root["children"][2]["type"], "code");
        }
        let fallback = doc.render(source, &["markdown".into()]).unwrap();
        assert!(fallback["children"][0].get("inlines").is_none());
        assert_eq!(fallback["children"][1]["type"], "code");
        assert_eq!(fallback["children"][1]["language"], "latex");
    }

    #[test]
    fn incomplete_math_and_dollars_in_code_are_not_visualizations() {
        let languages = vec!["latex".into()];
        for source in [
            "$$\n\\frac{1}{",
            "$$\nx\n$$ invalid",
            "$$\nx\n$",
            "The price is $5 and `$$` is literal.",
            "> $$\n> x\n> $$",
            "```text\n$$\nx\n$$\n```",
            "    $$\n    x\n    $$",
        ] {
            let root = Document::default().render(source, &languages).unwrap();
            assert!(
                root["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|node| node["type"] != "content"),
                "{source}: {root}"
            );
        }
        let root = Document::default()
            .render("$$\n\\frac{1}{", &languages)
            .unwrap();
        assert!(root["children"][0]["html"].as_str().unwrap().contains("$$"));
    }

    #[test]
    fn completed_math_reuses_prefix_and_revalidates_eof_closer() {
        let languages = vec!["latex".into()];
        let mut document = Document::default();
        let source = "$$$\r\n\\text{кофе} + 1\r\n$$$\r\n\r\nХвост";
        let before = document.render(source, &languages).unwrap();
        assert_eq!(before["children"][0]["source"], "\\text{кофе} + 1\r\n");
        let appended = format!("{source} дальше");
        let after = document.render(&appended, &languages).unwrap();
        assert_eq!(before["children"][0], after["children"][0]);
        assert!(document.parsed_bytes < appended.len());
        assert_eq!(
            after,
            Document::default().render(&appended, &languages).unwrap()
        );
        let eof = "$$\nx\n$$";
        assert_eq!(
            document.render(eof, &languages).unwrap()["children"][0]["type"],
            "content"
        );
        let changed = format!("{eof} invalid");
        assert!(
            document.render(&changed, &languages).unwrap()["children"]
                .as_array()
                .unwrap()
                .iter()
                .all(|node| node["type"] != "content")
        );
    }

    #[test]
    fn fenced_markdown_stays_literal_through_streamed_prose_and_definition_updates() {
        let table = "| Игрок | Монеты |\n|---|---|\n| Аня | 100 |\n| Боб | 50 |\n";
        let languages = vec!["md".into(), "markdown".into()];
        let source = format!("Таблица\n\n```md\n{table}```\n");
        let mut document = Document::default();
        let first = document.render(&source, &languages).unwrap();
        assert!(!all_html(&first).contains("<table>"));
        let child = &first["children"][1];
        assert_eq!(child["type"], "code");
        assert_eq!(child["language"], "md");
        assert_eq!(child["text"], table);
        for suffix in [
            "Хвост",
            "Хвост дописан\n\nДалее",
            "Хвост [docs][api]\n\n[api]: https://example.com",
        ] {
            let streamed = format!("{source}\n{suffix}");
            let updated = document.render(&streamed, &languages).unwrap();
            assert_eq!(updated["children"][1], *child);
            assert!(!all_html(&updated).contains("<table>"));
            assert_eq!(
                updated["children"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|node| node["type"] == "code")
                    .count(),
                1
            );
            assert_eq!(
                updated,
                Document::default().render(&streamed, &languages).unwrap()
            );
        }
    }

    #[test]
    fn separate_authored_markdown_examples_are_preserved_without_heuristic_deduplication() {
        let table = "| Игрок | Монеты |\n|---|---|\n| Аня | 100 |\n| Боб | 50 |\n";
        let languages = vec!["md".into()];
        let source = format!("```md\n{table}```\n\n{table}");
        let root = Document::default().render(&source, &languages).unwrap();
        assert_eq!(root["children"][0]["type"], "code");
        assert_eq!(root["children"][0]["text"], table);
        assert_eq!(all_html(&root).matches("<table>").count(), 1);
        let repeated = Document::default()
            .render(&format!("{table}\n{table}"), &languages)
            .unwrap();
        assert_eq!(all_html(&repeated).matches("<table>").count(), 2);
    }

    #[test]
    fn outer_markdown_example_never_starts_its_inner_renderers() {
        let languages = vec![
            "md".into(),
            "markdown".into(),
            "mermaid".into(),
            "latex".into(),
        ];
        for language in ["md", "markdown", "MD"] {
            let body = "```mermaid\nA-->B\n```\n\n$$\nx^2\n$$\n";
            let source = format!("````{language}\n{body}````\n");
            let root = Document::default().render(&source, &languages).unwrap();
            let children = root["children"].as_array().unwrap();
            assert_eq!(children[0]["type"], "code");
            assert_eq!(children[0]["text"], body);
            assert!(children.iter().all(|node| node["type"] != "content"));
        }
        // Bare documents and other fenced visualization languages still render.
        let source = "| A | B |\n|---|---|\n| 1 | 2 |\n\n```mermaid\nA-->B\n```\n";
        let root = Document::default().render(source, &languages).unwrap();
        assert_eq!(all_html(&root).matches("<table>").count(), 1);
        assert_eq!(root["children"][1]["type"], "content");
        assert_eq!(root["children"][1]["language"], "mermaid");
    }

    #[test]
    fn inline_math_streaming_retains_finished_prose_and_invalidates_provider_policy() {
        let languages = vec!["latex".into()];
        let mut document = Document::default();
        let before = "Энергия $E=mc^2$.\n\n```rust\nfn main() {}\n```\n\nХвост $x";
        let first = document.render(before, &languages).unwrap();
        assert_eq!(first["children"][0]["inlines"][0]["source"], "E=mc^2");
        assert!(first["children"][2].get("inlines").is_none());
        let after = format!("{before}^2$.");
        let second = document.render(&after, &languages).unwrap();
        assert_eq!(first["children"][0], second["children"][0]);
        assert_eq!(first["children"][1], second["children"][1]);
        assert_eq!(second["children"][2]["inlines"][0]["source"], "x^2");
        assert!(document.parsed_bytes < 32);
        assert_eq!(
            second,
            Document::default().render(&after, &languages).unwrap()
        );
        let disabled = document.render(&after, &[]).unwrap();
        assert!(disabled["children"][0].get("inlines").is_none());
        assert!(disabled["children"][2].get("inlines").is_none());
        assert!(
            disabled["children"][0]["html"]
                .as_str()
                .unwrap()
                .contains("$E=mc^2$")
        );
    }
}
