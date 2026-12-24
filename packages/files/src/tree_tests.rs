use std::sync::Arc;

use super::*;
use proteus_extension::json;

/// A fake workspace: folder → entries `(name, is_directory)`.
fn workspace(folders: &[(&str, &[(&str, bool)])]) -> HashMap<String, Listing> {
    folders
        .iter()
        .map(|(folder, entries)| {
            let entries: Vec<Value> = entries
                .iter()
                .map(|(name, directory)| {
                    let path = paths::join(folder, name).unwrap();
                    json!({"name": name, "path": path, "kind": if *directory { "directory" } else { "file" }})
                })
                .collect();
            (folder.to_string(), Listing::parse(&json!({"entries": entries})))
        })
        .collect()
}

fn loader(folders: &HashMap<String, Listing>) -> impl FnMut(&str) -> Result<Listing> + '_ {
    |path| {
        folders
            .get(path)
            .cloned()
            .ok_or_else(|| proteus_extension::anyhow!("gone"))
    }
}

fn shown(lines: &[Line]) -> Vec<(String, usize, Option<bool>)> {
    lines
        .iter()
        .map(|line| (line.label().to_owned(), line.depth, line.kind.expanded()))
        .collect()
}

#[test]
fn folded_folder_keeps_deleted_sibling_color_after_expansion() {
    let folders = workspace(&[
        ("", &[("src", true)]),
        ("src", &[("lib", true)]),
        ("src/lib", &[("new.rs", false)]),
    ]);
    let git = crate::Git::parse(&json!({"repository": true, "entries": [
        {"path": "src/gone.rs", "status": "deleted"},
        {"path": "src/lib/new.rs", "status": "untracked"},
    ]}));
    let mut project = Project::default();
    for open in [false, true] {
        if open {
            project.expand("src/lib", &mut loader(&folders));
        }
        let rows = project.lines("p", &mut loader(&folders)).unwrap();
        let row = &rows[1];
        assert_eq!(row.path(), "src/lib");
        assert_eq!(row.kind, LineKind::Folder(open));
        assert_eq!(
            git.first_folder(row.id()).color(),
            Some(crate::git::Status::Deleted)
        );
        assert_eq!(
            crate::Files::row_status(&git, row).color(),
            Some(crate::git::Status::Deleted)
        );
    }
}

#[test]
fn folded_expand_all_refreshes_intermediate_folders_when_the_shape_changes() {
    for full in [false, true] {
        let before = workspace(&[
            ("", &[("src", true), ("other", true)]),
            ("src", &[("lib", true)]),
            ("src/lib", &[("deep", true)]),
            ("src/lib/deep", &[("existing.rs", false)]),
            ("other", &[]),
        ]);
        let mut project = Project::default();
        let rows = project.lines("p", &mut loader(&before)).unwrap();
        assert!(rows.iter().any(|row| row.path() == "src/lib/deep"));
        project.expand_all("src/lib/deep", &mut loader(&before));
        for path in ["src", "src/lib", "src/lib/deep"] {
            assert!(project.is_expanded(path));
        }
        assert!(!project.is_expanded("other"));

        let after = workspace(&[
            ("", &[("src", true), ("other", true)]),
            ("src", &[("lib", true), ("outer.rs", false)]),
            ("src/lib", &[("deep", true), ("inner.rs", false)]),
            ("src/lib/deep", &[("existing.rs", false)]),
            ("other", &[]),
        ]);
        project.invalidate(full);
        let mut reads = Vec::new();
        let rows = project
            .lines("p", &mut |path: &str| {
                reads.push(path.to_owned());
                loader(&after)(path)
            })
            .unwrap();
        for path in [
            "src/outer.rs",
            "src/lib/inner.rs",
            "src/lib/deep/existing.rs",
        ] {
            assert!(
                rows.iter().any(|row| row.path() == path),
                "{path}, full={full}"
            );
        }
        for path in ["src", "src/lib", "src/lib/deep"] {
            assert_eq!(reads.iter().filter(|read| read.as_str() == path).count(), 1);
        }
    }
}

#[test]
fn folded_expand_all_agrees_with_ordinary_expand_and_collapse_intent() {
    let folders = workspace(&[
        ("", &[("a", true)]),
        ("a", &[("b", true)]),
        ("a/b", &[("file.rs", false)]),
    ]);
    let mut one = Project::default();
    let mut all = Project::default();
    one.lines("p", &mut loader(&folders)).unwrap();
    all.lines("p", &mut loader(&folders)).unwrap();
    one.expand("a/b", &mut loader(&folders));
    all.expand_all("a/b", &mut loader(&folders));
    assert_eq!(one.open_paths(), all.open_paths());
    one.collapse("a/b");
    all.collapse("a/b");
    assert_eq!(one.open_paths(), all.open_paths());
    assert_eq!(all.open_paths(), HashSet::from([String::new()]));

    one.expand("a/b", &mut loader(&folders));
    all.expand_all("a/b", &mut loader(&folders));
    one.clear_expanded_subtree("a/b");
    all.clear_expanded_subtree("a/b");
    assert_eq!(one.open_paths(), all.open_paths());
    assert!(all.is_expanded("a")); // Existing collapse_all scope is unchanged.
    assert!(!all.is_expanded("a/b"));
}

#[test]
fn collapse_removes_only_the_path_prefixes_inside_its_folded_head() {
    let keys = [
        "",
        "a",
        "a/",
        "a/b",
        "a//b",
        "a//b/",
        "a/b/child",
        "a/side",
        "ab",
        "аб",
        "аб/в",
        "аб/в/г",
        "unrelated",
    ];
    for (path, head) in [
        ("", None),
        ("a/b", None),
        ("a/b", Some("a")),
        ("a/b", Some("a/")),
        ("a/b", Some("")),
        ("a//b/", Some("a/")),
        ("аб/в", Some("аб")),
        ("a/b", Some("unrelated")),
    ] {
        let mut project = Project {
            expanded: keys
                .into_iter()
                .map(|path| (path.to_owned(), None))
                .collect(),
            ..Project::default()
        };
        if let Some(head) = head {
            project.heads.insert(path.into(), head.into());
        }
        let head = head.unwrap_or(path);
        let expected = keys
            .into_iter()
            .filter(|open| !(paths::within(path, open) && paths::within(open, head)))
            .map(str::to_owned)
            .collect();
        project.collapse(path);
        assert_eq!(
            project.open_paths(),
            expected,
            "path={path:?}, head={head:?}"
        );
        project.collapse(path);
        assert_eq!(
            project.open_paths(),
            expected,
            "repeating collapse changed a sibling"
        );
    }
}

#[test]
fn expand_all_retries_failed_slots_only_on_an_explicit_action() {
    let folders = workspace(&[
        ("", &[("src", true), ("other", true)]),
        (
            "src",
            &[
                ("kept", true),
                ("leaf", false),
                ("failed", true),
                ("pending", true),
            ],
        ),
        ("src/kept", &[("kept.rs", false)]),
        ("src/failed", &[]),
        ("src/pending", &[("pending.rs", false)]),
    ]);
    let phase = std::cell::Cell::new(0);
    let reads = std::cell::RefCell::new(Vec::new());
    let mut load = |path: &str| {
        reads.borrow_mut().push(path.to_owned());
        match (path, phase.get()) {
            ("src" | "other", 0) | ("src/failed", 1) => {
                Err(proteus_extension::anyhow!("service unavailable"))
            }
            ("src/pending", 1) => Err(proteus_extension::HttpPending.into()),
            _ => loader(&folders)(path),
        }
    };
    let mut project = Project::default();
    project.lines("p", &mut load).unwrap();
    assert!(matches!(project.listings.get("src"), Some(Failed)));
    assert!(matches!(project.listings.get("other"), Some(Failed)));
    phase.set(1);
    reads.borrow_mut().clear();
    project.expand_all("src", &mut load);
    assert_eq!(
        *reads.borrow(),
        ["src", "src/kept", "src/failed", "src/pending"]
    );
    assert!(project.is_expanded("src/kept"));
    assert!(matches!(project.listings.get("src/failed"), Some(Failed)));
    assert!(matches!(project.listings.get("other"), Some(Failed)));

    phase.set(2);
    reads.borrow_mut().clear();
    project.continue_expansion(&mut load);
    project.continue_expansion(&mut load);
    assert_eq!(
        *reads.borrow(),
        ["src/pending"],
        "passive renders cannot retry terminal reads"
    );
    let rows = project.lines("p", &mut load).unwrap();
    assert!(
        rows.iter()
            .any(|row| row.path() == "src/pending/pending.rs")
    );

    reads.borrow_mut().clear();
    project.expand_all("src/failed", &mut load);
    assert_eq!(
        *reads.borrow(),
        ["src/failed"],
        "a fresh click retries only its target"
    );
}

#[test]
fn expand_all_without_a_known_folded_head_does_not_reveal_other_ancestors() {
    let folders = workspace(&[
        ("", &[("outer", true)]),
        ("outer", &[("target", true)]),
        ("outer/target", &[]),
    ]);
    let mut plain = Project::default();
    plain.expand_all("outer/target", &mut loader(&folders));
    assert_eq!(
        plain.open_paths(),
        HashSet::from([String::new(), "outer/target".into()])
    );
    let mut root = Project::default();
    root.expand_all("", &mut loader(&folders));
    assert_eq!(
        root.open_paths(),
        HashSet::from([String::new(), "outer".into(), "outer/target".into(),])
    );
}

#[test]
fn recorded_folded_head_needs_no_extra_reads_after_cache_invalidation() {
    let before = workspace(&[
        ("", &[("outer", true)]),
        ("outer", &[("a", true), ("other.rs", false)]),
        ("outer/a", &[("b", true)]),
        ("outer/a/b", &[]),
    ]);
    let mut project = Project::default();
    project.expand("outer", &mut loader(&before));
    let rows = project.lines("p", &mut loader(&before)).unwrap();
    let row = rows.iter().find(|row| row.path() == "outer/a/b").unwrap();
    assert_eq!(row.id(), "outer/a");
    assert!(std::ptr::eq(row.id(), project.heads[row.path()].as_ref()));
    project.invalidate(true); // The last rendered heads are deliberately retained.
    let mut reads = Vec::new();
    project.expand_all("outer/a/b", &mut |path: &str| {
        reads.push(path.to_owned());
        Ok(Listing::default())
    });
    assert_eq!(reads, ["outer/a/b"]);
    assert!(project.is_expanded("outer/a"));
    // Successful parent evidence, not the aged folded mapping, decides absence.
    let gone = workspace(&[("", &[("outer", true)]), ("outer", &[("other.rs", false)])]);
    project.invalidate(false);
    project.lines("p", &mut loader(&gone)).unwrap();
    assert!(!project.is_expanded("outer/a"));
    assert_eq!(project.folder_for_row("outer/a"), None);
    assert_eq!(row.id(), "outer/a"); // A sibling still holds the old snapshot.
}

#[test]
fn folded_ancestors_do_not_spend_or_extend_expand_all_listing_budget() {
    let path = "outer/a/b";
    let mut project = Project::default();
    project.heads.insert(path.into(), "outer/a".into());
    let mut reads = Vec::new();
    project.expand_all(path, &mut |folder: &str| {
        reads.push(folder.to_owned());
        Ok(Listing {
            workspace_path: None,
            entries: if folder == path {
                (0..EXPAND_ALL)
                    .map(|i| {
                        Entry::new(
                            format!("d{i}").into(),
                            format!("{path}/d{i}").into(),
                            Kind::Directory,
                        )
                    })
                    .collect()
            } else {
                Box::default()
            },
            truncated: false,
        })
    });
    assert_eq!(reads.len(), EXPAND_ALL);
    assert!(reads.iter().all(|folder| paths::within(folder, path)));
    assert!(project.is_expanded("outer/a"));
    assert!(!project.is_expanded("outer"));
    assert!(!project.is_expanded(&format!("{path}/d{}", EXPAND_ALL - 1)));
}

#[test]
fn folded_ancestors_do_not_spend_or_extend_expand_all_descendant_depth() {
    let path = "a/b";
    let mut project = Project::default();
    project.heads.insert(path.into(), "a".into());
    let mut reads = Vec::new();
    project.expand_all(path, &mut |folder: &str| {
        reads.push(folder.to_owned());
        Ok(Listing {
            workspace_path: None,
            entries: Box::new([Entry::new(
                "child".into(),
                format!("{folder}/child").into(),
                Kind::Directory,
            )]),
            truncated: false,
        })
    });
    assert_eq!(reads.len(), CHAIN + 1); // Root at depth zero, as before.
    assert!(reads.iter().all(|folder| paths::within(folder, path)));
    assert!(project.is_expanded("a"));
    assert!(!project.is_expanded(&format!("{}/child", reads.last().unwrap())));
}

#[test]
fn folded_label_borrows_exact_path_and_materializes_on_the_first_alias() {
    for (names, paths, suffix) in [
        (
            ["а", "b", "🦀"],
            ["dir/а", "dir/а/b", "dir/а/b/🦀"],
            Some(4),
        ),
        (["а", "B", "🦀"], ["dir/а", "dir/а/b", "dir/а/b/🦀"], None),
        (["A", "b", "c"], ["dir/a", "dir/a/b", "dir/a/b/c"], None),
        (["a", "b", "C"], ["a", "a/b", "a/b/c"], None),
        (["a", "b", "c"], ["dir/a", "other/b", "other/b/c"], None),
        (["a", "b", "c"], ["a", "elsewhere", "dir/a/b/c"], Some(4)),
        (["", "", ""], ["base/", "base//", "base///"], Some(5)),
    ] {
        let current = Entry::new(Cow::Borrowed(names[0]), paths[0].into(), Kind::Directory);
        let mut project = Project::default();
        let mut load = |key: &str| {
            let entries = if let Some(next) = paths[..2].iter().position(|path| *path == key) {
                vec![Entry::new(
                    Cow::Borrowed(names[next + 1]),
                    paths[next + 1].into(),
                    Kind::Directory,
                )]
                .into_boxed_slice()
            } else {
                Box::default()
            };
            Ok(Listing {
                entries,
                ..Listing::default()
            })
        };
        let mut budget = LOOKAHEAD;
        let (path, label) = project.fold(&current, &mut load, &mut budget);
        assert_eq!(path.as_ref(), *paths.last().unwrap());
        assert_eq!(label.text(&path), names.join("/"));
        if let Some(start) = suffix {
            assert_eq!(label, EntryName::PathSuffix(start));
        } else {
            assert!(matches!(label, EntryName::Override(_)), "{label:?}");
        }
    }
}

#[test]
fn folds_single_folder_chains_into_one_row() {
    let folders = workspace(&[
        ("", &[("a", true), (".git", true), ("top.rs", false)]),
        ("a", &[("b", true)]),
        ("a/b", &[("c", true)]),
        ("a/b/c", &[("x.rs", false), ("y.rs", false)]),
    ]);
    let mut project = Project::default();
    let mut load = loader(&folders);
    let lines = project.lines("proj", &mut load).unwrap();
    assert_eq!(
        shown(&lines),
        [
            ("proj".to_owned(), 0, Some(true)),
            ("a/b/c".to_owned(), 1, Some(false)),
            ("top.rs".to_owned(), 1, None),
        ]
    );
    assert_eq!(lines[1].path(), "a/b/c");

    project.expand("a/b/c", &mut load);
    let lines = project.lines("proj", &mut load).unwrap();
    let labels: Vec<&str> = lines.iter().map(Line::label).collect();
    assert_eq!(labels, ["proj", "a/b/c", "x.rs", "y.rs", "top.rs"]);
    assert_eq!(lines[2].depth, 2);
    assert_eq!(project.kind("a/b/c/x.rs"), Some(Kind::File));
    assert!(project.is_expanded("a") && project.is_expanded("a/b"));

    project.collapse("a/b/c");
    assert_eq!(project.open_paths(), HashSet::from([String::new()]));
    let lines = project.lines("proj", &mut load).unwrap();
    assert_eq!(lines[1].label(), "a/b/c");
}

#[test]
fn expanding_a_maximally_folded_row_opens_its_last_folder_not_the_next_one() {
    for length in [CHAIN, CHAIN + 1, CHAIN + 2] {
        let mut load = |parent: &str| {
            let depth = if parent.is_empty() {
                0
            } else {
                parent.split('/').count()
            };
            let (name, kind) = if depth < length {
                ("d", "directory")
            } else {
                ("leaf", "file")
            };
            Ok(Listing::parse(
                &json!({"entries":[{"name":name,"kind":kind,"path":paths::join(parent, name).unwrap()}]}),
            ))
        };
        let mut project = Project::default();
        let rows = project.lines("p", &mut load).unwrap();
        let path = &rows[1].path;
        assert_eq!(rows[1].kind.expanded(), Some(false));
        assert_eq!(path.split('/').count(), length.min(CHAIN + 1));
        // Up to CHAIN listings are already cached; don't eagerly load the
        // terminal one. A failed old listing there should be retried on render.
        if length > CHAIN {
            project.listings.insert(path.to_string(), Failed);
        }
        project.expand(path, &mut |_: &str| {
            panic!("expand should not list beyond the folded row")
        });
        let opened = project.lines("p", &mut load).unwrap();
        assert_eq!(opened[1].path, *path);
        assert_eq!(opened[1].kind.expanded(), Some(true));
        assert_eq!(
            opened[2].label(),
            if length > CHAIN + 1 { "d" } else { "leaf" }
        );
        assert_eq!(
            opened[2].kind.expanded(),
            (length > CHAIN + 1).then_some(false)
        );
        project.collapse(path);
        assert_eq!(project.open_paths(), HashSet::from([String::new()]));
        assert_eq!(project.lines("p", &mut load).unwrap(), rows);
    }
}

#[test]
fn a_folder_with_files_does_not_fold() {
    let folders = workspace(&[
        ("", &[("src", true)]),
        ("src", &[("lib", true), ("main.rs", false)]),
        ("src/lib", &[("mod.rs", false)]),
    ]);
    let mut project = Project::default();
    let mut load = loader(&folders);
    project.expand("src", &mut load);
    let labels: Vec<String> = project
        .lines("p", &mut load)
        .unwrap()
        .into_iter()
        .map(|line| line.label().to_owned())
        .collect();
    assert_eq!(labels, ["p", "src", "lib", "main.rs"]);
}

#[test]
fn expand_all_and_collapse_all_stay_below_the_folder() {
    let folders = workspace(&[
        ("", &[("a", true), ("z", true)]),
        ("a", &[("b", true), ("f", false)]),
        ("a/b", &[("g", false)]),
        ("z", &[("h", false)]),
    ]);
    let mut project = Project::default();
    let mut load = loader(&folders);
    project.expand_all("a", &mut load);
    assert!(project.is_expanded("a/b") && !project.is_expanded("z"));
    project.mark_open("z".to_owned());
    project.clear_expanded_subtree("a");
    assert!(!project.is_expanded("a") && !project.is_expanded("a/b"));
    assert!(project.is_expanded("z"));
    project.clear_expanded_subtree("");
    assert_eq!(project.open_paths(), HashSet::from([String::new()]));
}

#[test]
fn refresh_drops_vanished_folders_and_keeps_renamed_ones() {
    let before = workspace(&[("", &[("a", true), ("b", true)]), ("a", &[]), ("b", &[])]);
    let mut project = Project::default();
    for path in ["a".to_owned(), "b".to_owned()] {
        project.mark_open(path);
    }
    project.lines("p", &mut loader(&before)).unwrap();
    let after = workspace(&[("", &[("b", true)]), ("b", &[])]);
    project.invalidate(true);
    project.lines("p", &mut loader(&after)).unwrap();
    assert!(!project.is_expanded("a") && project.is_expanded("b"));
    assert!(!project.exists("a") && project.exists("b"));

    project.moved("b", "c");
    assert!(project.is_expanded("c") && !project.is_expanded("b"));
}

#[test]
fn an_unlistable_root_is_an_error() {
    let folders = workspace(&[]);
    assert!(
        Project::default()
            .lines("p", &mut loader(&folders))
            .is_err()
    );
}

#[test]
fn failed_expanded_listing_keeps_intent_and_retries_on_partial_refresh() {
    let folders = workspace(&[
        ("", &[("a", true)]),
        ("a", &[("b", true), ("visible.rs", false)]),
        ("a/b", &[("nested.rs", false)]),
    ]);
    let mut project = Project::default();
    for path in ["a".into(), "a/b".into()] {
        project.mark_open(path);
    }
    project.lines("p", &mut loader(&folders)).unwrap();
    project.invalidate(false);

    let attempts = std::cell::Cell::new(0);
    let mut unavailable = |path: &str| {
        if path == "a" {
            attempts.set(attempts.get() + 1);
            Err(proteus_extension::anyhow!("temporarily unavailable"))
        } else {
            loader(&folders)(path)
        }
    };
    project.lines("p", &mut unavailable).unwrap();
    assert_eq!(attempts.get(), 1, "fold and visit share one failed attempt");
    assert!(project.is_expanded("a") && project.is_expanded("a/b"));
    assert!(project.exists("a/visible.rs") && project.exists("a/b"));
    // Another render before refresh does not busy-retry the failed listing.
    project.lines("p", &mut unavailable).unwrap();
    assert_eq!(attempts.get(), 1);

    project.invalidate(false);
    let lines = project.lines("p", &mut loader(&folders)).unwrap();
    assert!(project.is_expanded("a") && project.is_expanded("a/b"));
    assert!(lines.iter().any(|line| line.path() == "a/visible.rs"));
    assert!(lines.iter().any(|line| line.path() == "a/b/nested.rs"));
}

#[test]
fn collapsed_failure_expires_but_successful_lookahead_stays_cached() {
    let folders = workspace(&[
        ("", &[("a", true), ("z", true)]),
        ("a", &[("b", true)]),
        ("a/b", &[("file.rs", false)]),
        ("z", &[("file.rs", false)]),
    ]);
    let calls = std::cell::RefCell::new(HashMap::<String, usize>::new());
    let fail = std::cell::Cell::new(true);
    let mut load = |path: &str| {
        *calls.borrow_mut().entry(path.to_owned()).or_default() += 1;
        if path == "a" && fail.get() {
            Err(proteus_extension::anyhow!("temporarily unavailable"))
        } else {
            loader(&folders)(path)
        }
    };
    let mut project = Project::default();
    project.lines("p", &mut load).unwrap();
    fail.set(false);
    project.lines("p", &mut load).unwrap();
    assert_eq!(calls.borrow().get("a"), Some(&1));
    assert_eq!(calls.borrow().get("z"), Some(&1));

    project.invalidate(false);
    let lines = project.lines("p", &mut load).unwrap();
    assert_eq!(calls.borrow().get("a"), Some(&2));
    assert_eq!(calls.borrow().get("z"), Some(&1));
    assert!(
        lines
            .iter()
            .any(|line| line.path() == "a/b" && line.kind.expanded() == Some(false))
    );
    assert_eq!(project.open_paths(), HashSet::from([String::new()]));
}

#[test]
fn only_complete_parent_absence_prunes_unknown_descendants() {
    let folders = workspace(&[("", &[("a", true)]), ("a", &[("b", true)]), ("a/b", &[])]);
    let mut project = Project::default();
    for path in ["a".into(), "a/b".into()] {
        project.mark_open(path);
    }
    project
        .listings
        .insert(String::new(), Fresh(Rc::new(folders[""].clone())));
    project.listings.insert("a".into(), Failed);
    project.prune();
    assert!(project.is_expanded("a/b") && project.exists("a/b"));

    project.listings.insert(
        "a".into(),
        Fresh(Rc::new(Listing {
            workspace_path: None,
            entries: Box::default(),
            truncated: true,
        })),
    );
    project.prune();
    assert!(project.is_expanded("a/b") && project.exists("a/b"));

    project
        .listings
        .insert("a".into(), Fresh(Rc::new(Listing::default())));
    project.prune();
    assert!(!project.is_expanded("a/b") && !project.exists("a/b"));
    assert!(project.is_expanded("a") && project.exists("a"));
}

#[test]
fn recovered_listing_does_not_reverse_explicit_collapse() {
    let folders = workspace(&[("", &[("a", true)]), ("a", &[("file.rs", false)])]);
    let mut project = Project::default();
    project.mark_open("a".into());
    project.lines("p", &mut loader(&folders)).unwrap();
    project.invalidate(false);
    let mut unavailable = |path: &str| {
        if path == "a" {
            Err(proteus_extension::anyhow!("unavailable"))
        } else {
            loader(&folders)(path)
        }
    };
    project.lines("p", &mut unavailable).unwrap();
    project.collapse("a");
    project.invalidate(false);
    let lines = project.lines("p", &mut loader(&folders)).unwrap();
    assert!(!project.is_expanded("a"));
    assert!(
        lines
            .iter()
            .any(|line| line.path() == "a" && line.kind.expanded() == Some(false))
    );
    assert!(!lines.iter().any(|line| line.path() == "a/file.rs"));
}

#[test]
fn failed_collapsed_lookahead_still_obeys_per_render_budget() {
    let root = Listing {
        workspace_path: None,
        entries: (0..LOOKAHEAD + 8)
            .map(|index| {
                let path = format!("folder-{index}");
                Entry::new(path.clone().into(), path.into(), Kind::Directory)
            })
            .collect(),
        truncated: false,
    };
    let attempts = std::cell::Cell::new(0);
    let mut load = |path: &str| {
        if path.is_empty() {
            return Ok(root.clone());
        }
        attempts.set(attempts.get() + 1);
        Err(proteus_extension::anyhow!("unavailable"))
    };
    let mut project = Project::default();
    project.lines("p", &mut load).unwrap();
    assert_eq!(attempts.get(), LOOKAHEAD);
    project.invalidate(false);
    project.lines("p", &mut load).unwrap();
    assert_eq!(attempts.get(), LOOKAHEAD * 2);
    assert_eq!(project.open_paths(), HashSet::from([String::new()]));
}

#[test]
fn failed_full_refresh_also_preserves_expanded_intent() {
    let folders = workspace(&[("", &[("a", true)]), ("a", &[("file.rs", false)])]);
    let mut project = Project::default();
    project.mark_open("a".into());
    project.lines("p", &mut loader(&folders)).unwrap();
    project.invalidate(true);
    let mut unavailable = |path: &str| {
        if path == "a" {
            Err(proteus_extension::anyhow!("unavailable"))
        } else {
            loader(&folders)(path)
        }
    };
    project.lines("p", &mut unavailable).unwrap();
    assert!(project.is_expanded("a") && project.exists("a/file.rs"));
    project.invalidate(false);
    assert!(
        project
            .lines("p", &mut loader(&folders))
            .unwrap()
            .iter()
            .any(|line| line.path() == "a/file.rs")
    );
}

#[test]
fn lookahead_and_recursion_keep_rows_ordered_and_do_not_pin_refreshed_listings() {
    let before = workspace(&[
        ("", &[("first.rs", false), ("a", true), ("last.rs", false)]),
        ("a", &[("β", true)]),
        ("a/β", &[("visible.rs", false), ("sub", true)]),
        ("a/β/sub", &[]),
    ]);
    let mut project = Project::default();
    project.reveal("a/β/visible.rs");
    let mut reads = Vec::new();
    let rows = project
        .lines("p", &mut |path: &str| {
            reads.push(path.to_owned());
            loader(&before)(path)
        })
        .unwrap();
    assert_eq!(reads, ["", "a", "a/β", "a/β/sub"]);
    assert_eq!(
        rows.iter().map(Line::label).collect::<Vec<_>>(),
        ["p", "first.rs", "a/β", "visible.rs", "sub", "last.rs"]
    );
    let warm = project
        .lines("p", &mut |_: &str| panic!("warm render should not list folders"))
        .unwrap();
    assert_eq!(rows, warm);
    // No allocation for the file path on either projection. The lifetime of
    // the listing itself remains independent of these old panel snapshots.
    let listing = project.listings["a/β"].body().unwrap();
    assert!(Rc::ptr_eq(&rows[3].path, &listing.entries[0].path));
    assert!(Rc::ptr_eq(&rows[3].path, &warm[3].path));

    let old = Rc::downgrade(project.listings["a/β"].body().unwrap());
    project.invalidate(false);
    assert!(
        old.upgrade().is_some(),
        "the displayed listing awaits replacement"
    );
    let after = workspace(&[
        ("", &[("first.rs", false), ("a", true), ("last.rs", false)]),
        ("a", &[("β", true)]),
        ("a/β", &[("new.rs", false), ("sub", true)]),
    ]);
    let fresh = project.lines("p", &mut loader(&after)).unwrap();
    assert!(
        old.upgrade().is_none(),
        "rows must not retain a replaced listing"
    );
    // Both the folded and the plain folder labels use their own path,
    // even after the listing and its aliases have been replaced.
    for row in [&rows[2], &rows[4]] {
        assert_eq!(
            row.label().as_ptr(),
            row.path()[row.path().len() - row.label().len()..].as_ptr()
        );
    }
    assert_eq!(rows[3].label(), "visible.rs");
    assert_eq!(fresh[3].label(), "new.rs");
    assert_eq!(
        rows[3].label().as_ptr(),
        rows[3].path()["a/β/".len()..].as_ptr()
    );
}

#[test]
fn open_branches_keep_their_rows_and_types_while_each_replacement_is_pending() {
    let mut data = workspace(&[("", &[("a", true), ("b", true), ("c", true)]), ("c", &[])]);
    for folder in ["a", "b"] {
        let entries = (0..150)
            .map(|i| {
                let name = format!("file-{i:03}");
                json!({"name": name, "path": format!("{folder}/{name}"), "kind": "file"})
            })
            .collect::<Vec<_>>();
        data.insert(folder.into(), Listing::parse(&json!({"entries": entries})));
    }
    let mut project = Project::default();
    for path in ["a".into(), "b".into()] {
        project.mark_open(path);
    }
    let before = project.lines("p", &mut loader(&data)).unwrap();
    assert_eq!(before.len(), 304);
    project.invalidate(false);

    let mut reads = Vec::new();
    let pending = project
        .lines("p", &mut |path: &str| {
            reads.push(path.to_owned());
            Err(proteus_extension::HttpPending.into())
        })
        .unwrap();
    assert_eq!(pending, before);
    assert_eq!(reads, ["", "a", "b"]);
    assert_eq!(project.kind("a"), Some(Kind::Directory));
    assert_eq!(project.kind("b/file-149"), Some(Kind::File));

    let without_first = |path: &str| -> Result<Listing> {
        let mut listing = data[path].clone();
        listing.entries = listing.entries.into_vec().into_iter().skip(1).collect();
        Ok(listing)
    };
    let a_ready = project
        .lines("p", &mut |path: &str| match path {
            "" => Ok(data[""].clone()),
            "a" => without_first("a"),
            "b" => Err(proteus_extension::HttpPending.into()),
            _ => panic!("lookahead must wait"),
        })
        .unwrap();
    assert_eq!(
        a_ready.iter().map(Line::path).collect::<Vec<_>>(),
        before
            .iter()
            .map(Line::path)
            .filter(|path| *path != "a/file-000")
            .collect::<Vec<_>>()
    );
    assert!(!project.exists("a/file-000") && project.exists("b/file-000"));

    let both_ready = project
        .lines("p", &mut |path: &str| match path {
            "b" => without_first("b"),
            _ => panic!("only the unresolved directory should be read"),
        })
        .unwrap();
    assert_eq!(
        both_ready.iter().map(Line::path).collect::<Vec<_>>(),
        a_ready
            .iter()
            .map(Line::path)
            .filter(|path| *path != "b/file-000")
            .collect::<Vec<_>>()
    );
}

#[test]
fn one_click_finishes_a_cold_folded_chain_under_its_original_row_id() {
    let data = workspace(&[
        ("", &[("a", true)]),
        ("a", &[("b", true)]),
        ("a/b", &[("c", true)]),
        ("a/b/c", &[("leaf", false)]),
    ]);
    let phase = std::cell::Cell::new(0);
    let mut load = |path: &str| {
        if path.split('/').filter(|part| !part.is_empty()).count() > phase.get() {
            return Err(proteus_extension::HttpPending.into());
        }
        loader(&data)(path)
    };
    let mut project = Project::default();
    let rows = project.lines("p", &mut load).unwrap();
    assert_eq!((rows[1].id(), rows[1].kind.expanded()), ("a", Some(false)));
    project.expand(rows[1].path(), &mut load);
    for (step, expected) in ["a", "a/b", "a/b/c", "a/b/c"].into_iter().enumerate() {
        phase.set(step);
        let rows = project.lines("p", &mut load).unwrap();
        assert_eq!(
            (rows[1].id(), rows[1].path(), rows[1].kind.expanded()),
            ("a", expected, Some(true))
        );
        assert_eq!(
            rows.get(2).map(Line::path),
            (step == 3).then_some("a/b/c/leaf")
        );
        if step == 3 {
            assert_eq!(project.folder_for_row("a"), Some("a/b/c"));
        }
    }
    project.collapse("a/b/c");
    assert_eq!(project.open_paths(), HashSet::from([String::new()]));
}

#[test]
fn collapse_cancels_the_unfinished_compact_chain() {
    let data = workspace(&[
        ("", &[("a", true)]),
        ("a", &[("b", true)]),
        ("a/b", &[("leaf", false)]),
    ]);
    let mut project = Project::default();
    let mut pending = |path: &str| {
        if path.is_empty() {
            Ok(data[""].clone())
        } else {
            Err(proteus_extension::HttpPending.into())
        }
    };
    project.lines("p", &mut pending).unwrap();
    project.expand("a", &mut pending);
    project.collapse("a");
    let rows = project.lines("p", &mut loader(&data)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[1].id(), rows[1].path(), rows[1].kind.expanded()),
        ("a", "a/b", Some(false))
    );
}

#[test]
fn an_open_branch_reads_before_earlier_unopened_siblings() {
    let root = (0..40)
        .map(|index| {
            let name = format!("closed-{index:02}");
            json!({"name": name, "path": name, "kind": "directory"})
        })
        .chain([json!({"name":"opened","path":"opened","kind":"directory"})])
        .collect::<Vec<_>>();
    let root = Listing::parse(&json!({"entries": root}));
    let mut reads = Vec::new();
    let mut project = Project::default();
    project.reveal("opened/file");
    project
        .lines("p", &mut |path: &str| {
            reads.push(path.to_owned());
            match path {
                "" => Ok(root.clone()),
                "opened" => Err(proteus_extension::HttpPending.into()),
                _ => panic!("speculative read ahead of explicit work: {path}"),
            }
        })
        .unwrap();
    assert_eq!(reads, ["", "opened"]);
}

#[test]
fn a_confirmed_removal_drops_cached_descendants_and_their_open_state() {
    let data = workspace(&[
        ("", &[("a", true)]),
        ("a", &[("b", true)]),
        ("a/b", &[("leaf", false)]),
    ]);
    let mut project = Project::default();
    project.reveal("a/b/leaf");
    project.lines("p", &mut loader(&data)).unwrap();
    project.invalidate(false);
    let rows = project
        .lines("p", &mut |path: &str| match path {
            "" => Ok(Listing::default()),
            _ => panic!("a confirmed missing subtree must never be listed"),
        })
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(project.listings.keys().all(String::is_empty));
    assert_eq!(project.open_paths(), HashSet::from([String::new()]));
    assert!(!project.listings.values().any(|row| matches!(row, Stale(_))));
}

#[test]
fn listing_names_share_an_exact_path_suffix_and_keep_original_labels() {
    let source = json!({
        "entries": [
            {"name":"папка", "path":"././prefix/папка", "kind":"directory"},
            {"name":"日本語.rs", "path":"a\\日本語.rs", "kind":"file"},
            {"name":"literal\\name", "path":"a/literal\\name", "kind":"file"},
            {"name":"other", "path":"a/path", "kind":"symlink"},
            {"name":"tail", "path":"not-a-tail", "kind":"unknown"},
            {"name":"", "path":"a/", "kind":null},
            {"name":42, "path":false},
            {"name":"without-path"},
            {"name":".git", "path":"kept-by-path"},
            {"name":"visible", "path":"./.git", "kind":"file"}
        ],
        "truncated": true
    });
    let reply = Arc::new(source);
    let released = Arc::downgrade(&reply);
    let listed = Listing::parse(&reply);
    assert_eq!(Arc::strong_count(&reply), 1);
    drop(reply);
    assert!(released.upgrade().is_none());
    assert!(listed.truncated);
    assert_eq!(
        listed
            .entries
            .iter()
            .map(|entry| {
                let shares = match &entry.name {
                    EntryName::PathSuffix(start) => {
                        assert_eq!(entry.name().as_ptr(), entry.path[*start..].as_ptr());
                        true
                    }
                    EntryName::Override(_) => false,
                };
                (entry.name(), entry.path.as_ref(), entry.kind, shares)
            })
            .collect::<Vec<_>>(),
        [
            ("папка", "prefix/папка", Kind::Directory, true),
            ("日本語.rs", "a\\日本語.rs", Kind::File, true),
            ("literal\\name", "a/literal\\name", Kind::File, true),
            ("other", "a/path", Kind::Symlink, false),
            ("tail", "not-a-tail", Kind::Other, false),
            ("", "a/", Kind::Other, true),
            ("", "", Kind::Other, true),
            ("without-path", "", Kind::Other, false),
            ("visible", ".git", Kind::File, false),
        ]
    );
    let rows = Project::default()
        .lines("project", &mut |path: &str| {
            Ok(if path.is_empty() {
                listed.clone()
            } else {
                Listing::default()
            })
        })
        .unwrap();
    assert_eq!(rows.len(), listed.entries.len() + 1);
    for (row, entry) in rows[1..].iter().zip(&listed.entries) {
        assert_eq!(
            (row.path(), row.label()),
            (entry.path.as_ref(), entry.name())
        );
    }
    let malformed = Listing::parse(&json!({
        "entries":false,"workspace_path":"/fixture/project","truncated":true
    }));
    assert!(malformed.entries.is_empty());
    assert_eq!(
        malformed.workspace_path.as_deref(),
        Some("/fixture/project")
    );
    assert!(malformed.truncated);
}

#[test]
fn listing_keeps_only_its_own_root_and_alias_strings() {
    let source: Value = serde_json::from_str(
        r#"{"workspace_path":"/fixture/проект","entries":[
            {"name":"Редактор","path":"src/editor.rs","kind":"file"},
            {"name":"README","path":"README","kind":"file"}
        ]}"#,
    )
    .unwrap();
    let root = source["workspace_path"].as_str().unwrap().as_ptr();
    let alias = source["entries"][0]["name"].as_str().unwrap().as_ptr();
    let listed = Listing::parse(&source);
    assert_eq!(listed.workspace_path.as_deref(), Some("/fixture/проект"));
    assert_eq!(listed.entries[0].name(), "Редактор");
    assert_eq!(listed.entries[1].name(), "README");
    assert_ne!(listed.workspace_path.as_deref().unwrap().as_ptr(), root);
    assert_ne!(listed.entries[0].name().as_ptr(), alias);
    let path = listed.workspace_path.as_ref().unwrap();
    assert_eq!(path.capacity(), path.len());
    assert_eq!(
        listed.entries[1].name().as_ptr(),
        listed.entries[1].path.as_ptr()
    );
}

#[test]
fn listing_keeps_tight_independent_paths_and_preserves_defaults() {
    let raw = r#"{"entries":[{"name":"same","path":"ordinary/имя","kind":"file"},
                           {"name":"alias","path":"././dir/имя","kind":"directory"},
                           {"name":"wide","path":"replace","kind":"file"},
                           {"name":"wrong","path":7},
                           {"name":"missing"},
                           {"name":".git","path":"skip"}],"truncated":true}"#;
    let mut source: Value = serde_json::from_str(raw).unwrap();
    let mut wide = String::with_capacity(128);
    wide.push_str("dir/loose");
    source["entries"][2]["path"] = Value::String(wide);
    let ordinary = source["entries"][0]["path"].as_str().unwrap().as_ptr();
    let listed = Listing::parse(&source);
    assert!(listed.truncated);
    assert_ne!(listed.entries[0].path.as_ptr(), ordinary);
    assert_eq!(
        listed
            .entries
            .iter()
            .map(|e| e.path.as_ref())
            .collect::<Vec<_>>(),
        ["ordinary/имя", "dir/имя", "dir/loose", "", ""]
    );
    assert!(
        listed
            .entries
            .iter()
            .all(|e| Rc::strong_count(&e.path) == 1)
    );
    assert!(Listing::parse(&json!({"entries":17})).entries.is_empty());
}

#[test]
fn folder_rename_moves_only_the_original_matching_keys() {
    let mut project = Project::default();
    project.expanded = ["", "src", "src/sub", "src/sub/a", "src-other", "lib"]
        .into_iter()
        .map(|path| (path.to_owned(), None))
        .collect();
    project.moved("src", "src/sub");
    assert_eq!(
        project.open_paths(),
        [
            "",
            "src/sub",
            "src/sub/sub",
            "src/sub/sub/a",
            "src-other",
            "lib"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    project.moved("src/sub", "lib");
    project.moved("", "ignored");
    assert_eq!(
        project.open_paths(),
        ["", "lib", "lib/sub", "lib/sub/a", "src-other"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
}

#[test]
fn partial_notice_belongs_to_this_traversal_and_never_skips_later_siblings() {
    let mut dirs = workspace(&[
        ("", &[("a", true), ("b", true)]),
        ("a", &[("left", false)]),
        ("b", &[("right", false)]),
    ]);
    dirs.get_mut("a").unwrap().truncated = true;
    let mut project = Project::default();
    project.expand("b", &mut loader(&dirs));
    for open in [true, false, true] {
        if open {
            project.expand("a", &mut loader(&dirs));
        } else {
            project.collapse("a");
        }
        let mut paths = Vec::new();
        let truncated = project
            .visit_lines(
                |_| "root".into(),
                &mut loader(&dirs),
                |row| paths.push(row.path().to_owned()),
            )
            .unwrap();
        assert_eq!(truncated, open);
        assert_eq!(paths.iter().any(|p| p == "a/left"), open);
        assert!(paths.iter().any(|p| p == "b/right"));
    }
}

#[test]
fn root_label_and_rows_share_the_same_listing_and_retry_on_error() {
    use std::cell::Cell;

    let mut project = Project::default();
    let result = project.visit_lines(
        |_| panic!("failed root must not resolve a label"),
        &mut |_: &str| Err(proteus_extension::anyhow!("root temporarily unavailable")),
        |_| panic!("failed root must not publish a row"),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "root temporarily unavailable"
    );

    let reads = Cell::new(0);
    let mut load = |path: &str| {
        assert!(path.is_empty());
        reads.set(reads.get() + 1);
        Ok(Listing::parse(&json!({
            "workspace_path": "/fixture/same-root",
            "entries": [{"path":"файл.rs","name":"файл.rs","kind":"file"}],
        })))
    };
    for _ in 0..2 {
        let mut rows = Vec::new();
        project
            .visit_lines(
                |workspace_path| workspace_path.unwrap().to_owned(),
                &mut load,
                |line| rows.push(line),
            )
            .unwrap();
        assert_eq!(rows[0].label(), "/fixture/same-root");
        assert_eq!(rows[1].path(), "файл.rs");
    }
    assert_eq!(reads.get(), 1);
}

#[test]
fn reveal_opens_outer_ancestors_even_when_inner_folder_is_remembered() {
    let mut project = Project::default();
    project.mark_open("папка/β".into());
    project.mark_open("sibling".into());
    project.reveal("папка/β/файл.rs");
    assert!(project.is_expanded("папка/β"));
    assert!(project.is_expanded("папка"));
    assert!(project.is_expanded(""));
    assert!(project.is_expanded("sibling"));
    assert!(!project.is_expanded("папка/β/файл.rs"));
}

#[test]
fn pruning_many_siblings_obeys_their_own_complete_parent_listing() {
    let mut p = Project::default();
    for parent in ["a", "b", "partial"] {
        let mut entries = Vec::new();
        for index in 0..32 {
            let path = format!("{parent}/{index}");
            p.mark_open(path.clone());
            if index % 3 != 0 {
                entries.push(Entry::new(
                    index.to_string().into(),
                    path.into(),
                    if index % 3 == 1 {
                        Kind::Directory
                    } else {
                        Kind::File
                    },
                ));
            }
        }
        if parent == "a" {
            // Another parent's row is not evidence that b/0 still exists.
            entries.push(Entry::new("alias".into(), "b/0".into(), Kind::Directory));
        }
        p.listings.insert(
            parent.into(),
            Fresh(Rc::new(Listing {
                entries: entries.into_boxed_slice(),
                truncated: parent == "partial",
                workspace_path: None,
            })),
        );
    }
    p.mark_open("unknown/nested".into());
    p.prune();
    assert!(p.is_expanded("") && p.is_expanded("unknown/nested"));
    for index in 0..32 {
        for parent in ["a", "b", "partial"] {
            assert_eq!(
                p.is_expanded(&format!("{parent}/{index}")),
                parent == "partial" || index % 3 == 1
            );
        }
    }
}

#[test]
fn collapsing_only_cancels_overlapping_deferred_expansions() {
    for cut in ["", "src", "src/dir", "src/dir/deep", "src2", "other"] {
        for subtree in [false, true] {
            let mut project = Project::default();
            project.expand_all("src/dir", &mut |_: &str| {
                Err(proteus_extension::HttpPending.into())
            });
            if subtree {
                project.clear_expanded_subtree(cut);
            } else {
                project.collapse(cut);
            }
            let mut reads = Vec::new();
            project.continue_expansion(&mut |folder: &str| {
                reads.push(folder.to_owned());
                Ok(Listing::parse(&json!({"entries":[]})))
            });
            if matches!(cut, "src2" | "other") {
                assert_eq!(reads, ["src/dir"]);
            } else {
                assert!(reads.is_empty(), "{cut}");
            }
        }
    }
}

#[test]
fn parking_collapsed_file_listings_keeps_fold_shape_until_the_user_opens_the_folder() {
    let mut project = Project::default();
    let data = workspace(&[
        ("", &[("src", true), ("kept", true)]),
        ("src", &[("file.rs", false)]),
        ("kept", &[("selected.rs", false)]),
    ]);
    let rows = project
        .lines("fixture", &mut |p: &str| Ok(data[p].clone()))
        .unwrap();
    let cached = Rc::downgrade(project.listings["src"].body().unwrap());
    project.expanding_subtree = Some("src".into());
    let selected = Some("kept/selected.rs");
    project.release_idle_listings(selected);
    assert!(cached.upgrade().is_some());
    assert_eq!(project.kind("kept/selected.rs"), Some(Kind::File));
    project.expanding_subtree = None;
    project.release_idle_listings(selected);
    assert!(cached.upgrade().is_none());
    assert_eq!(project.kind("kept/selected.rs"), Some(Kind::File));
    assert_eq!(
        project
            .lines("fixture", &mut |_: &str| panic!("panel reopened"))
            .unwrap(),
        rows
    );
    let mut reads = Vec::new();
    project.expand("src", &mut |p: &str| {
        reads.push(p.to_owned());
        Ok(data[p].clone())
    });
    assert_eq!(reads, ["src"]);
    assert!(project.is_expanded("src"));
    assert_eq!(project.kind("src/file.rs"), Some(Kind::File));
    project.collapse("src");
    project.release_idle_listings(None);
    project.invalidate(true);
    assert!(!project.listings.values().any(|row| matches!(row, Parked)));
}

#[test]
fn batched_removals_keep_the_same_subtrees_and_pending_expansion_as_separate_removals() {
    // Prefix lookalikes, nested malformed rows, and retained double slashes
    // require the exact same boundary rule as an explicit subtree clear.
    let directories = ["a", "a/x", "a/", "b", "", "/dir", "папка"];
    let cached = [
        "",
        "a",
        "a/",
        "a/x",
        "a/x/child",
        "a//child",
        "a-extra",
        "b/x",
        "a/other",
        "/dir",
        "different",
        "папка/leaf",
        "папка-other",
    ];
    let listing = |dirs: &[&str]| Listing {
        entries: dirs
            .iter()
            .map(|path| Entry::new(Cow::Borrowed(path), (*path).into(), Kind::Directory))
            .collect(),
        ..Listing::default()
    };
    let previous = listing(&directories);
    for mask in 0..1 << directories.len() {
        let remaining: Vec<_> = directories
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) == 0)
            .map(|(_, &path)| path)
            .collect();
        let current = listing(&remaining);
        for pending in [
            None,
            Some("a/x"),
            Some("a"),
            Some("a/"),
            Some(""),
            Some("other"),
        ] {
            let fixture = || Project {
                listings: cached.iter().map(|path| ((*path).into(), Parked)).collect(),
                expanded: cached
                    .iter()
                    .map(|path| ((*path).into(), Some(1)))
                    .collect(),
                expanding_subtree: pending.map(str::to_owned),
                heads: HashMap::new(),
            };
            let (mut expected, mut actual) = (fixture(), fixture());
            for folder in directories
                .iter()
                .filter(|folder| !remaining.contains(folder))
            {
                expected.forget_listings_below(folder);
                expected.clear_expanded_subtree(folder);
            }
            actual.remove_vanished(&previous, &current);
            assert_eq!(
                expected.expanded, actual.expanded,
                "mask={mask} pending={pending:?}"
            );
            assert_eq!(expected.expanding_subtree, actual.expanding_subtree);
            assert_eq!(
                expected.listings.keys().collect::<HashSet<_>>(),
                actual.listings.keys().collect::<HashSet<_>>(),
            );
        }
    }
}

#[test]
fn paused_expansion_does_not_pin_unrelated_collapsed_file_listings() {
    let folders = workspace(&[
        ("", &[("src", true), ("src-archive", true), ("kept", true)]),
        ("src", &[("waiting", true), ("note.rs", false)]),
        ("src/waiting", &[("done.rs", false)]),
        ("kept", &[("selected.rs", false)]),
    ]);
    let archive = || {
        let entries: Vec<_> = (0..1_000)
            .map(|i| {
                json!({"name":format!("file-{i}.rs"),
                "path":format!("src-archive/file-{i}.rs"), "kind":"file"})
            })
            .collect();
        Listing::parse(&json!({"entries":entries}))
    };
    let mut project = Project::default();
    project
        .lines("fixture", &mut |path: &str| match path {
            "src-archive" => Ok(archive()),
            _ => loader(&folders)(path),
        })
        .unwrap();
    let saved = Rc::downgrade(project.cached("src-archive").unwrap());
    assert_eq!(saved.upgrade().unwrap().entries.len(), 1_000);
    let revision = Rc::downgrade(project.cached("src").unwrap());

    project.expand_all("src", &mut |path: &str| {
        assert_eq!(path, "src/waiting");
        Err(proteus_extension::HttpPending.into())
    });
    assert_eq!(project.expanding_subtree.as_deref(), Some("src"));
    project.release_idle_listings(Some("kept/selected.rs"));
    let retained = saved.upgrade().map_or(0, |listing| listing.entries.len());
    eprintln!("unrelated collapsed file rows retained after close: {retained}");
    assert_eq!(retained, 0);
    assert!(matches!(project.listings["src-archive"], Parked));
    assert!(revision.upgrade().is_some());
    assert_eq!(project.kind("kept/selected.rs"), Some(Kind::File));

    // Resume the same expansion without warming the parked sibling again.
    let mut reads = Vec::new();
    let mut reopen = |path: &str| {
        reads.push(path.to_owned());
        loader(&folders)(path)
    };
    project.continue_expansion(&mut reopen);
    let rows = project.lines("fixture", &mut reopen).unwrap();
    assert_eq!(reads, ["src/waiting"]);
    assert!(project.expanding_subtree.is_none());
    assert_eq!(project.kind("src/waiting/done.rs"), Some(Kind::File));
    assert!(rows.iter().any(|row| row.path() == "src-archive"));
    assert!(rows.iter().any(|row| row.path() == "src/waiting/done.rs"));

    // An explicit navigation into the parked folder still reads its children.
    project.reveal("src-archive/file-0.rs");
    let mut selected_reads = Vec::new();
    project
        .lines("fixture", &mut |path: &str| {
            selected_reads.push(path.to_owned());
            assert_eq!(path, "src-archive");
            Ok(archive())
        })
        .unwrap();
    assert_eq!(selected_reads, ["src-archive"]);
    assert_eq!(project.kind("src-archive/file-0.rs"), Some(Kind::File));
}

#[test]
fn expand_all_pending_passes_borrow_the_cached_folder_paths_in_fifo_order() {
    let mut project = Project::default();
    let rows: Vec<_> = (0..255)
        .map(|i| json!({"name":format!("piece-{i:03}"),
            "path":format!("piece-{i:03}-{}", "component-".repeat(16)), "kind":"directory"}))
        .collect();
    let root = Listing::parse(&json!({"entries":rows}));
    let mut root = Some(root);
    let mut pending = |path: &str| {
        if path.is_empty() {
            Ok(root.take().expect("one root read"))
        } else {
            Err(proteus_extension::HttpPending.into())
        }
    };
    project.expand_all("", &mut pending);
    let paths: Vec<_> = project.cached("").unwrap().entries.iter()
        .map(|entry| Rc::clone(&entry.path)).collect();
    assert_eq!(paths.len(), 255);
    for _ in 0..3 {
        let mut index = 0;
        project.continue_expansion(&mut |folder: &str| {
            assert_eq!(folder, paths[index].as_ref());
            assert_eq!(folder.as_ptr(), paths[index].as_ptr(), "copied cached path");
            index += 1;
            Err(proteus_extension::HttpPending.into())
        });
        assert_eq!(index, 255);
        assert_eq!(project.open_paths().len(), 256);
        assert_eq!(project.expanding_subtree.as_deref(), Some(""));
    }
    let mut index = 0;
    project.continue_expansion(&mut |folder: &str| {
        assert_eq!(folder, paths[index].as_ref());
        index += 1;
        Ok(Listing::default())
    });
    assert_eq!(index, 255);
    assert!(project.expanding_subtree.is_none());
}

#[test]
fn unchanged_directory_refresh_keeps_the_listing_shared_with_mounted_rows() {
    let entries: Vec<_> = (0..1000).map(|index| {
        let name = format!("project-generated-component-{index:04}-source.rs");
        json!({"name":name,"path":name,"kind":"file"})
    }).collect();
    let response = json!({"workspace_path":"/fixture","entries":entries});
    let mut tree = Project::default();
    let mounted = tree.lines("fixture", &mut |_: &str| Ok(Listing::parse(&response))).unwrap();
    let first = tree.cached("").unwrap().clone();
    assert_eq!(mounted.len(), 1001);

    tree.invalidate(false);
    let revalidated = tree.lines("fixture", &mut |_: &str| Ok(Listing::parse(&response))).unwrap();
    let refreshed = tree.cached("").unwrap().clone();
    assert_eq!(mounted, revalidated);
    // A mounted panel keeps its row paths; equality alone won't make a
    // freshly decoded second set of path allocations stop being retained.
    let shared = mounted.iter().skip(1).zip(&refreshed.entries)
        .filter(|(row, entry)| Rc::ptr_eq(&row.path, &entry.path)).count();
    eprintln!("{shared} mounted paths shared after an equal refresh");
    assert_eq!(shared, 1000);
    assert!(Rc::ptr_eq(&first, &refreshed));

    // A changed row label with the exact same normalized path is not equal.
    let mut changed = response;
    changed["entries"][0]["name"] = json!("new display name");
    tree.invalidate(false);
    let (fresh, _) = tree.read_listing("", &mut |_: &str| Ok(Listing::parse(&changed)));
    let fresh = fresh.unwrap();
    assert!(!Rc::ptr_eq(&refreshed, &fresh));
    assert_eq!(fresh.entries[0].name(), "new display name");
}

#[test]
fn closing_a_wide_leaf_releases_rows_only_after_its_document_owner_leaves() {
    use proteus_extension::Host;

    let mut files = crate::Files::default();
    let host = Host::default();
    let data = workspace(&[
        ("", &[("build", true)]),
        ("build", &[("placeholder.rs", false)]),
    ]);
    files.project.lines("repo", &mut loader(&data)).unwrap();
    let entries: Vec<_> = (0..512)
        .map(|i| {
            let name = format!("artifact-{i:04}.rs");
            json!({"name":name,"path":format!("build/{name}"),"kind":"file"})
        })
        .collect();
    let long = Rc::new(Listing::parse(&json!({"entries":entries})));
    let weak = Rc::downgrade(&long);
    files.project.listings.insert("build".into(), Fresh(long));
    files.project.mark_open("build".into());
    files.track_document_view("other-window", Some("build/artifact-0017.rs"));
    files.file(&host, "build", "collapse");
    assert!(
        weak.upgrade().is_some(),
        "mounted document still uses this directory"
    );
    assert!(!files.project.is_expanded("build"));

    files.track_document_view("other-window", None);
    files.project.mark_open("build".into());
    files.file(&host, "build", "collapse");
    assert!(
        weak.upgrade().is_none(),
        "collapsed folder pinned all 512 listing rows"
    );
    assert!(matches!(files.project.listings.get("build"), Some(Parked)));
    assert!(!files.project.is_expanded("build"));
}
