//! `petri run`: starts a sandbox, in this terminal or in the background.

use crate::cmd::{data_paths, engine};
use crate::output;
use petribox_core::config::{self, Overrides};
use petribox_core::control::{State, Status};
use petribox_core::engine::Engine;
use petribox_core::launch::start_supervisor;
use petribox_core::paths::DataPaths;
use petribox_core::spec::{GuestOs, NetworkMode, VmSpec};
use petribox_core::supervisor::{READY_TIMEOUT, Supervise, supervise};
use petribox_core::{Error, Result, os};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[derive(clap::Args)]
pub struct Args {
    /// A system name such as ubuntu, or a config file
    target: String,
    /// How many CPUs the guest gets
    #[arg(long)]
    cpus: Option<u32>,
    /// Guest memory, for example 4G or 2048M
    #[arg(long)]
    memory: Option<String>,
    /// The CPU name the guest sees
    #[arg(long)]
    cpu_name: Option<String>,
    /// Screen size, for example 1920x1080
    #[arg(long)]
    display: Option<String>,
    /// Give the guest no network
    #[arg(long, conflicts_with = "net")]
    no_net: bool,
    /// The guest's network: internet (the default) reaches the internet but
    /// never this PC or its local network; host also reaches both
    #[arg(long, value_parser = ["internet", "none", "host"])]
    net: Option<String>,
    /// Open no window
    #[arg(long)]
    headless: bool,
    /// Return once the sandbox is up and leave it running in the background
    #[arg(long)]
    detach: bool,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy)]
enum Mode {
    /// The sandbox lives as long as this command.
    Attached,
    /// The sandbox runs in a background process.
    Detached,
}

fn starting_line(os: GuestOs, id: &str) -> String {
    format!("Starting {os} sandbox {id} ...\n")
}

fn ready_line(status: &Status) -> String {
    let seconds = status.start_ms.unwrap_or(0) as f64 / 1000.0;
    let Some(facts) = &status.facts else {
        return format!("Ready in {seconds:.1} s.");
    };
    let cpus = match facts.cpus {
        1 => "1 CPU".to_string(),
        n => format!("{n} CPUs"),
    };
    let megabytes = facts.mem_total_kb / 1024;
    format!(
        "Ready in {seconds:.1} s. {cpus}, {megabytes} MB, {}",
        facts.cpu_name
    )
}

/// What a run prints when the sandbox enters a state.
fn progress_text(status: &Status, mode: Mode) -> String {
    let id = &status.id;
    let what = match status.state {
        State::Starting => return starting_line(status.os, id),
        State::Closing => return String::new(),
        State::Ready => ready_line(status),
        State::Unresponsive => format!(
            "The guest has not reported after {} s. The sandbox keeps running, and \
             `petri screenshot {id} <file.png>` shows its screen.",
            READY_TIMEOUT.as_secs()
        ),
    };
    let how_to_end = match (mode, status.headless) {
        (Mode::Detached, _) => format!("It runs in the background. End it with `petri stop {id}`."),
        (Mode::Attached, true) => "Press Ctrl+C to end.".to_string(),
        (Mode::Attached, false) => "Close the window or press Ctrl+C to end.".to_string(),
    };
    let afterwards = match &status.persist {
        Some(name) => format!("Data is kept in sandbox '{name}'."),
        None => "Everything inside is deleted.".to_string(),
    };
    format!("{what}\n{how_to_end} {afterwards}\n")
}

pub fn run(args: &Args, started: Instant) -> Result<bool> {
    let overrides = Overrides {
        cpus: args.cpus,
        memory: args.memory.clone(),
        cpu_name: args.cpu_name.clone(),
        display: args.display.clone(),
        no_net: args.no_net,
        net: args
            .net
            .as_deref()
            .and_then(|text| NetworkMode::ALL.into_iter().find(|m| m.as_str() == text)),
        headless: args.headless,
    };
    let spec = config::resolve(&args.target, &overrides, os::host_cpus())?;
    let paths = data_paths()?;
    let engine = engine(&paths)?;
    if spec.hardware.cpu_name.is_some() && !engine.capabilities().cpu_name {
        return Err(Error::Unsupported("a CPU name on this engine".into()));
    }

    if !args.detach {
        let last = run_attached(&paths, &engine, spec, started, args.json)?;
        if args.json {
            output::print_json(&last);
        }
        return Ok(true);
    }
    let exe = std::env::current_exe().map_err(|e| Error::io("finding petri.exe", e))?;
    let json = args.json;
    let status = start_supervisor(&exe, &paths, &spec, &mut |id| {
        if !json {
            output::say(&starting_line(spec.os, id));
        }
    })?;
    if args.json {
        output::print_json(&status);
    } else {
        output::say(&progress_text(&status, Mode::Detached));
    }
    Ok(status.state == State::Ready)
}

fn run_attached(
    paths: &DataPaths,
    engine: &dyn Engine,
    spec: VmSpec,
    started: Instant,
    json: bool,
) -> Result<Status> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    // Ctrl+C, or closing the terminal, asks the sandbox to close. This
    // process stays alive until the cleanup is done.
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::io("setting up Ctrl+C", io::Error::other(e)))?;
    let job = Supervise {
        paths,
        engine,
        spec,
        started,
        ready_timeout: READY_TIMEOUT,
        stop,
    };
    supervise(job, &mut |status| {
        if !json {
            output::say(&progress_text(status, Mode::Attached));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_core::engine::GuestFacts;
    use petribox_core::spec::GuestOs;

    fn status(state: State) -> Status {
        Status {
            id: "3fa9c2d1".into(),
            os: GuestOs::Ubuntu,
            state,
            persist: None,
            pid: 1,
            supervisor_pid: 2,
            headless: false,
            display: None,
            network: NetworkMode::Internet,
            start_ms: None,
            facts: None,
            agent: None,
            uptime_s: 0,
        }
    }

    fn ready() -> Status {
        Status {
            start_ms: Some(8449),
            facts: Some(GuestFacts {
                cpus: 4,
                mem_total_kb: 4_005_432,
                mem_used_kb: 612_344,
                nics: 1,
                cpu_name: "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into(),
            }),
            ..status(State::Ready)
        }
    }

    #[test]
    fn an_attached_run_prints_the_three_lines() {
        assert_eq!(
            progress_text(&status(State::Starting), Mode::Attached),
            "Starting ubuntu sandbox 3fa9c2d1 ...\n"
        );
        assert_eq!(
            progress_text(&ready(), Mode::Attached),
            "Ready in 8.4 s. 4 CPUs, 3911 MB, Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz\n\
             Close the window or press Ctrl+C to end. Everything inside is deleted.\n"
        );
        assert_eq!(progress_text(&status(State::Closing), Mode::Attached), "");
    }

    #[test]
    fn a_kept_sandbox_says_where_the_data_stays() {
        let kept = Status {
            persist: Some("box-1".into()),
            ..ready()
        };
        assert!(progress_text(&kept, Mode::Attached).ends_with(
            "Close the window or press Ctrl+C to end. Data is kept in sandbox 'box-1'.\n"
        ));
    }

    #[test]
    fn a_run_without_a_window_does_not_mention_one() {
        let headless = Status {
            headless: true,
            display: None,
            network: NetworkMode::Internet,
            ..ready()
        };
        assert!(
            progress_text(&headless, Mode::Attached)
                .ends_with("\nPress Ctrl+C to end. Everything inside is deleted.\n")
        );
    }

    #[test]
    fn a_background_run_names_the_stop_command() {
        assert!(progress_text(&ready(), Mode::Detached).ends_with(
            "\nIt runs in the background. End it with `petri stop 3fa9c2d1`. Everything inside is deleted.\n"
        ));
    }

    #[test]
    fn one_cpu_is_singular() {
        let mut one = ready();
        one.facts.as_mut().unwrap().cpus = 1;
        assert!(
            progress_text(&one, Mode::Attached).starts_with("Ready in 8.4 s. 1 CPU, 3911 MB, ")
        );
    }

    #[test]
    fn a_silent_guest_is_explained() {
        let text = progress_text(&status(State::Unresponsive), Mode::Attached);
        assert_eq!(
            text,
            "The guest has not reported after 180 s. The sandbox keeps running, and \
             `petri screenshot 3fa9c2d1 <file.png>` shows its screen.\n\
             Close the window or press Ctrl+C to end. Everything inside is deleted.\n"
        );
    }
}
