//! `petri copy`: copies files and folders onto a sandbox's Desktop. Copies
//! go one way, into the sandbox. Links are never followed.

use crate::cmd::{data_paths, run_dir_of};
use crate::output;
use petribox_core::control::copy_in;
use petribox_core::{Error, Result};
use serde_json::json;
use std::io::IsTerminal;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// The id that `petri list` shows
    pub id: String,
    /// Files and folders to copy onto the sandbox's Desktop
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: &Args) -> Result<bool> {
    let run_dir = run_dir_of(&data_paths()?, &args.id)?;
    // The sandbox's own process reads the files, and its working folder is
    // not this one.
    let paths = args
        .paths
        .iter()
        .map(|p| std::path::absolute(p).map_err(|e| Error::io("reading a file name", e)))
        .collect::<Result<Vec<_>>>()?;
    let live = !args.json && std::io::stderr().is_terminal();
    let report = copy_in(&run_dir, &paths, &mut |done, total| {
        if live {
            let percent = (done * 100).checked_div(total).unwrap_or(100);
            eprint!("\rCopying ... {percent:>3}%");
        }
        true
    });
    if live {
        eprint!("\r                  \r");
    }
    let report = report?;
    let skipped: Vec<_> = report
        .skipped
        .iter()
        .map(|s| json!({ "path": output::show_path(&s.host), "why": s.why }))
        .collect();
    if args.json {
        output::print_json(
            &json!({ "names": report.names, "bytes": report.bytes, "skipped": skipped }),
        );
    } else {
        let mb = report.bytes as f64 / 1_048_576.0;
        output::say(&format!(
            "Copied {} to the Desktop ({mb:.1} MB)\n",
            report.names.join(", ")
        ));
        for s in &report.skipped {
            output::say(&format!(
                "Skipped {} ({})\n",
                output::show_path(&s.host),
                match s.why {
                    petribox_core::dropplan::SkipReason::Link => "a link, which is never followed",
                    petribox_core::dropplan::SkipReason::NameTooLong =>
                        "its name is too long for the guest",
                    petribox_core::dropplan::SkipReason::BadName =>
                        "its name cannot be used in the guest",
                    petribox_core::dropplan::SkipReason::Unreadable => "it could not be read",
                }
            ));
        }
    }
    Ok(true)
}
