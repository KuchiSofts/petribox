//! `petri export` and `petri import`: a kept sandbox as one file to share.

use crate::cmd::{data_paths, engine};
use crate::output;
use petribox_core::Result;
use petribox_core::images::utc_timestamp;
use petribox_core::share::{self, ShareHeader};
use petribox_engine_qemu::share::{check_disk, flatten_disk};
use serde_json::json;
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(clap::Args)]
pub struct ExportArgs {
    /// The name of the kept sandbox
    name: String,
    /// The file to write [default: <name>.petribox in this folder]
    file: Option<PathBuf>,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args)]
pub struct ImportArgs {
    /// A .petribox file
    file: PathBuf,
    /// The name of the new kept sandbox [default: made from the file name]
    #[arg(long)]
    name: Option<String>,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

pub fn export(args: &ExportArgs) -> Result<bool> {
    let paths = data_paths()?;
    let q = engine(&paths)?.install;
    let file = args
        .file
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{}.{}", args.name, share::EXTENSION)));
    if !args.json {
        output::say(&format!(
            "Packing sandbox '{}' into {}. This takes a few minutes.\n",
            args.name,
            file.display()
        ));
    }
    let header = share::export_sandbox(
        &paths,
        &args.name,
        &file,
        false,
        env!("CARGO_PKG_VERSION"),
        &utc_timestamp(SystemTime::now()),
        &|from, to| flatten_disk(&q, from, to),
    )?;
    report(args.json, "exported", &args.name, &file, &header);
    if !args.json {
        output::say(&format!("{}\n", share::notice()));
    }
    Ok(true)
}

pub fn import(args: &ImportArgs) -> Result<bool> {
    let paths = data_paths()?;
    let q = engine(&paths)?.install;
    let (name, header) =
        share::import_sandbox(&paths, &args.file, args.name.as_deref(), &|disk| {
            check_disk(&q, disk)
        })?;
    report(args.json, "imported", &name, &args.file, &header);
    if !args.json {
        output::say(&format!(
            "Open it in the Petribox app, under the sandboxes you kept, or start it with a \
             config file that has name = \"{name}\" and persist = true.\n"
        ));
    }
    Ok(true)
}

fn report(json: bool, done: &str, name: &str, file: &std::path::Path, header: &ShareHeader) {
    if json {
        output::print_json(&json!({
            done: name,
            "file": file,
            "os": header.os,
            "release": header.release,
            "disk_bytes": header.disk_bytes,
        }));
    } else {
        let mib = header.disk_bytes / (1024 * 1024);
        output::say(&format!(
            "Sandbox '{name}' ({}, {mib} MiB) {done}: {}\n",
            header.os,
            file.display()
        ));
    }
}
