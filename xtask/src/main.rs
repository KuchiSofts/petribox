//! Developer commands for this repository. Run with `cargo xtask <command>`.

mod privacy;

use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask privacy-check [--staged]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("privacy-check") => privacy_check(args.iter().any(|a| a == "--staged")),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn privacy_check(staged: bool) -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the repo");
    match privacy::scan_repo(root, staged) {
        Ok(findings) if findings.is_empty() => ExitCode::SUCCESS,
        Ok(findings) => {
            for finding in &findings {
                eprintln!("{finding}");
            }
            eprintln!(
                "privacy-check: {} finding(s). Nothing personal may be committed.",
                findings.len()
            );
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("privacy-check could not run: {error}");
            ExitCode::FAILURE
        }
    }
}
