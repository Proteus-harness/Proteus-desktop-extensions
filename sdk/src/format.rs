/// Compact token count: `950`, `14k`, `1.2M`; `—` when unknown.
pub fn tokens(value: Option<f64>) -> String {
    match value {
        None => "—".to_owned(),
        Some(value) if value < 1000. => format!("{value:.0}"),
        Some(value) if value < 1_000_000. => format!("{:.0}k", value / 1000.),
        Some(value) => format!("{:.1}M", value / 1_000_000.),
    }
}

/// Exact number with thin-space thousands: `14 021`; `—` when unknown.
pub fn exact(value: Option<i64>) -> String {
    let Some(value) = value else {
        return "—".to_owned();
    };
    if (-999..=999).contains(&value) {
        return value.to_string();
    }

    // The temporary decimal representation fits on the stack even for
    // i64::MIN (19 digits plus sign). Only the grouped label needs ownership.
    use std::io::Write as _;
    let mut ascii = [0; 20];
    let mut spare = ascii.as_mut_slice();
    write!(&mut spare, "{value}").expect("i64 decimal fits into 20 bytes");
    let len = 20 - spare.len();
    let digits = std::str::from_utf8(&ascii[..len]).expect("i64 decimal is ASCII");
    let sign = usize::from(value < 0);
    let separators = (digits.len() - sign - 1) / 3;
    const SEPARATOR: char = '\u{202f}';
    let first_group = digits.len() - separators * 3;
    let mut out = String::with_capacity(digits.len() + separators * SEPARATOR.len_utf8());
    out.push_str(&digits[..first_group]);
    // The decimal digits are ASCII, so these are also UTF-8 boundaries.
    for start in (first_group..digits.len()).step_by(3) {
        out.push(SEPARATOR);
        out.push_str(&digits[start..start + 3]);
    }
    out
}

/// Lucide icon for a file by its name and extension.
pub fn file_icon(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    if let Some(icon) = file_name_icon(name) {
        return icon;
    }
    let suffix = match name.rfind('.') {
        Some(dot) if dot > 0 => &name[dot + 1..],
        _ => return "file",
    };
    // The ordinary spelling already matches the catalog. Keep Unicode
    // lowercase mappings for names such as `app.Kt`.
    let lower = suffix
        .bytes()
        .any(|b| !b.is_ascii() || b.is_ascii_uppercase())
        .then(|| suffix.to_lowercase());
    file_suffix_icon(lower.as_deref().unwrap_or(suffix)).unwrap_or("file")
}

/// A built-in basename override, independent of the suffix catalog.
pub fn file_name_icon(name: &str) -> Option<&'static str> {
    if matches!(
        name,
        "Cargo.lock" | "package-lock.json" | "yarn.lock" | "poetry.lock" | "uv.lock"
    ) {
        return Some("file-lock");
    }
    if matches!(name, "Makefile" | "Dockerfile" | "justfile") {
        return Some("file-terminal");
    }
    if name.starts_with(".git") || name.starts_with(".env") {
        return Some("file-cog");
    }
    None
}

/// A standard icon for a lowercase suffix, without its leading dot.
/// Extensions can layer their own exact names and suffixes without re-parsing a path.
pub fn file_suffix_icon(suffix: &str) -> Option<&'static str> {
    Some(match suffix {
        "rs" | "py" | "pyi" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "c"
        | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "go" | "java" | "kt" | "swift"
        | "rb" | "php" | "lua" | "zig" | "css" | "scss" | "html" | "htm" | "vue" | "svelte" => {
            "file-code"
        }
        "json" | "jsonc" | "jsonl" => "file-braces",
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" => "file-cog",
        "md" | "markdown" | "txt" | "rst" | "adoc" => "file-text",
        "sh" | "bash" | "zsh" | "fish" | "ps1" => "file-terminal",
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" | "bmp" => "file-image",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "7z" | "zst" => "file-archive",
        "csv" | "tsv" | "xlsx" | "ods" => "file-spreadsheet",
        "diff" | "patch" => "file-diff",
        "lock" => "file-lock",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Track allocations only on this test thread and only around exact().
    struct Counter;

    thread_local! {
        static CALLS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    unsafe impl std::alloc::GlobalAlloc for Counter {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            let _ = CALLS.try_with(|calls| {
                if let Some(count) = calls.get() {
                    calls.set(Some(count + 1));
                }
            });
            unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::GlobalAlloc::dealloc(&std::alloc::System, ptr, layout) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counter = Counter;

    #[test]
    fn exact_token_counts_allocate_only_the_published_text() {
        let values = [
            i64::MIN,
            -1_000_001,
            -999,
            0,
            999,
            1000,
            1_000_001,
            i64::MAX,
        ];
        let expected = [
            "-9 223 372 036 854 775 808",
            "-1 000 001",
            "-999",
            "0",
            "999",
            "1 000",
            "1 000 001",
            "9 223 372 036 854 775 807",
        ];
        let mut total = 0;
        for _ in 0..512 {
            for (number, label) in values.into_iter().zip(expected) {
                CALLS.set(Some(0));
                let rendered = exact(Some(number));
                total += CALLS.replace(None).unwrap();
                assert_eq!(rendered, label);
            }
        }
        assert_eq!(total, 512 * values.len(), "one owned output per count");
    }

    #[test]
    fn formats_numbers_and_icons() {
        assert_eq!(tokens(Some(14021.)), "14k");
        assert_eq!(tokens(Some(1_250_000.)), "1.2M");
        assert_eq!(tokens(None), "—");
        assert_eq!(exact(Some(1_234_567)), "1\u{202f}234\u{202f}567");
        assert_eq!(exact(Some(12)), "12");
        assert_eq!(file_icon("src/main.rs"), "file-code");
        assert_eq!(file_icon("src/app.TSX"), "file-code");
        assert_eq!(file_icon("app.Kt"), "file-code");
        assert_eq!(file_icon("app.ＪＳ"), "file");
        assert_eq!(file_icon(".rs"), "file");
        assert_eq!(file_icon("Cargo.lock"), "file-lock");
        assert_eq!(file_icon(".gitignore"), "file-cog");
        assert_eq!(file_icon("LICENSE"), "file");
    }
}
