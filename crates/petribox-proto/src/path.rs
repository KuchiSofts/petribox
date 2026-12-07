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
/// free. Files get the number before their last extension.
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool, is_dir: bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    // A leading dot starts a hidden name, not an extension.
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if !is_dir && dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    (2u64..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !taken(candidate))
        .expect("some number is free")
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
    }
}
