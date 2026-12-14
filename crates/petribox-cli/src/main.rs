//! `petri`: throwaway virtual machines for testing software.

mod cmd;
mod output;

use clap::{Parser, Subcommand};
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "petri",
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
    /// Build, list or delete the system images sandboxes start from
    Image(cmd::image::Args),
    /// Start a sandbox
    Run(cmd::run::Args),
    /// Show the sandboxes that are running
    List(cmd::list::Args),
    /// Close a sandbox
    Stop(cmd::stop::Args),
    /// Delete the data a sandbox kept
    Reset(cmd::reset::Args),
    /// Pack a kept sandbox into one .petribox file to share
    Export(cmd::share::ExportArgs),
    /// Open a shared .petribox file as a kept sandbox
    Import(cmd::share::ImportArgs),
    /// Save a picture of a sandbox's screen
    Screenshot(cmd::screenshot::Args),
    /// Copy files and folders onto a sandbox's Desktop
    Copy(cmd::copy::Args),
    /// Copy a file or folder out of a sandbox into a new folder
    CopyOut(cmd::copy_out::Args),
    /// Run a program in a sandbox and print its output
    Exec(cmd::exec::Args),
    /// Record a sandbox process's CPU and memory over time
    Watch(cmd::watch::Args),
    /// Install a newer Petribox release
    Update(cmd::update::Args),
    #[command(hide = true)]
    Supervise,
}

fn main() -> ExitCode {
    // The start time of a sandbox is measured from here.
    let started = Instant::now();
    match Cli::parse().command {
        Command::Setup(args) => finish(args.json, cmd::setup::run(&args)),
        Command::Image(args) => finish(args.json, cmd::image::run(&args)),
        Command::Run(args) => finish(args.json, cmd::run::run(&args, started)),
        Command::List(args) => finish(args.json, cmd::list::run(&args)),
        Command::Stop(args) => finish(args.json, cmd::stop::run(&args)),
        Command::Reset(args) => finish(args.json, cmd::reset::run(&args)),
        Command::Export(args) => finish(args.json, cmd::share::export(&args)),
        Command::Import(args) => finish(args.json, cmd::share::import(&args)),
        Command::Screenshot(args) => finish(args.json, cmd::screenshot::run(&args)),
        Command::Copy(args) => finish(args.json, cmd::copy::run(&args)),
        Command::CopyOut(args) => finish(args.json, cmd::copy_out::run(&args)),
        Command::Exec(args) => cmd::exec::run(&args),
        Command::Watch(args) => finish(args.json, cmd::watch::run(&args)),
        Command::Update(args) => finish(args.json, cmd::update::run(&args)),
        Command::Supervise => cmd::supervise::run(started),
    }
}

/// A command reports whether it reached its goal. Exit code 0 means it did,
/// 1 means it did not or it failed with an error.
fn finish(json: bool, result: petribox_core::Result<bool>) -> ExitCode {
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => output::fail(json, &error),
    }
}
