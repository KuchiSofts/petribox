//! The sandbox behind a window: starting it (the owner) or finding it (a
//! viewer), its CPU and memory numbers, and stopping it. Everything that waits
//! runs on a thread; the window polls.

use crate::mode::RunArgs;
use crate::sandbox::Usage;
use crate::settings::RunChoice;
use eframe::egui;
use petribox_core::config::{self, Overrides};
use petribox_core::control::{self, Request, Status};
use petribox_core::engine::Engine;
use petribox_core::launch::start_supervisor;
use petribox_core::paths::{DataPaths, scrub};
use petribox_core::rundir::{is_run_id, list_ids};
use petribox_core::spec::NetworkMode;
use petribox_core::{Error, Result, os};
use petribox_proto::GuestStats;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// How often the guest's CPU and memory are read.
pub const STATS_EVERY: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const PETRI: &str = if cfg!(windows) { "petri.exe" } else { "petri" };

/// What the starting thread says.
pub enum News {
    /// The sandbox has its id; it is still starting.
    Id(String),
    Running(Status),
    /// The sandbox this window was opened for has already ended.
    Gone,
    Failed(String),
}

/// `petri run`'s options for the app's `run` mode.
pub fn overrides(args: &RunArgs) -> Overrides {
    Overrides {
        cpus: args.cpus,
        memory: args.memory.clone(),
        cpu_name: args.cpu_name.clone(),
        display: args.display.clone(),
        no_net: args.no_net,
        net: args.net.as_deref().and_then(network_named),
        headless: false,
    }
}

fn network_named(text: &str) -> Option<NetworkMode> {
    NetworkMode::ALL.into_iter().find(|m| m.as_str() == text)
}

/// The app's command line for starting `key` with the choices saved for it,
/// program name left out.
pub fn run_command(key: &str, choice: Option<&RunChoice>) -> Vec<String> {
    let mut args = vec!["run".to_string(), key.to_string()];
    if let Some(choice) = choice {
        if let Some(cpus) = choice.cpus {
            args.extend(["--cpus".into(), cpus.to_string()]);
        }
        if let Some(memory) = &choice.memory {
            args.extend(["--memory".into(), memory.clone()]);
        }
        if let Some(display) = &choice.display
            && config::parse_display(display).is_ok()
        {
            args.extend(["--display".into(), display.clone()]);
        }
        if let Some(cpu_name) = &choice.cpu_name
            && !cpu_name.is_empty()
            && cpu_name.len() <= config::MAX_CPU_NAME
            && cpu_name.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            args.extend(["--cpu-name".into(), cpu_name.clone()]);
        }
        if let Some(net) = choice
            .network
            .as_deref()
            .filter(|n| network_named(n).is_some())
        {
            args.extend(["--net".into(), net.to_string()]);
        }
    }
    args
}

/// The app's command line for starting a kept sandbox named `name` with `key`'s saved choices.
pub fn run_kept_command(key: &str, name: &str, choice: Option<&RunChoice>) -> Vec<String> {
    let mut args = run_command(key, choice);
    if config::check_sandbox_name(name).is_ok() {
        args.extend(["--keep".into(), name.to_string()]);
    }
    args
}

/// The app's command line for a window on a running sandbox.
pub fn view_command(id: &str) -> Vec<String> {
    vec!["view".to_string(), id.to_string()]
}

/// The app's command line for starting a `.toml` config file.
pub fn config_command(path: &Path) -> Vec<String> {
    vec!["run".to_string(), path.to_string_lossy().into_owned()]
}

/// Starts this program again with `args`, as a window of its own.
pub fn open_window(args: &[String]) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe).args(args).spawn().map(drop)
}

/// `petri` next to this program: it runs the sandbox's supervisor.
pub fn petri_near(exe: &Path) -> Result<PathBuf> {
    let petri = exe.with_file_name(PETRI);
    if petri.is_file() {
        Ok(petri)
    } else {
        let program = exe.file_name().unwrap_or_default().to_string_lossy();
        Err(Error::Engine(format!(
            "{PETRI} is missing next to {program}"
        )))
    }
}

/// The run folder of sandbox `id`, when it is one that is running. Nothing
/// typed as an id is ever used as a path otherwise.
pub fn run_dir_of(paths: &DataPaths, id: &str) -> Result<PathBuf> {
    if list_ids(paths)?.iter().any(|known| known == id) {
        Ok(paths.run().join(id))
    } else {
        Err(Error::Engine(format!("no sandbox {id} is running")))
    }
}

/// Starts a sandbox owned by this process: it closes when the app does.
pub fn start(args: RunArgs, paths: DataPaths, ctx: egui::Context) -> Receiver<News> {
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("petribox-start".into())
        .spawn({
            let tx = tx.clone();
            move || {
                let news = match start_owned(&args, &paths, &tx, &ctx) {
                    Ok(status) => News::Running(status),
                    Err(e) => News::Failed(scrub(&e.to_string())),
                };
                let _ = tx.send(news);
                ctx.request_repaint();
            }
        });
    if let Err(e) = spawned {
        let _ = tx.send(News::Failed(format!("the sandbox could not start: {e}")));
    }
    rx
}

fn start_owned(
    args: &RunArgs,
    paths: &DataPaths,
    tx: &Sender<News>,
    ctx: &egui::Context,
) -> Result<Status> {
    let mut spec = config::resolve(&args.target, &overrides(args), os::host_cpus())?;
    if let Some(name) = &args.keep {
        config::check_sandbox_name(name)?;
        spec.persist = Some(name.clone());
    }
    spec.owner_pid = Some(std::process::id());
    let engine = petribox_engine_qemu::host_check::engine(paths, &|k| std::env::var(k).ok())?;
    if spec.hardware.cpu_name.is_some() && !engine.capabilities().cpu_name {
        return Err(Error::Unsupported("a CPU name on this engine".into()));
    }
    let exe = std::env::current_exe().map_err(|e| Error::io("finding the running program", e))?;
    let petri = petri_near(&exe)?;
    start_supervisor(&petri, paths, &spec, &mut |id| {
        let _ = tx.send(News::Id(id.to_string()));
        ctx.request_repaint();
    })
}

/// Finds a sandbox started elsewhere.
pub fn find(id: String, paths: DataPaths, ctx: egui::Context) -> Receiver<News> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("petribox-find".into())
        .spawn(move || {
            let _ = tx.send(found(&paths, &id));
            ctx.request_repaint();
        });
    rx
}

/// What became of sandbox `id`. A well-formed id with no run folder, or
/// whose folder went while it was asked, is a sandbox that already ended.
fn found(paths: &DataPaths, id: &str) -> News {
    let failed = |e: Error| News::Failed(scrub(&e.to_string()));
    if !is_run_id(id) {
        return failed(Error::Engine(format!("{id} is not a sandbox id")));
    }
    match run_dir_of(paths, id) {
        Ok(dir) => match control::request(&dir, &Request::Status, REQUEST_TIMEOUT) {
            Ok(status) => News::Running(status),
            // The socket is closed and the folder is being removed.
            Err(e @ Error::NoSuchSandbox(_)) => {
                if folder_goes(&dir) {
                    News::Gone
                } else {
                    failed(e)
                }
            }
            Err(_) if !dir.is_dir() => News::Gone,
            Err(e) => failed(e),
        },
        Err(_) if !paths.run().join(id).is_dir() => News::Gone,
        Err(e) => failed(e),
    }
}

/// Whether `dir` is gone within the time Petribox takes to remove a run
/// folder, with some to spare.
fn folder_goes(dir: &Path) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(7);
    while dir.is_dir() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    true
}

/// The numbers shown in the toolbar.
pub fn usage(stats: &GuestStats) -> Usage {
    let disk_free_tenths_gb = (stats.disk_free_kb > 0).then(|| {
        // Round to 0.1 GB (100 MB) so minor guest writes do not cause idle repaints.
        (stats.disk_free_kb * 10) / (1024 * 1024)
    });
    Usage {
        cpu_percent: stats.cpu_percent.clamp(0.0, 100.0).round() as u32,
        mem_used_mb: stats.mem_used_kb / 1024,
        mem_total_mb: stats.mem_total_kb / 1024,
        disk_free_tenths_gb,
    }
}

/// What the stats thread hears from the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Usage(Usage),
    /// The sandbox is gone.
    Gone,
}

/// Reads the guest's numbers every two seconds until the receiver is
/// dropped. Only a change is sent, so a steady guest repaints nothing.
pub fn watch(run_dir: PathBuf, ctx: egui::Context) -> Receiver<Reading> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("petribox-stats".into())
        .spawn(move || {
            let mut last = None;
            loop {
                let reading = if run_dir.is_dir() {
                    control::stats(&run_dir, REQUEST_TIMEOUT)
                        .ok()
                        .map(|s| Reading::Usage(usage(&s)))
                } else {
                    Some(Reading::Gone)
                };
                if let Some(now) = reading
                    && reading != last
                {
                    if tx.send(now).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    last = reading;
                }
                if last == Some(Reading::Gone) {
                    return;
                }
                std::thread::sleep(STATS_EVERY);
            }
        });
    rx
}

/// Asks the sandbox to close, then closes the window.
pub fn stop_then_close(run_dir: PathBuf, force: bool, ctx: egui::Context) {
    let _ = std::thread::Builder::new()
        .name("petribox-stop".into())
        .spawn(move || {
            // A sandbox that does not answer is closed by its supervisor once
            // this process ends, as it owns or watches it.
            let _ = control::request(&run_dir, &Request::Stop { force }, REQUEST_TIMEOUT);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        });
}

/// Asks the sandbox to close, without closing this window (for the picker).
pub fn stop_sandbox(
    run_dir: PathBuf,
    force: bool,
    ctx: egui::Context,
) -> Receiver<std::result::Result<(), String>> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("petribox-stop".into())
        .spawn(move || {
            let result = control::request(&run_dir, &Request::Stop { force }, REQUEST_TIMEOUT)
                .map(|_| ())
                .map_err(|e| scrub(&e.to_string()));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    rx
}

/// Asks several sandboxes to close on a single worker thread.
pub fn stop_sandboxes(
    targets: Vec<(PathBuf, bool)>,
    ctx: egui::Context,
) -> Receiver<std::result::Result<(), String>> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("petribox-stop-all".into())
        .spawn(move || {
            let mut failed = Vec::new();
            for (run_dir, force) in targets {
                if let Err(e) =
                    control::request(&run_dir, &Request::Stop { force }, REQUEST_TIMEOUT)
                {
                    failed.push(scrub(&e.to_string()));
                }
            }
            let result = if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("; "))
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    rx
}

/// Saves the guest's screen as a PNG at `path`.
pub fn screenshot(
    run_dir: PathBuf,
    path: PathBuf,
    ctx: egui::Context,
) -> Receiver<std::result::Result<PathBuf, String>> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("petribox-screenshot".into())
        .spawn(move || {
            let result = control::request(
                &run_dir,
                &Request::Screenshot { path: path.clone() },
                Duration::from_secs(10),
            )
            .map(|_| path)
            .map_err(|e| scrub(&e.to_string()));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(net: Option<&str>) -> RunArgs {
        RunArgs {
            target: "ubuntu".into(),
            cpus: Some(4),
            memory: Some("6G".into()),
            cpu_name: None,
            display: Some("1600x900".into()),
            no_net: false,
            net: net.map(str::to_string),
            keep: None,
        }
    }

    #[test]
    fn run_options_become_petri_run_overrides() {
        let o = overrides(&args(Some("host")));
        assert_eq!(o.cpus, Some(4));
        assert_eq!(o.memory.as_deref(), Some("6G"));
        assert_eq!(o.display.as_deref(), Some("1600x900"));
        assert_eq!(o.net, Some(NetworkMode::Host));
        assert!(!o.headless, "the app always shows the screen");
        assert_eq!(overrides(&args(None)).net, None);
    }

    #[test]
    fn start_uses_the_saved_choices() {
        assert_eq!(run_command("ubuntu", None), ["run", "ubuntu"]);
        let choice = RunChoice {
            cpus: Some(2),
            memory: Some("3G".into()),
            display: Some("1280x720".into()),
            cpu_name: Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into()),
            network: Some("none".into()),
        };
        assert_eq!(
            run_command("ubuntu", Some(&choice)),
            [
                "run",
                "ubuntu",
                "--cpus",
                "2",
                "--memory",
                "3G",
                "--display",
                "1280x720",
                "--cpu-name",
                "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz",
                "--net",
                "none"
            ]
        );
        let odd = RunChoice {
            network: Some("--evil".into()),
            ..RunChoice::default()
        };
        assert_eq!(
            run_command("ubuntu", Some(&odd)),
            ["run", "ubuntu"],
            "only known networks"
        );
        assert_eq!(view_command("d2f610d8"), ["view", "d2f610d8"]);
        assert_eq!(
            run_kept_command("ubuntu", "dev-box", None),
            ["run", "ubuntu", "--keep", "dev-box"]
        );
        assert_eq!(
            run_kept_command("ubuntu", "../bad", None),
            ["run", "ubuntu"],
            "invalid sandbox names are never passed to --keep"
        );
    }

    #[test]
    fn the_app_runs_petri_from_its_own_folder() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Petribox.exe");
        let error = petri_near(&exe).unwrap_err().to_string();
        assert!(
            error.contains(&format!("{PETRI} is missing next to Petribox.exe")),
            "{error}"
        );
        assert!(!error.contains(&d.path().display().to_string()), "{error}");
        std::fs::write(d.path().join(PETRI), b"").unwrap();
        assert_eq!(petri_near(&exe).unwrap(), d.path().join(PETRI));
    }

    #[test]
    fn only_a_running_id_is_used_as_a_path() {
        let d = tempfile::tempdir().unwrap();
        let paths =
            DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| d.path().display().to_string()))
                .unwrap();
        for id in ["d2f610d8", "..", "../images", "C:\\Windows"] {
            assert!(run_dir_of(&paths, id).is_err(), "{id}");
        }
    }

    /// `petri run` opens the window and the sandbox may stop before the
    /// window looks for it: the window then has nothing to show and closes.
    #[test]
    fn a_sandbox_that_already_ended_closes_its_window() {
        let d = tempfile::tempdir().unwrap();
        let paths =
            DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| d.path().display().to_string()))
                .unwrap();
        assert!(matches!(found(&paths, "d2f610d8"), News::Gone));
        for id in ["..", "C:\\Windows", "not-an-id"] {
            assert!(matches!(found(&paths, id), News::Failed(_)), "{id}");
        }
    }

    /// The sandbox has closed its control socket but its folder is still
    /// being removed: the window waits for the folder to go.
    #[test]
    fn a_sandbox_whose_folder_is_being_removed_closes_its_window() {
        let d = tempfile::tempdir().unwrap();
        let paths =
            DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| d.path().display().to_string()))
                .unwrap();
        let dir = paths.run().join("d2f610d8");
        std::fs::create_dir_all(&dir).unwrap();
        let remover = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::remove_dir_all(dir).unwrap();
        });
        assert!(matches!(found(&paths, "d2f610d8"), News::Gone));
        remover.join().unwrap();
    }

    #[test]
    fn usage_is_rounded_and_capped() {
        let stats = |cpu: f32, kb: u64, disk_kb: u64| GuestStats {
            cpu_percent: cpu,
            mem_used_kb: kb,
            mem_total_kb: 4 << 20,
            disk_free_kb: disk_kb,
        };
        assert_eq!(
            usage(&stats(12.6, 700 * 1024, 14_500_000)),
            Usage {
                cpu_percent: 13,
                mem_used_mb: 700,
                mem_total_mb: 4096,
                disk_free_tenths_gb: Some(138),
            }
        );
        assert_eq!(usage(&stats(250.0, 0, 0)).cpu_percent, 100);
        assert_eq!(usage(&stats(f32::NAN, 0, 0)).cpu_percent, 0);
        assert_eq!(usage(&stats(0.0, 0, 0)).disk_free_tenths_gb, None);
    }
}
