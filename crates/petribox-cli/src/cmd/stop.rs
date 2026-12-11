//! `petri stop`: closes one sandbox or all of them.

use crate::cmd::{REQUEST_TIMEOUT, data_paths, run_dir_of};
use crate::output;
use petribox_core::control::{Request, request};
use petribox_core::paths::DataPaths;
use petribox_core::rundir::{LOCKLESS_GRACE, list_ids, sweep};
use petribox_core::supervisor::GRACEFUL_WAIT;
use petribox_core::{Error, Result};
use serde_json::json;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How long ending the engine and deleting the run folder may take.
const CLOSE_LIMIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

#[derive(clap::Args)]
pub struct Args {
    /// The id that `petri list` shows
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    id: Option<String>,
    /// Close every running sandbox
    #[arg(long)]
    all: bool,
    /// Do not wait for a guest that keeps its data to shut down
    #[arg(long)]
    force: bool,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

/// Returns once the run folder of `id` is gone, which is the last thing a
/// closing sandbox does.
fn wait_until_gone(paths: &DataPaths, id: &str, limit: Duration) -> Result<()> {
    let deadline = Instant::now() + limit;
    while paths.run().join(id).exists() {
        if Instant::now() >= deadline {
            return Err(Error::Timeout(format!("waiting for sandbox {id} to close")));
        }
        sleep(POLL);
    }
    Ok(())
}

/// What `petri stop` prints while a kept sandbox's guest shuts down.
fn closing_note(id: &str) -> String {
    format!(
        "Waiting for {id} to shut down and save its data (up to {} s). \
         To end it now, run: petri stop {id} --force\n",
        GRACEFUL_WAIT.as_secs()
    )
}

pub fn run(args: &Args) -> Result<bool> {
    let paths = data_paths()?;
    sweep(&paths, LOCKLESS_GRACE)?;
    let ids = match &args.id {
        Some(id) => {
            run_dir_of(&paths, id)?;
            vec![id.clone()]
        }
        None => list_ids(&paths)?,
    };

    // Every sandbox is asked first, so they close at the same time.
    let mut closing = Vec::new();
    for id in ids {
        let stop = Request::Stop { force: args.force };
        match request(&paths.run().join(&id), &stop, REQUEST_TIMEOUT) {
            Ok(status) => {
                let waits_for_guest = status.persist.is_some() && !args.force;
                closing.push((id, waits_for_guest));
            }
            // With `--all`, one that went away by itself is not an error.
            Err(Error::NoSuchSandbox(_)) if args.all => {}
            Err(error) => return Err(error),
        }
    }
    for (id, waits_for_guest) in &closing {
        let limit = if *waits_for_guest {
            if !args.json {
                output::say(&closing_note(id));
            }
            GRACEFUL_WAIT + CLOSE_LIMIT
        } else {
            CLOSE_LIMIT
        };
        wait_until_gone(&paths, id, limit)?;
    }

    let stopped: Vec<&str> = closing.iter().map(|(id, _)| id.as_str()).collect();
    if args.json {
        output::print_json(&json!({ "stopped": stopped }));
    } else if stopped.is_empty() {
        output::say("No sandboxes are running.\n");
    } else {
        for id in stopped {
            output::say(&format!("Stopped {id}.\n"));
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closing_note_names_the_way_out() {
        let note = closing_note("box-1");
        assert!(note.contains("petri stop box-1 --force"), "{note}");
        assert!(note.contains("90 s"), "{note}");
    }
}
