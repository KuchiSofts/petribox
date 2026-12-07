//! What every command shares when it prints.

use petribox_core::Error;
use petribox_core::paths::{redact_home, scrub};
use serde::Serialize;
use serde_json::json;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

/// The error object every command prints with `--json` when it fails.
pub fn error_json(err: &Error) -> String {
    let message = scrub(&err.to_string());
    json!({"error": {"code": err.code(), "message": message}}).to_string()
}

/// Prints the error, as JSON on stdout when asked and as text on stderr
/// otherwise, and ends the program with exit code 1.
pub fn fail(json: bool, err: &Error) -> ! {
    if json {
        println!("{}", error_json(err));
    } else {
        eprintln!("error: {}", scrub(&err.to_string()));
    }
    std::process::exit(1)
}

/// Writes text for the user. Whoever was reading may be gone, for example
/// when the output was piped into a program that has ended, and that must
/// not stop a sandbox from being cleaned up.
pub fn say(text: &str) {
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

pub fn print_json<T: Serialize>(value: &T) {
    let line = serde_json::to_string(value).expect("output types hold plain data");
    say(&format!("{line}\n"));
}

/// Rows of text as a table: each column as wide as its widest cell, two
/// spaces between columns, one line per row.
pub fn columns<const N: usize>(rows: &[[String; N]]) -> String {
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
    let widths: Vec<usize> = (0..N).map(|column| width(column).unwrap_or(0)).collect();
    let mut text = String::new();
    for row in rows {
        let cells: Vec<String> = (0..N)
            .map(|i| format!("{:<1$}", row[i], widths[i]))
            .collect();
        text.push_str(cells.join("  ").trim_end());
        text.push('\n');
    }
    text
}

fn show_path_from(path: &Path, home: Option<OsString>) -> String {
    redact_home(path, Path::new(&home.unwrap_or_default()))
}

/// A path as text for the user, with the home folder written as `~` so that
/// pasted output does not carry the account name.
pub fn show_path(path: &Path) -> String {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    show_path_from(path, std::env::var_os(variable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_core::Error;

    #[test]
    fn error_text_does_not_name_the_home_folder() {
        let Some(home) = petribox_core::paths::home_dir() else {
            return;
        };
        let error = Error::Engine(format!("cannot open {}", home.join("x.png").display()));
        let v: serde_json::Value = serde_json::from_str(&error_json(&error)).unwrap();
        let message = v["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("engine: cannot open ~"), "{message}");
        assert!(!message.contains(&*home.to_string_lossy()));
    }

    #[test]
    fn errors_as_json() {
        assert_eq!(
            error_json(&Error::Unsupported("windows11".into())),
            r#"{"error":{"code":"unsupported","message":"windows11 is not supported yet"}}"#
        );
    }

    #[test]
    fn paths_are_shown_without_the_home_folder() {
        let home = std::path::Path::new("H:/people/me");
        let shown = show_path_from(&home.join("data"), Some(home.as_os_str().to_owned()));
        assert_eq!(shown, format!("~{}data", std::path::MAIN_SEPARATOR));
        assert_eq!(
            show_path_from(std::path::Path::new("Z:/else"), None),
            "Z:/else"
        );
    }
}
