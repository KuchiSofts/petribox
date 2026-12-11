//! Paths inside a copy: relative, '/'-separated, made only of plain names.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    Empty,
    Absolute,
    BadComponent(String),
    TooLong,
}

impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PathError::Empty => write!(f, "an empty path"),
            PathError::Absolute => write!(f, "a path that is not relative"),
            PathError::BadComponent(c) => write!(f, "a path with the part {c:?}"),
            PathError::TooLong => write!(f, "a path that is too long"),
        }
    }
}

impl std::error::Error for PathError {}

/// The longest path the agent accepts, in bytes, and the longest name.
pub const MAX_PATH: usize = 4096;
pub const MAX_NAME: usize = 255;

pub fn check_relative(path: &str) -> Result<Vec<&str>, PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if path.len() > MAX_PATH {
        return Err(PathError::TooLong);
    }
    if path.starts_with('/') {
        return Err(PathError::Absolute);
    }
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts {
        let bad = part.is_empty()
            || *part == "."
            || *part == ".."
            || part.len() > MAX_NAME
            || part.contains(['\\', ':', '\0']);
        if bad {
            return Err(PathError::BadComponent(part.chars().take(64).collect()));
        }
    }
    Ok(parts)
}

/// `name`, or the first of "name (2)", "name (3)" ... that `taken` says is
/// free. Files get the number before their last extension. The result always
/// fits within `MAX_NAME` UTF-8 bytes, cut on a character boundary.
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool, is_dir: bool) -> String {
    if !taken(name) && name.len() <= MAX_NAME {
        return name.to_string();
    }
    // A leading dot starts a hidden name, not an extension.
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if !is_dir && dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    (2u64..)
        .map(|n| numbered_name(stem, ext, n))
        .find(|candidate| !taken(candidate))
        .expect("some number is free")
}

/// Builds `{stem} ({n}){ext}` cut cleanly to at most `MAX_NAME` bytes.
fn numbered_name(stem: &str, ext: &str, n: u64) -> String {
    let suffix = format!(" ({n})");
    if stem.len() + suffix.len() + ext.len() <= MAX_NAME {
        return format!("{stem}{suffix}{ext}");
    }
    if suffix.len() + ext.len() <= MAX_NAME {
        let keep = cut_utf8(stem, MAX_NAME - suffix.len() - ext.len());
        return format!("{keep}{suffix}{ext}");
    }
    let keep = cut_utf8(stem, MAX_NAME.saturating_sub(suffix.len()));
    format!("{keep}{suffix}")
}

/// The longest prefix of `text` that fits in `max_bytes` on a UTF-8 boundary.
fn cut_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_with_parent_root_nul_or_drive_are_refused() {
        for bad in [
            "",
            "/etc/passwd",
            "a/../b",
            "..",
            "a/./b",
            "a//b",
            "a\0b",
            "C:/x",
            r"a\b",
            "c:",
            "a/",
            ".",
        ] {
            assert!(check_relative(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            check_relative("app/bin/run.sh").unwrap(),
            ["app", "bin", "run.sh"]
        );
        assert_eq!(check_relative("שלום/תמונה.png").unwrap().len(), 2);
        assert_eq!(check_relative("..hidden").unwrap(), ["..hidden"]);
    }

    #[test]
    fn a_component_over_255_bytes_is_refused() {
        let name = "א".repeat(128); // 256 bytes
        assert!(check_relative(&name).is_err());
        assert!(check_relative(&"a".repeat(255)).is_ok());
        let deep = vec!["d"; 3000].join("/");
        assert_eq!(check_relative(&deep), Err(PathError::TooLong));
    }

    #[test]
    fn taken_names_get_a_number_before_the_extension() {
        let taken = |n: &str| ["report.pdf", "report (2).pdf", "tools"].contains(&n);
        assert_eq!(unique_name("report.pdf", taken, false), "report (3).pdf");
        assert_eq!(unique_name("tools", taken, true), "tools (2)");
        assert_eq!(unique_name(".bashrc", taken, false), ".bashrc");
        assert_eq!(
            unique_name(".bashrc", |n| n == ".bashrc", false),
            ".bashrc (2)"
        );
        assert_eq!(
            unique_name("archive.tar.gz", |n| n == "archive.tar.gz", false),
            "archive.tar (2).gz"
        );
        assert_eq!(unique_name("v1.2", |n| n == "v1.2", true), "v1.2 (2)");
        // A second copy of a name at the limit stays within it, cut on a
        // letter, never inside one.
        let long = format!("{}.txt", "א".repeat(125));
        assert_eq!(long.len(), 254);
        let second = unique_name(&long, |n| n == long, false);
        assert!(second.len() <= MAX_NAME, "{}", second.len());
        assert!(second.ends_with(" (2).txt"), "{second}");
        assert!(second.starts_with("אא"));
        let folder = "b".repeat(255);
        let second = unique_name(&folder, |n| n == folder, true);
        assert_eq!(second.len(), MAX_NAME);
        assert!(second.ends_with(" (2)"));
    }

    #[test]
    fn unique_name_caps_long_extensions_and_four_byte_utf8() {
        // Extension alone near the limit still produces a valid <= 255 byte name.
        let long_ext = format!("a.{}", "x".repeat(253));
        assert_eq!(long_ext.len(), MAX_NAME);
        let second = unique_name(&long_ext, |n| n == long_ext, false);
        assert!(second.len() <= MAX_NAME, "{}", second.len());
        assert!(second.contains(" (2)"));

        // 4-byte emoji characters never split across UTF-8 boundaries.
        let emojis = format!("{}.md", "🦀".repeat(63));
        assert_eq!(emojis.len(), 255);
        let copy = unique_name(&emojis, |n| n == emojis, false);
        assert!(copy.len() <= MAX_NAME, "{}", copy.len());
        assert!(copy.ends_with(" (2).md"));
        assert!(copy.starts_with('🦀'));
    }
}
