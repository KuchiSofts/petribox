//! What every command shares when it prints.

use serde::Serialize;
use serde_json::json;
use std::ffi::OsString;
use std::path::Path;
use vsb_core::Error;
use vsb_core::paths::redact_home;

/// The error object every command prints with `--json` when it fails.
pub fn error_json(err: &Error) -> String {
    json!({"error": {"code": err.code(), "message": err.to_string()}}).to_string()
}

/// Prints the error, as JSON on stdout when asked and as text on stderr
/// otherwise, and ends the program with exit code 1.
pub fn fail(json: bool, err: &Error) -> ! {
    if json {
        println!("{}", error_json(err));
    } else {
        eprintln!("error: {err}");
    }
    std::process::exit(1)
}

pub fn print_json<T: Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string(value).expect("output types hold plain data")
    );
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
    use vsb_core::Error;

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
