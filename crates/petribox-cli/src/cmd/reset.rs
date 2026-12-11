//! `petri reset`: deletes the data a sandbox kept.

use crate::cmd::data_paths;
use crate::output;
use petribox_core::images::reset_sandbox;
use petribox_core::{Error, Result};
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
    if let Err(err) = reset_sandbox(&data_paths()?, name) {
        return Err(match err {
            Error::NoSuchSandbox(missing) => Error::Remote {
                code: "no_such_sandbox",
                message: format!("no saved sandbox named '{missing}'."),
            },
            other => other,
        });
    }
    if args.json {
        output::print_json(&json!({ "reset": name }));
    } else {
        output::say(&format!("Deleted sandbox '{name}'.\n"));
    }
    Ok(true)
}
