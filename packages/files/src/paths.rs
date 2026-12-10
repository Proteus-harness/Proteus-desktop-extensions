//! Workspace-relative paths (`""` is the session folder) and syntax names.

/// Ancestors from the nearest one up to the session folder: `a/b/c` → `a/b`, `a`, `""`.
pub fn parents(path: &str) -> impl Iterator<Item = &str> {
    let mut current = path.trim_end_matches('/');
    std::iter::from_fn(move || {
        if current.is_empty() {
            return None;
        }
        current = parent(current);
        Some(current)
    })
}

pub fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |index| &path[..index])
}

pub fn name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// `path` itself or a path below it.
pub fn within(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// A name or `sub/name` typed by the user below `folder`; `None` when it
/// leaves the folder or is empty.
pub fn join(folder: &str, typed: &str) -> Option<String> {
    let typed = typed.trim().trim_matches('/');
    let mut parts = typed.split('/').filter(|part| !part.is_empty());
    let first = parts.next()?;
    let invalid = |part| matches!(part, "." | "..");
    if invalid(first) {
        return None;
    }
    // Keep speculative reservation small. A long malformed name must not
    // allocate an output buffer before its components have been checked.
    const EAGER_CAPACITY: usize = 4096;
    let prefix_len = folder.len() + usize::from(!folder.is_empty());
    let bound = prefix_len + typed.len();
    let capacity = if bound <= EAGER_CAPACITY {
        bound
    } else {
        parts
            .clone()
            .try_fold(prefix_len + first.len(), |len, part| {
                (!invalid(part)).then(|| len + 1 + part.len())
            })?
    };
    let mut path = String::with_capacity(capacity);
    if !folder.is_empty() {
        path.push_str(folder);
        path.push('/');
    }
    path.push_str(first);
    for part in parts {
        if invalid(part) {
            return None;
        }
        path.push('/');
        path.push_str(part);
    }
    Some(path)
}

/// Absolute path of a workspace entry in the session folder `cwd`.
pub fn absolute(cwd: &str, path: &str) -> String {
    let cwd = cwd.trim_end_matches('/');
    if path.is_empty() && !cwd.is_empty() {
        return cwd.to_owned();
    }
    let mut absolute = String::with_capacity(cwd.len() + 1 + path.len());
    absolute.push_str(cwd);
    absolute.push('/');
    absolute.push_str(path);
    absolute
}

/// `path` moved from `from` to `to` when it lies below `from`.
pub fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    (!from.is_empty() && within(path, from)).then(|| format!("{to}{}", &path[from.len()..]))
}

pub fn language(path: &str) -> &'static str {
    let name = name(path);
    if matches!(name, "Cargo.lock" | "Pipfile") {
        return "toml";
    }
    if matches!(
        name,
        "Makefile" | "Dockerfile" | ".bashrc" | ".zshrc" | ".profile"
    ) {
        return "bash";
    }
    let suffix = match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => &name[dot + 1..],
        _ => return "text",
    };
    // Borrow suffixes already in catalog form. Keep the Unicode fold for
    // uncommon names such as a Markdown suffix containing a Kelvin sign.
    let normalized = suffix
        .bytes()
        .any(|byte| !byte.is_ascii() || byte.is_ascii_uppercase())
        .then(|| suffix.to_lowercase());
    let suffix = normalized.as_deref().unwrap_or(suffix);
    match suffix {
        "rs" => "rust",
        "py" | "pyi" => "python",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "json" | "jsonc" | "jsonl" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "bash",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "go" => "go",
        "css" | "scss" => "css",
        "html" | "htm" => "html",
        "md" | "markdown" => "markdown",
        "sql" => "sql",
        "diff" | "patch" => "diff",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parents_end_at_the_session_folder() {
        assert!(parents("a/b/c").eq(["a/b", "a", ""]));
        assert!(parents("a").eq([""]));
        assert!(parents("папка//leaf///").eq(["папка/", "папка", ""]));
        assert!(parents("/папка/leaf").eq(["/папка", ""]));
        assert_eq!(parents("").next(), None);
        assert_eq!(parents("///").next(), None);
        assert_eq!(
            (name("a/b.rs"), parent("a/b.rs"), parent("b")),
            ("b.rs", "a", "")
        );
    }

    #[test]
    fn joins_typed_names_below_a_folder() {
        assert_eq!(join("", " notes.md "), Some("notes.md".to_owned()));
        assert_eq!(join("src", "a//b.rs/"), Some("src/a/b.rs".to_owned()));
        assert_eq!(join("src", "../x"), None);
        assert_eq!(join("src", " / "), None);
        assert_eq!(absolute("/w/p/", "src/a.rs"), "/w/p/src/a.rs");
        assert_eq!(absolute("/w/p", ""), "/w/p");
        assert_eq!(absolute("/", "a"), "/a");
    }

    #[test]
    fn moves_paths_below_a_renamed_folder() {
        assert!(within("src/a.rs", "src") && within("src", "src") && within("x", ""));
        assert!(!within("srcs/a.rs", "src"));
        assert_eq!(moved("src/a.rs", "src", "lib"), Some("lib/a.rs".to_owned()));
        assert_eq!(moved("srcs", "src", "lib"), None);
    }

    #[test]
    fn languages_follow_names_and_suffixes() {
        assert_eq!(language("Cargo.lock"), "toml");
        assert_eq!(language("src/X.HPP"), "cpp");
        assert_eq!(language("заметки.md"), "markdown");
        assert_eq!(language("заметки.marKdown"), "markdown");
        assert_eq!(language("src/unknown.ｍｄ"), "text");
        assert_eq!(language("LICENSE"), "text");
    }
}
