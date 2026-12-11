//! `petri copy-out`: copies a file or folder from a sandbox user's home
//! folder into a new folder on this PC. Each file gets the Windows "from
//! the internet" mark, and `petri` never opens what it copied.

use crate::cmd::exec::parse_size;
use crate::cmd::{data_paths, run_dir_of};
use crate::output;
use petribox_core::control::copy_out;
use petribox_core::engine::{CopyOutRequest, Landed};
use petribox_core::{Error, Result};
use serde_json::json;
use std::io::IsTerminal;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// The id that `petri list` shows
    pub id: String,
    /// A file or folder in the guest user's home, such as Desktop/report
    pub guest_path: String,
    /// A new folder on this PC to copy into; it must not exist yet
    pub dest: PathBuf,
    /// The most data to copy, such as 500M or 4G
    #[arg(long, default_value = "1G", value_parser = parse_size)]
    pub max: u64,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

/// The line `petri copy-out` prints when it is done.
pub fn summary(landed: &Landed, dest: &str) -> String {
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let folders = match landed.dirs {
        0 => String::new(),
        n => format!(" in {}", plural(n, "folder")),
    };
    let mb = landed.bytes as f64 / 1_048_576.0;
    let mark = if cfg!(windows) {
        "Windows marks them as downloaded from the internet, so it warns before opening them.\n"
    } else {
        ""
    };
    let renamed = match landed.renamed {
        0 => String::new(),
        n => format!(
            "{} that Windows Explorer would open by itself (links, shortcuts, desktop.ini) got .txt added to the name.\n",
            plural(n, "file")
        ),
    };
    format!(
        "Copied {}{folders} ({mb:.1} MB) to {dest}\n{renamed}{mark}",
        plural(landed.files, "file")
    )
}

pub fn run(args: &Args) -> Result<bool> {
    let run_dir = run_dir_of(&data_paths()?, &args.id)?;
    // The sandbox's own process writes the files, and its working folder
    // is not this one.
    let dest =
        std::path::absolute(&args.dest).map_err(|e| Error::io("reading a folder name", e))?;
    let request = CopyOutRequest {
        path: args
            .guest_path
            .strip_prefix("~/")
            .unwrap_or(&args.guest_path)
            .to_string(),
        dest: dest.clone(),
        max_bytes: args.max,
    };
    let live = !args.json && std::io::stderr().is_terminal();
    let landed = copy_out(&run_dir, &request, &mut |done| {
        if live {
            eprint!("\rCopying out ... {:.1} MB", done as f64 / 1_048_576.0);
        }
        true
    });
    if live {
        eprint!("\r                                  \r");
    }
    let landed = landed?;
    let shown = output::show_path(&dest);
    if args.json {
        output::print_json(&json!({
            "dest": shown,
            "files": landed.files,
            "dirs": landed.dirs,
            "bytes": landed.bytes,
            "renamed": landed.renamed,
        }));
    } else {
        output::say(&summary(&landed, &shown));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_names_counts_and_size() {
        let landed = Landed {
            files: 3,
            dirs: 1,
            bytes: 3 * 1_048_576 / 2,
            renamed: 0,
        };
        let mark = if cfg!(windows) {
            "Windows marks them as downloaded from the internet, so it warns before opening them.\n"
        } else {
            ""
        };
        assert_eq!(
            summary(&landed, "C:\\out"),
            format!("Copied 3 files in 1 folder (1.5 MB) to C:\\out\n{mark}")
        );
        let one = Landed {
            files: 1,
            dirs: 0,
            bytes: 10,
            renamed: 1,
        };
        assert!(summary(&one, "x").starts_with(
            "Copied 1 file (0.0 MB) to x\n1 file that Windows Explorer would open by itself"
        ));
    }
}
