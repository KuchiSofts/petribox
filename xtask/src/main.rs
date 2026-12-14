//! Developer commands for this repository. Run with `cargo xtask <command>`.

mod agent;
mod bench;
mod budget;
mod privacy;

use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask privacy-check [--staged]
       cargo xtask bench-start [--runs 10] [--headless]
       cargo xtask agent
       cargo xtask budget [--minutes 30]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("privacy-check") => privacy_check(args.iter().any(|a| a == "--staged")),
        Some("bench-start") => match bench::bench_start(repo_root(), &args[1..]) {
            Ok(_) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("bench-start: {error}");
                ExitCode::FAILURE
            }
        },
        Some("budget") => match budget::budget(repo_root(), &args[1..]) {
            Ok(verdict) if verdict.problems.is_empty() => ExitCode::SUCCESS,
            Ok(verdict) => {
                for problem in &verdict.problems {
                    eprintln!("budget: {problem}");
                }
                ExitCode::FAILURE
            }
            Err(error) => {
                eprintln!("budget: {error}");
                ExitCode::FAILURE
            }
        },
        Some("agent") => match agent::build(repo_root()) {
            Ok(binaries) => {
                for binary in binaries {
                    println!("{}", binary.display());
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("agent: {error}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the repo")
}

fn privacy_check(staged: bool) -> ExitCode {
    match privacy::scan_repo(repo_root(), staged) {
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
