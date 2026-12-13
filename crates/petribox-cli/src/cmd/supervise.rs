//! `petri supervise`: the background process behind `petri run --detach`. It is
//! not in the help.
//!
//! It reads the sandbox to run, as JSON, from its standard input. On its
//! standard output it writes one line, `{"id": "..."}`, once the sandbox's
//! control socket is up, and one more, `{"error": {...}}`, if it fails.
//! Nobody may be reading by then, so nothing here insists on being heard.

use crate::cmd::{data_paths, engine};
use crate::output;
use petribox_core::control::{State, Status};
use petribox_core::spec::VmSpec;
use petribox_core::supervisor::{READY_TIMEOUT, Supervise, supervise};
use petribox_core::{Error, Result};
use serde_json::json;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn tell(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn supervise_from_stdin(started: Instant) -> Result<Status> {
    let spec: VmSpec = serde_json::from_reader(std::io::stdin().lock())
        .map_err(|e| Error::config("standard input", format!("not a sandbox description: {e}")))?;
    let paths = data_paths()?;
    let engine = engine(&paths)?;
    // QEMU and every other process started from here on ends with this
    // one, even if this process is killed. If the job cannot be set up,
    // the engine's own job around QEMU still applies.
    let _ = petribox_core::os::end_children_with_this_process();
    let job = Supervise {
        paths: &paths,
        engine: &engine,
        spec,
        started,
        ready_timeout: READY_TIMEOUT,
        // This process has no terminal. It is stopped through its socket.
        stop: Arc::new(AtomicBool::new(false)),
        install: None,
        powered_off: Arc::new(AtomicBool::new(false)),
    };
    supervise(job, &mut |status| {
        if status.state == State::Starting {
            tell(&json!({ "id": status.id }).to_string());
        }
    })
}

pub fn run(started: Instant) -> ExitCode {
    match supervise_from_stdin(started) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            tell(&output::error_json(&error));
            ExitCode::FAILURE
        }
    }
}
