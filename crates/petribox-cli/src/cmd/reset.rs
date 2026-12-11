//! `petri reset`: deletes the data a sandbox kept.

use crate::cmd::data_paths;
use crate::output;
use petribox_core::Result;
use petribox_core::images::reset_sandbox;
use serde_json::json;

#[derive(clap::Args)]
pub struct Args {
    /// The name from the sandbox's config file
    name: String,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: &Args) -> Result<bool> {
    let name = &args.name;
    reset_sandbox(&data_paths()?, name)?;
    if args.json {
        output::print_json(&json!({ "reset": name }));
    } else {
        output::say(&format!("Deleted sandbox '{name}'.\n"));
    }
    Ok(true)
}
