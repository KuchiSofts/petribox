//! `petri screenshot`: saves what a sandbox's screen shows.

use crate::cmd::{data_paths, run_dir_of};
use crate::output;
use petribox_core::control::{Request, request};
use petribox_core::{Error, Result};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

/// The engine gets 5 seconds to write the picture. This leaves room for it.
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(clap::Args)]
pub struct Args {
    /// The id that `petri list` shows
    id: String,
    /// Where to save the picture, as a PNG file
    file: PathBuf,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: &Args) -> Result<bool> {
    let run_dir = run_dir_of(&data_paths()?, &args.id)?;
    // The sandbox's own process writes the file, and its working folder is
    // not this one.
    let file =
        std::path::absolute(&args.file).map_err(|e| Error::io("reading the file name", e))?;
    request(
        &run_dir,
        &Request::Screenshot { path: file.clone() },
        TIMEOUT,
    )?;
    let shown = output::show_path(&file);
    if args.json {
        output::print_json(&json!({ "path": shown }));
    } else {
        output::say(&format!("Saved {shown}\n"));
    }
    Ok(true)
}
