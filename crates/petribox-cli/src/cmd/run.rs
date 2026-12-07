//! `petri run`: starts a sandbox, in this terminal or in the background.

use crate::cmd::{REQUEST_TIMEOUT, data_paths, engine};
use crate::output;
use petribox_core::config::{self, Overrides};
use petribox_core::control::{Request, State, Status, request};
use petribox_core::engine::Engine;
use petribox_core::paths::{DataPaths, scrub};
use petribox_core::spec::{GuestOs, VmSpec};
use petribox_core::supervisor::{READY_TIMEOUT, Supervise, supervise};
use petribox_core::{Error, Result, os};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How often a background start is looked at.
const POLL: Duration = Duration::from_millis(100);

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
    #[arg(long)]
    no_net: bool,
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
    let status = start_detached(&paths, &spec, args.json)?;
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

/// What the background process wrote on a line of its standard output.
enum Said {
    /// The sandbox's control socket is up. This is its id.
    Id(String),
    Failed(Error),
    Nothing,
}

fn child_said(line: Option<io::Result<String>>) -> Said {
    let Some(Ok(line)) = line else {
        return Said::Nothing;
    };
    let Ok(value) = serde_json::from_str::<Value>(&line) else {
        return Said::Nothing;
    };
    if let Some(id) = value["id"].as_str() {
        return Said::Id(id.to_string());
    }
    let error = &value["error"];
    match (error["code"].as_str(), error["message"].as_str()) {
        (Some(code), Some(message)) => Said::Failed(Error::remote(code, message.to_string())),
        _ => Said::Nothing,
    }
}

/// The error for a background process that ended without a word on its
/// standard output: the first line it left on its error output, if any.
fn silent_end(child: &mut Child) -> Error {
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    let first = said.lines().map(str::trim).find(|line| !line.is_empty());
    Error::Engine(scrub(
        first.unwrap_or("the sandbox process ended without saying why"),
    ))
}

/// Starts `petri supervise` as a process of its own and waits until the guest
/// has reported, or has run out of time to.
fn start_detached(paths: &DataPaths, spec: &VmSpec, json: bool) -> Result<Status> {
    const CONTEXT: &str = "starting the sandbox in the background";
    let closed_early = || Error::Engine("the sandbox closed while it was starting".into());
    let exe = std::env::current_exe().map_err(|e| Error::io(CONTEXT, e))?;
    let mut command = Command::new(exe);
    command
        .arg("supervise")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = os::spawn_detached(&mut command)?;
    if let Some(stdin) = child.stdin.take() {
        // If the process is gone already, what it wrote says why.
        let _ = serde_json::to_writer(stdin, spec);
    }
    let stdout = child.stdout.take().ok_or_else(closed_early)?;
    let mut lines = BufReader::new(stdout).lines();
    let id = match child_said(lines.next()) {
        Said::Id(id) => id,
        Said::Failed(error) => return Err(error),
        Said::Nothing => return Err(silent_end(&mut child)),
    };
    if !json {
        output::say(&starting_line(spec.os, &id));
    }
    let run_dir = paths.run().join(&id);
    loop {
        match request(&run_dir, &Request::Status, REQUEST_TIMEOUT) {
            Ok(status) if status.state == State::Closing => return Err(closed_early()),
            Ok(status) if status.state != State::Starting => return Ok(status),
            _ => {}
        }
        if child
            .try_wait()
            .map_err(|e| Error::io(CONTEXT, e))?
            .is_some()
        {
            return Err(match child_said(lines.next()) {
                Said::Failed(error) => error,
                _ => closed_early(),
            });
        }
        sleep(POLL);
    }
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

    #[test]
    fn what_the_background_process_says_first() {
        let said = |line: &str| child_said(Some(Ok(line.to_string())));
        assert!(matches!(said(r#"{"id":"3fa9c2d1"}"#), Said::Id(id) if id == "3fa9c2d1"));
        let failed = said(r#"{"error":{"code":"missing_image","message":"No ubuntu image yet."}}"#);
        let Said::Failed(error) = failed else {
            panic!("expected an error")
        };
        assert_eq!(
            (error.code(), error.to_string()),
            ("missing_image", "No ubuntu image yet.".to_string())
        );
        assert!(matches!(child_said(None), Said::Nothing));
        assert!(matches!(said("hello"), Said::Nothing));
        assert!(matches!(said(r#"{"id":7}"#), Said::Nothing));
    }
}
