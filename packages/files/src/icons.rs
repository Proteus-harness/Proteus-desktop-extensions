// Адаптировано из Zed: crates/theme/src/icon_theme.rs
//! Lucide icons of project entries, grouped like Zed's default icon theme.

use proteus_extension::{file_name_icon, file_suffix_icon};

/// Icon of a file or a symlink by its name and extension.
pub fn file(path: &str, symlink: bool) -> &'static str {
    if symlink {
        return "file-symlink";
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    // Only project overrides precede suffixes. In particular, these two
    // lockfiles must win over JSON/YAML; other locks use the suffix catalog.
    match name {
        "Containerfile" | "Dockerfile" | ".dockerignore" => return "container",
        "GNUmakefile" | "Justfile" | "Procfile" | ".bashrc" | ".zshrc" | ".profile"
        | ".bash_profile" | ".zprofile" | ".zshenv" => return "file-terminal",
        "package-lock.json" | "pnpm-lock.yaml" => return "file-lock",
        ".prettierrc" | ".eslintrc" => return "file-cog",
        "LICENSE" | "LICENCE" | "COPYING" | "README" | "AUTHORS" | "CHANGELOG" => {
            return "file-text";
        }
        _ => {}
    }
    let Some((stem, ext)) = name.rsplit_once('.').filter(|(_, ext)| !ext.is_empty()) else {
        return file_name_icon(name).unwrap_or("file");
    };
    // Most extensions already have their final ASCII spelling. Non-ASCII
    // still goes through the same Unicode lowercase mapping as before.
    let normalized;
    let suffix = if ext.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        ext
    } else {
        normalized = ext.to_lowercase();
        &normalized
    };
    if matches!(suffix, "yaml" | "yml")
        && (name.starts_with("docker-compose.")
            || matches!(
                stem,
                "compose" | "compose.override" | "compose.prod" | "compose.production"
            ))
    {
        return "container";
    }
    match suffix {
        "c++" | "h++" | "inl" | "ixx" | "cppm" | "kts" | "luau" | "pcss" | "sass" | "less"
        | "astro" | "cs" | "fs" | "dart" | "ex" | "exs" | "eex" | "heex" | "elm" | "erl"
        | "hrl" | "hs" | "jl" | "ml" | "mli" | "nim" | "nix" | "odin" | "r" | "scala" | "sc"
        | "sol" | "tcl" | "v" | "wgsl" | "metal" | "gleam" | "cr" | "coffee" | "graphql"
        | "gql" | "prisma" | "rkt" | "scm" | "clj" | "cljs" | "groovy" | "pl" | "pm" | "vy"
        | "ipynb" => "file-code",
        "json5" => "file-braces",
        "properties" | "editorconfig" | "tf" | "tfvars" | "hcl" => "file-cog",
        "mdx" | "doc" | "docx" | "odt" | "rtf" | "pdf" => "file-text",
        "nu" | "bat" | "cmd" => "file-terminal",
        "avif" | "heic" | "heif" | "tiff" | "psd" | "jxl" | "qoi" => "file-image",
        "aac" | "flac" | "m4a" | "mka" | "mp3" | "ogg" | "opus" | "wav" | "wma" | "wv" => {
            "file-music"
        }
        "avi" | "m4v" | "mkv" | "mov" | "mp4" | "webm" | "wmv" => "file-video-camera",
        "otf" | "ttf" | "woff" | "woff2" => "file-type",
        "tgz" | "rar" | "jar" => "file-archive",
        "xls" | "psv" | "ssv" => "file-spreadsheet",
        "sql" | "sqlite" | "sqlite3" | "db" | "mdb" | "accdb" => "database",
        "lockb" => "file-lock",
        "pem" | "key" | "crt" | "cer" | "p12" | "pfx" | "gpg" | "asc" => "file-key",
        "log" | "bak" => "file-clock",
        "xml" | "plist" | "hbs" => "file-code-corner",
        _ => file_suffix_icon(suffix)
            .or_else(|| file_name_icon(name))
            .unwrap_or("file"),
    }
}

/// A stable color per top-level branch regardless of sorting, paging or
/// folded paths. Reserve red, green and amber for Git status.
pub fn folder_tone(id: &str) -> &'static str {
    const COLORS: [&str; 6] = [
        "#638cd1", "#9980c5", "#4996ad", "#7c85cc", "#488f96", "#ad75a8",
    ];
    let hash = id
        .bytes()
        .take_while(|&b| b != b'/')
        .fold(0x811c9dc5u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x01000193)
        });
    COLORS[(hash as usize) % COLORS.len()]
}

pub fn folder(expanded: bool) -> &'static str {
    if expanded { "folder-open" } else { "folder" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_colors_do_not_depend_on_the_size_or_expansion_of_the_tree() {
        let mut colors = std::collections::HashSet::new();
        for i in 0..2500 {
            let id = format!("branch-{i}");
            let color = folder_tone(&id);
            assert_eq!(folder_tone(&format!("{id}/lib/tests")), color);
            colors.insert(color);
        }
        assert_eq!(colors.len(), 6);
    }

    #[test]
    fn icons_follow_zed_groups() {
        for (path, icon) in [
            ("src/main.rs", "file-code"),
            ("a/b.py", "file-code"),
            ("package.json", "file-braces"),
            ("Cargo.toml", "file-cog"),
            ("ci.yml", "file-cog"),
            ("README.md", "file-text"),
            ("Cargo.lock", "file-lock"),
            ("logo.PNG", "file-image"),
            ("tests/App.KT", "file-code"),
            ("certs/data.KEY", "file-key"),
            ("run.sh", "file-terminal"),
            ("Dockerfile", "container"),
            (".gitignore", "file-cog"),
            ("LICENSE", "file-text"),
            ("data.sqlite", "database"),
            ("noext", "file"),
        ] {
            assert_eq!(file(path, false), icon, "{path}");
        }
        assert_eq!(file("link", true), "file-symlink");
        assert_eq!((folder(true), folder(false)), ("folder-open", "folder"));
    }

    #[test]
    fn project_icons_compose_the_sdk_catalog_with_project_name_rules() {
        for (path, sdk, project) in [
            ("src/hello.RS", "file-code", "file-code"),
            ("justfile", "file-terminal", "file-terminal"),
            ("package-lock.json", "file-lock", "file-lock"),
            ("Package-lock.json", "file-braces", "file-braces"),
            ("pnpm-lock.yaml", "file-cog", "file-lock"),
            ("bun.lockb", "file", "file-lock"),
            (".editorconfig", "file", "file-cog"),
            (".git.rs", "file-cog", "file-code"),
            (".env.json", "file-cog", "file-braces"),
            (".rs", "file", "file-code"),
            (".git.unknown", "file-cog", "file-cog"),
            ("Dockerfile", "file-terminal", "container"),
            ("Dockerfile.rs", "file-code", "file-code"),
            ("compose.override.YML", "file-cog", "container"),
            ("src/db.sqlite3", "file", "database"),
        ] {
            assert_eq!(proteus_extension::file_icon(path), sdk, "{path}");
            assert_eq!(file(path, false), project, "{path}");
            assert_eq!(file(path, true), "file-symlink", "{path}");
        }
    }

    #[test]
    fn compose_icons_follow_the_final_yaml_extension() {
        for name in [
            "compose.yml",
            "compose.yaml",
            "docker-compose.yml",
            "docker-compose.yaml",
            "dev/compose.override.yaml",
            "dev/compose.prod.yaml",
            "dev/compose.production.yaml",
            "dev/docker-compose.override.yml",
        ] {
            assert_eq!(file(name, false), "container", "{name}");
        }
        for (name, expected) in [
            ("docs/docker-compose.md", "file-text"),
            ("compose.yaml.bak", "file-clock"),
            ("docker-compose.json", "file-braces"),
            ("compose.yml.lock", "file-lock"),
            ("compose.yml.txt", "file-text"),
            ("compose/ordinary.yaml", "file-cog"),
            ("compose.schema.yaml", "file-cog"),
            ("compose.notes.yml", "file-cog"),
        ] {
            assert_eq!(file(name, false), expected, "{name}");
        }
        assert_eq!(file("compose.override.yaml", true), "file-symlink");
    }
}
