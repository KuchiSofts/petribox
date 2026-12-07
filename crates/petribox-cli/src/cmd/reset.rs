//! `petri reset`: deletes the data a sandbox kept.

use crate::cmd::data_paths;
use crate::output;
use petribox_core::config::check_sandbox_name;
use petribox_core::supervisor::lock_sandbox;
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
    // The name becomes a folder to delete, so it is checked before anything
    // else looks at it.
    check_sandbox_name(name)?;
    let dir = data_paths()?.sandbox_dir(name);
    if !dir.is_dir() {
        return Err(Error::NoSuchSandbox(name.clone()));
    }
    // Fails with `Busy` while the sandbox runs. The lock file is inside the
    // folder, so it is let go before the delete.
    drop(lock_sandbox(&dir, name)?);
    std::fs::remove_dir_all(&dir).map_err(|e| Error::io("deleting the sandbox", e))?;
    if args.json {
        output::print_json(&json!({ "reset": name }));
    } else {
        output::say(&format!("Deleted sandbox '{name}'.\n"));
    }
    Ok(true)
}
