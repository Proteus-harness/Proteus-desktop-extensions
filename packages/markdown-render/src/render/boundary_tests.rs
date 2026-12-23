use super::{Document, Value};

fn compare_after_edit(before: &str, after: &str, languages: &[String]) -> (Value, usize, usize) {
    let mut document = Document::default();
    document.render(before, languages).unwrap();
    let boundary = document.prefix.bytes;
    assert!(boundary > 0, "initial source must cache a closed line");
    let warm = document.render(after, languages).unwrap();
    let cold = Document::default().render(after, languages).unwrap();
    assert_eq!(warm, cold, "before={before:?}, after={after:?}");
    (warm, document.parsed_bytes, boundary)
}

#[test]
fn code_fence_line_edits_revalidate_claimed_unclaimed_and_literal_blocks() {
    let languages = vec!["mermaid".into(), "md".into()];
    for (opening, closing) in [("```mermaid", "```"), ("~~~rust", "~~~"), ("```md", "```")] {
        for ending in ["\n", "\r\n"] {
            let prefix = format!("{opening}{ending}А-->Б{ending}{closing}");
            let before = format!("{prefix}{ending}Tail");
            // Whitespace is still a valid closer, but must conservatively
            // reparse rather than reuse a boundary whose next byte changed.
            for inserted in [" invalid", " 🦀", "\t"] {
                let after = format!("{prefix}{inserted}{ending}Tail");
                let (_, parsed, _) = compare_after_edit(&before, &after, &languages);
                assert_eq!(parsed, after.len());
            }
        }
    }
}

#[test]
fn math_closing_line_edits_use_the_same_boundary_rule() {
    let languages = vec!["latex".into()];
    for marker in ["$$", "$$$"] {
        for ending in ["\n", "\r\n"] {
            let prefix = format!("{marker}{ending}x^2{ending}{marker}");
            let before = format!("{prefix}{ending}Tail");
            for inserted in [" invalid", "\t"] {
                let after = format!("{prefix}{inserted}{ending}Tail");
                let (_, parsed, _) = compare_after_edit(&before, &after, &languages);
                assert_eq!(parsed, after.len());
            }
        }
    }
}

#[test]
fn deleting_the_terminator_revalidates_and_restoring_it_reenables_prefix_reuse() {
    let languages = vec!["mermaid".into(), "latex".into()];
    for (opening, closing) in [("```mermaid", "```"), ("$$", "$$")] {
        for ending in ["\n", "\r\n"] {
            let eof = format!("{opening}\nA\n{closing}");
            let terminated = format!("{eof}{ending}");
            let mut document = Document::default();
            document.render(&terminated, &languages).unwrap();
            assert!(document.prefix.bytes > 0);

            let at_eof = document.render(&eof, &languages).unwrap();
            assert_eq!(
                at_eof,
                Document::default().render(&eof, &languages).unwrap()
            );
            assert_eq!(document.parsed_bytes, eof.len());
            assert_eq!(document.prefix.bytes, 0);

            let restored = document.render(&terminated, &languages).unwrap();
            assert_eq!(
                restored,
                Document::default().render(&terminated, &languages).unwrap()
            );
            assert_eq!(document.parsed_bytes, terminated.len());
            let boundary = document.prefix.bytes;
            assert!(boundary > 0);

            let appended = format!("{terminated}Tail 🦀");
            let warm = document.render(&appended, &languages).unwrap();
            assert_eq!(
                warm,
                Document::default().render(&appended, &languages).unwrap()
            );
            assert_eq!(document.parsed_bytes, appended.len() - boundary);
        }
    }
}

#[test]
fn retained_line_endings_keep_incremental_reuse_including_crlf_edits() {
    let languages = vec!["mermaid".into(), "latex".into()];
    for (opening, closing) in [("```mermaid", "```"), ("$$", "$$")] {
        let prefix = format!("{opening}\nA\n{closing}");
        for (old_tail, new_tail) in [
            ("\n", "\nTail"),
            ("\r\n", "\r\nTail"),
            ("\n", "\r\nTail"),
            ("\r\n", "\nTail"),
            // Removing/replacing only LF retains CR as a line terminator.
            // The newly parsed suffix, not the guard, determines its content.
            ("\r\n", "\rTail\n"),
        ] {
            let before = format!("{prefix}{old_tail}");
            let after = format!("{prefix}{new_tail}");
            let (_, parsed, boundary) = compare_after_edit(&before, &after, &languages);
            assert_eq!(parsed, after.len() - boundary);
        }
    }
}

#[test]
fn several_new_fences_retain_only_the_last_terminated_boundary() {
    let languages = vec!["mermaid".into(), "latex".into()];
    let mut document = Document::default();
    let base = "[a]: /a\n\n```mermaid\nα\n```\n";
    document.render(base, &languages).unwrap();
    let first = document.prefix.bytes;

    // Two new, terminated fences, then a closer at EOF (not cacheable yet).
    let prefix = format!("{base}\n[b]: /b\n\n~~~rust\nx\n~~~\r\n\r\n$$\ny\n$$");
    let edited = format!("{prefix}\r\n\r\n[c]: /c\n\n```md\nliteral\n```");
    let warm = document.render(&edited, &languages).unwrap();
    assert_eq!(
        warm,
        Document::default().render(&edited, &languages).unwrap()
    );
    assert_eq!(document.parsed_bytes, edited.len() - first);
    assert_eq!(document.prefix.bytes, prefix.len());
    assert_eq!(document.prefix.blocks, 3);
    assert_eq!(
        &document.definitions[..document.prefix.definition_bytes],
        "[a]: </a>\n[b]: </b>\n"
    );

    let appended = format!("{edited}\n\n[a] [b] [c]");
    let warm = document.render(&appended, &languages).unwrap();
    assert_eq!(
        warm,
        Document::default().render(&appended, &languages).unwrap()
    );
    assert_eq!(document.parsed_bytes, appended.len() - prefix.len());
    assert_eq!(document.prefix.bytes, edited.len());
    assert_eq!(
        &document.definitions[..document.prefix.definition_bytes],
        "[a]: </a>\n[b]: </b>\n[c]: </c>\n"
    );
}

#[test]
fn canonical_header_discards_prose_and_replaces_only_the_unverified_tail() {
    let mut doc = Document::default();
    let prefix = "[a]: /α\n\n~~~rust\nx\n~~~\n";
    for target in ["/first", "/other", "/β", "/first"] {
        let source = format!("{prefix}\n[b]: {target}\n\n[a] [b] {}", "x".repeat(8192));
        let warm = doc.render(&source, &[]).unwrap();
        assert_eq!(warm, Document::default().render(&source, &[]).unwrap());
        assert_eq!(doc.definitions, format!("[a]: </α>\n[b]: <{target}>\n"));
        assert!(doc.definitions.capacity() < 8192);
    }
}

#[test]
fn repeated_appends_keep_the_completed_segment_buffer_in_place() {
    let mut source = "```rust\nlet n = 1;\n```\n".repeat(400);
    source.push_str("Tail");
    let mut document = Document::default();
    document
        .render_shared(&super::test_input(&source), std::iter::empty())
        .unwrap();
    let prefix = document.prefix.bytes;
    assert_eq!(document.prefix.segments, 799);
    let storage = document.segments.as_ptr();

    for _ in 0..32 {
        source.push_str(" word");
        document
            .render_shared(&super::test_input(&source), std::iter::empty())
            .unwrap();
        assert_eq!(document.segments.as_ptr(), storage);
        assert_eq!(document.parsed_bytes, source.len() - prefix);
    }
    assert_eq!(
        serde_json::to_value(document.root()).unwrap(),
        Document::default().render(&source, &[]).unwrap(),
    );
}

#[test]
fn prose_cut_revalidates_a_completed_table_or_shifted_line() {
    for ending in ["\n", "\r\n", "\r"] {
        let prefix = format!("{}{ending}{ending}", "Длинный абзац. ".repeat(100));
        let header = format!("{prefix}| A | B |{ending}");
        let table = format!("{header}| - | - |{ending}| 1 | 2 |{ending}");
        let (root, parsed, _) = compare_after_edit(&header, &table, &[]);
        assert_eq!(parsed, table.len());
        assert_eq!(root["children"].as_array().unwrap().len(), 1);
        assert!(
            root["children"][0]["html"]
                .as_str()
                .unwrap()
                .contains("<table>")
        );

        let before = format!("{prefix}Tail");
        let after = format!("{prefix}{ending}Tail");
        let (_, parsed, _) = compare_after_edit(&before, &after, &[]);
        assert_eq!(parsed, after.len());
    }
}

#[test]
fn an_interior_bom_at_a_prose_cut_is_not_a_document_bom() {
    for ending in ["\n", "\r\n", "\r"] {
        let prefix = format!(
            "{}{ending}{ending}",
            "Long formatted **text** [late]. ".repeat(64).trim_end()
        );
        let source = format!("{prefix}\u{feff}### Heading{ending}[late]: /late-reference");
        let mut document = Document::default();
        let first = document.render(&source, &[]).unwrap();
        assert_eq!(document.prefix.bytes, prefix.len());
        assert!(
            !first["children"][0]["html"]
                .as_str()
                .unwrap()
                .contains("/late-reference")
        );
        assert_eq!(document.render(&source, &[]).unwrap(), first);
        assert_eq!(document.parsed_bytes, source.len());
        let appended = format!("{source}{ending}{ending}More [late]");
        assert_eq!(
            document.render(&appended, &[]).unwrap(),
            Document::default().render(&appended, &[]).unwrap()
        );

        // A BOM at the original document start does not block an unrelated
        // retained cut whose tail really starts with an ordinary paragraph.
        let initial_bom = format!("\u{feff}{prefix}Tail");
        let mut ordinary = Document::default();
        let first = ordinary.render(&initial_bom, &[]).unwrap();
        assert_eq!(ordinary.prefix.bytes, initial_bom.len() - "Tail".len());
        assert_eq!(ordinary.render(&initial_bom, &[]).unwrap(), first);
        assert_eq!(ordinary.parsed_bytes, "Tail".len());
    }
}

#[test]
fn removing_the_last_footnote_restores_cuts_before_retained_blocks() {
    let languages = vec!["latex".into()];
    let paragraph = format!("{}{}\n\n", "$ab$ ".repeat(256), "x".repeat(254));
    let source = format!("{paragraph}$b$\n\n~~~rust\nx\n~~~\n\nTail");
    let note = format!("{source} [^n]\n\n[^n]: note");
    let (warm, _, _) = compare_after_edit(&note, &source, &languages);
    assert_eq!(warm["children"][1]["inlines"][0]["source"], "b");
}

#[test]
fn only_deferred_cuts_in_the_verified_prefix_require_rerouting() {
    let fence = "~~~rust\nx\n~~~";
    let long = "x".repeat(1600);
    let split = format!("{long}\n\nSecond");
    for prefix in [fence.to_owned(), format!("{long}\n\n{fence}")] {
        let after = format!("{prefix}\n\n{split}");
        let before = format!("{after} [^n]\n\n[^n]: note");
        let (_, parsed, boundary) = compare_after_edit(&before, &after, &[]);
        assert_eq!(parsed, after.len() - boundary);
    }
    let mut doc = Document::default();
    let prefix = format!("{split}\n\n{fence}");
    let note = "\n\nTail [^n]\n\n[^n]: note";
    doc.render(&format!("{prefix}{note}"), &[]).unwrap();
    let extended = format!("{prefix}\n\n{fence}");
    doc.render(&format!("{extended}{note}"), &[]).unwrap();
    assert_eq!(doc.parsed_bytes, extended.len() + note.len() - prefix.len());
    let removed = format!("{extended}\n\nTail");
    assert_eq!(
        doc.render(&removed, &[]).unwrap(),
        Document::default().render(&removed, &[]).unwrap()
    );
}

#[test]
fn footnote_scan_checks_only_unverified_bytes_and_crossing_markers() {
    use super::Prefix;

    for source in [
        "",
        "🦀[-^東京]",
        "🦀[^α] [^β]",
        "α
[body]
[^note]: answer",
        "[^",
        "[",
        "prefix [^ tail [^",
    ] {
        for boundary in source
            .char_indices()
            .map(|(at, _)| at)
            .chain([source.len()])
        {
            let prefix = Prefix {
                bytes: boundary,
                first_footnote: source[..boundary].find("[^"),
                ..Prefix::default()
            };
            assert_eq!(prefix.find_footnote(source), source.find("[^"));
            assert!(
                prefix.footnote_search_start(source) >= boundary.saturating_sub(1),
                "source={source:?} boundary={boundary}"
            );
        }
    }
}

#[test]
fn retained_footnote_marker_is_discarded_when_the_hashed_prefix_changes() {
    // A literal marker inside a code fence still disables prose splitting,
    // matching the existing conservative policy for the whole document.
    let prose = "αβγδ prose ".repeat(230);
    let header = format!(
        "```text
{}[^ inside a fence
```

",
        "stable
"
        .repeat(900)
    );
    let before = format!(
        "{header}{prose}

{prose}

Tail."
    );
    let appended = format!("{before} 🦀");
    let removed = appended.replacen("[^ inside", "no marker inside", 1);
    let added = format!(
        "{removed} [^outside]

[^outside]: restored"
    );
    let mut document = super::Document::default();
    for source in [&before, &appended, &removed, &added] {
        let warm = document.render(source, &[]).unwrap();
        let cold = super::Document::default().render(source, &[]).unwrap();
        assert_eq!(warm, cold);
        if source == &before || source == &appended {
            assert_eq!(document.prefix.first_footnote, source.find("[^"));
            assert_eq!(document.prefix.prose_sections, 0);
        }
        if source == &removed {
            assert!(document.prefix.first_footnote.is_none());
            assert_ne!(document.prefix.prose_sections, 0);
        }
    }
}

#[test]
fn long_stream_skips_the_verified_fence_when_screening_footnotes() {
    let stable = format!("~~~text\n{}\n~~~", "abcdefgh".repeat(8192));
    let mut source = format!("{stable}\n\nTail");
    let mut document = Document::default();
    document
        .render_shared(&super::test_input(&source), std::iter::empty())
        .unwrap();
    let mut full_bytes = 0;
    let mut tail_bytes = 0;
    for _ in 0..64 {
        source.push_str(" five");
        assert!(document.prefix.first_footnote.is_none());
        assert_eq!(document.prefix.bytes, stable.len());
        full_bytes += source.len();
        tail_bytes += source.len() - document.prefix.footnote_search_start(&source);
        document
            .render_shared(&super::test_input(&source), std::iter::empty())
            .unwrap();
    }
    assert_eq!(full_bytes, 4_205_856);
    assert_eq!(tail_bytes, 10_784);
}

#[test]
fn multiline_reference_definitions_match_gfm_across_fences_and_streaming() {
    for ending in ["\n", "\r", "\r\n"] {
        for (leading, continuation) in [("", " "), (" ", "\t"), ("", "")] {
            let label = format!("{leading}Documentation for{ending}{continuation}this feature");
            let before = format!(
                "Guide [page][{label}].{ending}{ending}~~~rust{ending}x{ending}~~~{ending}"
            );
            let mut document = Document::default();
            let draft = document.render(&before, &[]).unwrap();
            assert!(document.prefix.bytes > 0);
            assert!(!draft.to_string().contains("https://example.com"));
            for target in ["first", "edited"] {
                let source = format!(
                    "{before}{ending}[{label}]: https://example.com/{target}{ending}{ending}[{label}]: https://example.com/duplicate"
                );
                let direct =
                    markdown::to_html_with_options(&source, &markdown::Options::gfm()).unwrap();
                let link = format!("<a href=\"https://example.com/{target}\">page</a>");
                let warm = document.render(&source, &[]).unwrap();
                let cold = Document::default().render(&source, &[]).unwrap();
                assert_eq!(warm, cold);
                assert!(direct.contains(&link), "{label:?}: {direct}");
                let html = warm["children"][0]["html"].as_str().unwrap();
                assert!(html.contains(&link), "{label:?}: {html}");
                assert_eq!(warm["children"][1], draft["children"][1]);
            }
        }
    }
}
