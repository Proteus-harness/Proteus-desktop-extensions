// Адаптировано из Zed: crates/theme/src/icon_theme.rs
//! Lucide icons of project entries, grouped like Zed's default icon theme.

use proteus_extension::file_icon;

/// Whole file names override the suffix, with exact casing.
fn stem_icon(name: &str) -> Option<&'static str> {
    Some(match name {
        "Containerfile" | "Dockerfile" | ".dockerignore" => "container",
        "Makefile" | "GNUmakefile" | "justfile" | "Justfile" | "Procfile" | ".bashrc"
        | ".zshrc" | ".profile" | ".bash_profile" | ".zprofile" | ".zshenv" => "file-terminal",
        "Cargo.lock" | "package-lock.json" | "yarn.lock" | "poetry.lock" | "uv.lock"
        | "pnpm-lock.yaml" | "Gemfile.lock" | "bun.lockb" => "file-lock",
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" | ".editorconfig"
        | ".prettierrc" | ".eslintrc" => "file-cog",
        "LICENSE" | "LICENCE" | "COPYING" | "README" | "AUTHORS" | "CHANGELOG" => "file-text",
        _ => return None,
    })
}

/// Icon of a file or a symlink by its name and extension.
pub fn file(path: &str, symlink: bool) -> &'static str {
    if symlink {
        return "file-symlink";
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    if let Some(icon) = stem_icon(name) {
        return icon;
    }
    let Some((stem, ext)) = name.rsplit_once('.').filter(|(_, ext)| !ext.is_empty()) else {
        return file_icon(path);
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
        "rs" | "py" | "pyi" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "c"
        | "h" | "cc" | "cpp" | "cxx" | "c++" | "h++" | "hpp" | "hh" | "hxx" | "inl" | "ixx"
        | "cppm" | "go" | "java" | "kt" | "kts" | "swift" | "rb" | "php" | "lua" | "luau"
        | "zig" | "css" | "pcss" | "scss" | "sass" | "less" | "html" | "htm" | "vue" | "svelte"
        | "astro" | "cs" | "fs" | "dart" | "ex" | "exs" | "eex" | "heex" | "elm" | "erl"
        | "hrl" | "hs" | "jl" | "ml" | "mli" | "nim" | "nix" | "odin" | "r" | "scala" | "sc"
        | "sol" | "tcl" | "v" | "wgsl" | "metal" | "gleam" | "cr" | "coffee" | "graphql"
        | "gql" | "prisma" | "rkt" | "scm" | "clj" | "cljs" | "groovy" | "pl" | "pm" | "vy"
        | "ipynb" => "file-code",
        "json" | "jsonc" | "json5" | "jsonl" => "file-braces",
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "properties" | "env"
        | "editorconfig" | "tf" | "tfvars" | "hcl" => "file-cog",
        "md" | "markdown" | "mdx" | "txt" | "rst" | "adoc" | "doc" | "docx" | "odt" | "rtf"
        | "pdf" => "file-text",
        "sh" | "bash" | "zsh" | "fish" | "nu" | "ps1" | "bat" | "cmd" => "file-terminal",
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" | "bmp" | "avif" | "heic"
        | "heif" | "tiff" | "psd" | "jxl" | "qoi" => "file-image",
        "aac" | "flac" | "m4a" | "mka" | "mp3" | "ogg" | "opus" | "wav" | "wma" | "wv" => {
            "file-music"
        }
        "avi" | "m4v" | "mkv" | "mov" | "mp4" | "webm" | "wmv" => "file-video-camera",
        "otf" | "ttf" | "woff" | "woff2" => "file-type",
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "zst" | "rar" | "jar" => {
            "file-archive"
        }
        "csv" | "tsv" | "xls" | "xlsx" | "ods" | "psv" | "ssv" => "file-spreadsheet",
        "sql" | "sqlite" | "sqlite3" | "db" | "mdb" | "accdb" => "database",
        "diff" | "patch" => "file-diff",
        "lock" | "lockb" => "file-lock",
        "pem" | "key" | "crt" | "cer" | "p12" | "pfx" | "gpg" | "asc" => "file-key",
        "log" | "bak" => "file-clock",
        "xml" | "plist" | "hbs" => "file-code-corner",
        _ => file_icon(path),
    }
}

pub fn folder(expanded: bool) -> &'static str {
    if expanded { "folder-open" } else { "folder" }
}

#[cfg(test)]
mod tests {
    use super::*;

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
