//! `vsb`: throwaway virtual machines for testing software.

mod cmd;
mod output;

use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "vsb",
    version,
    about = "Throwaway virtual machines for testing your software"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check that this PC can run sandboxes and install what is missing
    Setup(cmd::setup::Args),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Setup(args) => finish(args.json, cmd::setup::run(&args)),
    }
}

/// A command reports whether it reached its goal. Exit code 0 means it did,
/// 1 means it did not or it failed with an error.
fn finish(json: bool, result: vsb_core::Result<bool>) -> ExitCode {
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => output::fail(json, &error),
    }
}
