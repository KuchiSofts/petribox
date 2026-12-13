//! `petri run`: starts a sandbox, in this terminal or in the background.

use crate::cmd::{data_paths, engine};
use crate::output;
use petribox_core::config::{self, Overrides};
use petribox_core::control::{State, Status};
use petribox_core::engine::{Engine, Install};
use petribox_core::launch::start_supervisor;
use petribox_core::paths::DataPaths;
use petribox_core::spec::{GuestOs, NetworkMode, VmSpec};
use petribox_core::supervisor::{READY_TIMEOUT, Supervise, supervise};
use petribox_core::{Error, Result, os};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[derive(clap::Args)]
pub struct Args {
    /// A system name such as ubuntu or custom, or a config file. Without
    /// one, the default system from the app's settings (ubuntu at first)
    target: Option<String>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The sandbox lives as long as this command.
    Attached,
    /// The sandbox runs in a background process.
    Detached,
    /// The user installs their own system in the window.
    Installing,
}

fn starting_line(os: GuestOs, id: &str) -> String {
    format!("Starting {os} sandbox {id} ...\n")
}

fn ready_line(status: &Status) -> String {
    let seconds = status.start_ms.unwrap_or(0) as f64 / 1000.0;
    let Some(facts) = &status.facts else {
        if status.os == GuestOs::Custom {
            return "Started. This system has no Petribox agent, so its screen shows when it is ready."
                .into();
        }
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
    if mode == Mode::Installing {
        return match status.state {
            State::Starting => format!("Starting the installer in sandbox {id} ...\n"),
            State::Closing => String::new(),
            State::Ready | State::Unresponsive => "Installing your own system. Shut it down from \
                inside when it is set up; Petribox then keeps it.\nClosing the window or pressing \
                Ctrl+C cancels the install.\n"
                .to_string(),
        };
    }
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
        (Mode::Attached | Mode::Installing, false) => {
            "Close the window or press Ctrl+C to end.".to_string()
        }
        (Mode::Installing, true) => "Press Ctrl+C to end.".to_string(),
    };
    let afterwards = match &status.persist {
        Some(name) => format!("Data is kept in sandbox '{name}'."),
        None => "Everything inside is deleted.".to_string(),
    };
    format!("{what}\n{how_to_end} {afterwards}\n")
}

/// The app that shows a sandbox's screen, next to `petri.exe`.
pub const APP_FILE: &str = "Petribox.exe";

/// Whether a run opens a window, and what to say when it cannot.
#[derive(Debug, PartialEq, Eq)]
pub struct WindowPlan {
    headless: bool,
    /// The app to open the window with.
    pub app: Option<PathBuf>,
    note: Option<String>,
}

pub fn window_plan(petri: &Path, headless: bool) -> WindowPlan {
    if headless {
        return WindowPlan {
            headless: true,
            app: None,
            note: None,
        };
    }
    let app = petri.with_file_name(APP_FILE);
    if app.is_file() {
        return WindowPlan {
            headless: false,
            app: Some(app),
            note: None,
        };
    }
    WindowPlan {
        headless: true,
        app: None,
        note: Some(format!(
            "{APP_FILE} is not next to petri.exe, so no window opens. The sandbox runs without one."
        )),
    }
}

/// `Petribox view <id>`: a window on the running sandbox `id`.
fn viewer_command(app: &Path, id: &str) -> Command {
    let mut cmd = Command::new(app);
    cmd.arg("view")
        .arg(id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Opens the window on `id`; when it cannot, says so and the run goes on.
fn open_viewer(app: &Path, id: &str, json: bool) {
    if let Err(e) = viewer_command(app, id).spawn()
        && !json
    {
        output::say(&format!(
            "The window could not open ({}). The sandbox runs without one.\n",
            e.kind()
        ));
    }
}

pub fn run(args: &Args, started: Instant) -> Result<bool> {
    let exe = std::env::current_exe().map_err(|e| Error::io("finding petri.exe", e))?;
    let window = window_plan(&exe, args.headless);
    if let Some(note) = &window.note
        && !args.json
    {
        output::say(&format!("{note}\n"));
    }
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
        headless: window.headless,
    };
    let paths = data_paths()?;
    let target = match &args.target {
        Some(target) => target.clone(),
        None => config::default_system(&paths).to_string(),
    };
    let spec = config::resolve(&target, &overrides, os::host_cpus())?;
    let engine = engine(&paths)?;
    if spec.hardware.cpu_name.is_some() && !engine.capabilities().cpu_name {
        return Err(Error::Unsupported("a CPU name on this engine".into()));
    }

    if !args.detach {
        let app = window.app.as_deref();
        let stop = Arc::new(AtomicBool::new(false));
        let (last, _) = run_attached(&paths, &engine, spec, started, args.json, app, None, stop)?;
        if args.json {
            output::print_json(&last);
        }
        return Ok(true);
    }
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
    if let Some(app) = &window.app {
        open_viewer(app, &status.id, json);
    }
    Ok(status.state == State::Ready)
}

/// Runs a sandbox, or with `install` an install, in this process until it
/// closes. Ctrl+C sets `stop`. Returns its last status and whether the
/// guest powered off.
#[allow(
    clippy::too_many_arguments,
    reason = "the two callers set different parts"
)]
pub fn run_attached(
    paths: &DataPaths,
    engine: &dyn Engine,
    spec: VmSpec,
    started: Instant,
    json: bool,
    app: Option<&Path>,
    install: Option<Install>,
    stop: Arc<AtomicBool>,
) -> Result<(Status, bool)> {
    let mode = if install.is_some() {
        Mode::Installing
    } else {
        Mode::Attached
    };
    let flag = stop.clone();
    // Ctrl+C, or closing the terminal, asks the sandbox to close. This
    // process stays alive until the cleanup is done.
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::io("setting up Ctrl+C", io::Error::other(e)))?;
    // QEMU and every other process started from here on ends with this
    // one, even if this process is killed. If the job cannot be set up,
    // the engine's own job around QEMU still applies.
    let _ = petribox_core::os::end_children_with_this_process();
    let job = Supervise {
        paths,
        engine,
        spec,
        started,
        ready_timeout: READY_TIMEOUT,
        stop,
        install,
        powered_off: Arc::new(AtomicBool::new(false)),
    };
    let powered_off = job.powered_off.clone();
    // The window opens as soon as the sandbox has an id, so the guest is
    // seen booting. It closes itself when the sandbox ends.
    let mut opened = false;
    supervise(job, &mut |status| {
        if !json {
            output::say(&progress_text(status, mode));
        }
        if let Some(app) = app
            && !opened
            && status.state != State::Closing
        {
            opened = true;
            open_viewer(app, &status.id, json);
        }
    })
    .map(|status| (status, powered_off.load(Ordering::SeqCst)))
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

    #[test]
    fn a_system_without_an_agent_does_not_claim_to_be_ready() {
        let custom = Status {
            os: GuestOs::Custom,
            start_ms: Some(900),
            ..status(State::Ready)
        };
        let text = progress_text(&custom, Mode::Attached);
        assert!(
            text.starts_with(
                "Started. This system has no Petribox agent, so its screen shows when it is ready.\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn an_install_says_how_to_keep_it() {
        let installing = Status {
            os: GuestOs::Custom,
            ..status(State::Ready)
        };
        let text = progress_text(&installing, Mode::Installing);
        assert!(text.contains("Shut it down from inside"), "{text}");
        assert!(text.contains("cancels the install"), "{text}");
        assert!(!text.contains("Everything inside is deleted"), "{text}");
        let starting = progress_text(&status(State::Starting), Mode::Installing);
        assert_eq!(starting, "Starting the installer in sandbox 3fa9c2d1 ...\n");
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
    fn a_missing_app_falls_back_to_headless_with_a_note() {
        let d = tempfile::tempdir().unwrap();
        let petri = d.path().join("petri.exe");
        std::fs::write(&petri, b"").unwrap();
        let plan = window_plan(&petri, false);
        assert!(plan.headless && plan.app.is_none());
        let note = plan.note.unwrap();
        assert!(
            note.contains("Petribox.exe") && note.contains("no window"),
            "{note}"
        );
        assert!(
            !note.contains(&d.path().display().to_string()),
            "no folder names: {note}"
        );
        assert_eq!(
            window_plan(&petri, true),
            WindowPlan {
                headless: true,
                app: None,
                note: None
            },
            "asked for no window: nothing to say"
        );
    }

    #[test]
    fn the_viewer_is_started_with_view_and_the_id() {
        let d = tempfile::tempdir().unwrap();
        let petri = d.path().join("petri.exe");
        let app = d.path().join(APP_FILE);
        std::fs::write(&app, b"").unwrap();
        let plan = window_plan(&petri, false);
        assert_eq!(
            plan,
            WindowPlan {
                headless: false,
                app: Some(app.clone()),
                note: None
            }
        );
        assert_eq!(
            window_plan(&petri, true).app,
            None,
            "--headless opens nothing"
        );
        let cmd = viewer_command(&app, "3fa9c2d1");
        assert_eq!(cmd.get_program(), app.as_os_str());
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["view", "3fa9c2d1"]);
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
