//! The whole life of a sandbox, driven with an engine that starts no real
//! virtual machine.

use petribox_core::config::resolve;
use petribox_core::control::{
    Request, State, Status, copy_in, copy_out, proc_stats, request, run_program, stats,
};
use petribox_core::dropplan::{CopyReport, DropPlan};
use petribox_core::engine::{
    AgentHandle, Capabilities, CopyOutRequest, EndReason, Engine, GuestFacts, Install, Landed,
    RunEvent, RunReport, RunRequest, ShutdownMode, Vm,
};
use petribox_core::landing::Landing;
use petribox_core::os::UnixStream;
use petribox_core::paths::DataPaths;
use petribox_core::rundir::{RunDir, list_ids};
use petribox_core::spec::{GuestOs, SystemKind, VmSpec};
use petribox_core::supervisor::{GRACEFUL_WAIT, Supervise, supervise};
use petribox_core::{Error, Result};
use petribox_proto::{GuestStats, ProcSample};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const SECOND: Duration = Duration::from_secs(1);

#[derive(Clone, Default)]
struct FakeEngine {
    ready_after: Option<Duration>,
    exit_after: Option<Duration>,
    fail_launch: bool,
    fail_overlay: bool,
    agent: Option<u32>,
    /// How long each of the 20 steps of a fake copy takes.
    copy_step_ms: u64,
    copy_cancelled: Arc<AtomicBool>,
    /// How long the fake agent takes to answer a stats request.
    stats_take: Duration,
    /// Stats calls that reached the fake agent and have not returned yet.
    stats_waiting: Arc<AtomicUsize>,
    stats_most_waiting: Arc<AtomicUsize>,
    fail_screenshot: bool,
    shutdown_takes: Duration,
    shutdowns: Arc<Mutex<Vec<ShutdownMode>>>,
    overlays: Arc<AtomicUsize>,
    vms_alive: Arc<AtomicUsize>,
    /// The guest never reports in: a system without the Petribox agent.
    silent: bool,
    /// Why each machine started so far ends, in order; a power-off after.
    ends: Arc<Mutex<Vec<EndReason>>>,
    /// The disks installs were launched on.
    installs: Arc<Mutex<Vec<std::path::PathBuf>>>,
    /// The disks sandboxes were launched on.
    launches: Arc<Mutex<Vec<std::path::PathBuf>>>,
}

impl FakeEngine {
    fn ready_then_exit(ready_ms: u64, exit_ms: u64) -> Self {
        FakeEngine {
            ready_after: Some(Duration::from_millis(ready_ms)),
            exit_after: Some(Duration::from_millis(exit_ms)),
            ..Default::default()
        }
    }

    fn ready_forever(ready_ms: u64) -> Self {
        FakeEngine {
            ready_after: Some(Duration::from_millis(ready_ms)),
            ..Default::default()
        }
    }

    fn silent() -> Self {
        FakeEngine::default()
    }

    fn failing() -> Self {
        FakeEngine {
            fail_launch: true,
            ..Default::default()
        }
    }

    fn shutdowns(&self) -> Vec<ShutdownMode> {
        self.shutdowns.lock().unwrap().clone()
    }
}

impl Engine for FakeEngine {
    fn launch_install(
        &self,
        _spec: &VmSpec,
        run: &RunDir,
        install: &Install,
    ) -> Result<Box<dyn Vm>> {
        assert!(install.disk.is_file(), "the install disk exists first");
        assert!(run.path.is_dir());
        self.installs.lock().unwrap().push(install.disk.clone());
        let mut ends = self.ends.lock().unwrap();
        let ending = if ends.is_empty() {
            EndReason::PowerOff
        } else {
            ends.remove(0)
        };
        self.vms_alive.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeVm {
            ending,
            engine: self.clone(),
            born: Instant::now(),
            reported: false,
            stopped: false,
            cut_short: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            cpu_name: true,
            agent: false,
            snapshot_start: false,
        }
    }

    fn create_overlay(&self, backing: &Path, overlay: &Path) -> Result<()> {
        assert!(backing.is_file(), "the overlay is made on the image");
        self.overlays.fetch_add(1, Ordering::SeqCst);
        fs::write(overlay, "").unwrap();
        if self.fail_overlay {
            return Err(Error::Engine("the disk could not be made".into()));
        }
        Ok(())
    }

    fn launch(&self, _spec: &VmSpec, run: &RunDir, disk: &Path) -> Result<Box<dyn Vm>> {
        assert!(disk.is_file(), "the disk exists before the machine starts");
        let socket = fs::symlink_metadata(run.path.join("ctl.sock"));
        assert!(socket.is_ok(), "the control socket comes first");
        if self.fail_launch {
            return Err(Error::Engine("the machine did not start".into()));
        }
        self.launches.lock().unwrap().push(disk.to_path_buf());
        let mut ends = self.ends.lock().unwrap();
        let ending = if ends.is_empty() {
            EndReason::PowerOff
        } else {
            ends.remove(0)
        };
        self.vms_alive.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeVm {
            ending,
            engine: self.clone(),
            born: Instant::now(),
            reported: false,
            stopped: false,
            cut_short: Arc::new(AtomicBool::new(false)),
        }))
    }
}

struct FakeVm {
    ending: EndReason,
    engine: FakeEngine,
    born: Instant,
    reported: bool,
    stopped: bool,
    cut_short: Arc<AtomicBool>,
}

fn facts() -> GuestFacts {
    GuestFacts {
        cpus: 4,
        mem_total_kb: 4_005_432,
        mem_used_kb: 612_344,
        nics: 1,
        cpu_name: "Fake CPU".into(),
    }
}

impl Vm for FakeVm {
    fn pid(&self) -> u32 {
        4242
    }

    fn poll_ready(&mut self) -> Result<Option<GuestFacts>> {
        let due = self
            .engine
            .ready_after
            .is_some_and(|after| self.born.elapsed() >= after);
        if due && !self.reported {
            self.reported = true;
            return Ok(Some(facts()));
        }
        Ok(None)
    }

    fn agent_version(&self) -> Option<u32> {
        self.reported.then_some(self.engine.agent).flatten()
    }

    fn reports_ready(&self) -> bool {
        !self.engine.silent
    }

    fn agent(&self) -> Option<Arc<dyn AgentHandle>> {
        self.agent_version()?;
        Some(Arc::new(FakeAgent {
            step: Duration::from_millis(self.engine.copy_step_ms),
            cancelled: self.engine.copy_cancelled.clone(),
            stats_take: self.engine.stats_take,
            stats_waiting: self.engine.stats_waiting.clone(),
            stats_most_waiting: self.engine.stats_most_waiting.clone(),
        }))
    }

    fn end_reason(&mut self) -> EndReason {
        self.ending
    }

    fn try_wait_exit(&mut self) -> Result<Option<i32>> {
        let ended = self
            .engine
            .exit_after
            .is_some_and(|after| self.born.elapsed() >= after);
        Ok((self.stopped || ended).then_some(0))
    }

    fn screenshot(&mut self, dest: &Path) -> Result<()> {
        if self.engine.fail_screenshot {
            return Err(Error::Engine(format!("could not write {}", dest.display())));
        }
        fs::write(dest, "png").unwrap();
        Ok(())
    }

    fn cut_short(&self) -> Arc<AtomicBool> {
        self.cut_short.clone()
    }

    fn shutdown(&mut self, mode: ShutdownMode) -> Result<()> {
        self.engine.shutdowns.lock().unwrap().push(mode);
        let until = Instant::now() + self.engine.shutdown_takes;
        while Instant::now() < until && !self.cut_short.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        self.stopped = true;
        Ok(())
    }
}

impl Drop for FakeVm {
    fn drop(&mut self) {
        self.engine.vms_alive.fetch_sub(1, Ordering::SeqCst);
    }
}

const FAKE_STATS: GuestStats = GuestStats {
    cpu_percent: 12.5,
    mem_used_kb: 600_000,
    mem_total_kb: 4_000_000,
    disk_free_kb: 9_000_000,
};

struct FakeAgent {
    step: Duration,
    cancelled: Arc<AtomicBool>,
    stats_take: Duration,
    stats_waiting: Arc<AtomicUsize>,
    stats_most_waiting: Arc<AtomicUsize>,
}

impl AgentHandle for FakeAgent {
    fn stats(&self) -> Result<GuestStats> {
        let now = self.stats_waiting.fetch_add(1, Ordering::SeqCst) + 1;
        self.stats_most_waiting.fetch_max(now, Ordering::SeqCst);
        thread::sleep(self.stats_take);
        self.stats_waiting.fetch_sub(1, Ordering::SeqCst);
        Ok(FAKE_STATS)
    }

    fn run(
        &self,
        request: &RunRequest,
        on: &mut dyn FnMut(RunEvent<'_>) -> bool,
    ) -> Result<RunReport> {
        on(RunEvent::Started { pid: 77 });
        for word in &request.argv {
            on(RunEvent::Output {
                err: false,
                text: word,
            });
        }
        on(RunEvent::Output {
            err: true,
            text: "\u{1b}]0;title\u{7}warn",
        });
        Ok(RunReport {
            pid: 77,
            code: Some(5),
            signal: None,
            timed_out: false,
            output_cut: false,
        })
    }

    fn copy_out(
        &self,
        request: &CopyOutRequest,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Landed> {
        let mut landing = Landing::new(&request.dest, request.max_bytes)?;
        landing.item(&request.path, false, 4)?;
        landing.data(b"da")?;
        progress(2);
        landing.data(b"ta")?;
        progress(4);
        landing.file_end("3a6eb0790f39ac87c94f3856b2dd2c5d110e6811602261a9a923d3bb23adc8b7")?;
        landing.finish()
    }

    fn proc_stats(&self, pid: u32) -> Result<ProcSample> {
        Ok(ProcSample {
            pid,
            alive: true,
            cpu_percent: 12.0,
            rss_kb: 4096,
        })
    }

    fn copy_in(
        &self,
        plan: &DropPlan,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<CopyReport> {
        for step in 1..=20 {
            thread::sleep(self.step);
            if !progress(plan.total_bytes * step / 20) {
                self.cancelled.store(true, Ordering::SeqCst);
                return Err(Error::Cancelled);
            }
        }
        let names = plan
            .items
            .iter()
            .filter(|item| !item.guest.contains('/'))
            .map(|item| item.guest.clone())
            .collect();
        Ok(CopyReport {
            names,
            bytes: plan.total_bytes,
            skipped: plan.skipped.clone(),
        })
    }
}

/// A data folder in a temporary place that already holds an Ubuntu image.
struct Home {
    _dir: tempfile::TempDir,
    paths: DataPaths,
}

impl Deref for Home {
    type Target = DataPaths;
    fn deref(&self) -> &DataPaths {
        &self.paths
    }
}

fn setup() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let paths = DataPaths {
        root: dir.path().join("data"),
    };
    let golden = paths.golden_disk(GuestOs::Ubuntu);
    fs::create_dir_all(golden.parent().unwrap()).unwrap();
    fs::write(golden, "").unwrap();
    Home { _dir: dir, paths }
}

fn spec() -> VmSpec {
    resolve("ubuntu", &Default::default(), 16).unwrap()
}

fn kept(name: &str) -> VmSpec {
    VmSpec {
        persist: Some(name.into()),
        ..spec()
    }
}

fn job<'a>(paths: &'a DataPaths, engine: &'a FakeEngine, spec: VmSpec) -> Supervise<'a> {
    Supervise {
        paths,
        engine,
        spec,
        started: Instant::now(),
        ready_timeout: Duration::from_millis(300),
        stop: Arc::new(AtomicBool::new(false)),
        install: None,
        powered_off: Arc::new(AtomicBool::new(false)),
    }
}

/// An install of the user's own system onto a new disk in the data folder.
fn install_job<'a>(paths: &'a DataPaths, engine: &'a FakeEngine) -> Supervise<'a> {
    let disk = paths.root.join("install.qcow2");
    fs::write(&disk, "").unwrap();
    Supervise {
        install: Some(Install {
            iso: paths.root.join("my.iso"),
            disk,
            vars: paths.root.join("install-vars.fd"),
            kind: SystemKind::Windows,
            firmware: "uefi".into(),
        }),
        ..job(
            paths,
            engine,
            resolve("custom", &Default::default(), 16).unwrap(),
        )
    }
}

#[test]
fn an_install_runs_on_the_given_disk() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        exit_after: Some(Duration::from_millis(300)),
        ..Default::default()
    };
    let job = install_job(&paths, &eng);
    let powered_off = job.powered_off.clone();
    let status = supervise(job, &mut |_| {}).unwrap();
    assert_eq!(status.os, GuestOs::Custom);
    assert_eq!(
        *eng.installs.lock().unwrap(),
        [paths.root.join("install.qcow2")]
    );
    assert_eq!(eng.overlays.load(Ordering::SeqCst), 0, "no disk on top");
    assert!(powered_off.load(Ordering::SeqCst));
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn an_install_restarts_after_a_guest_reset() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        exit_after: Some(Duration::from_millis(200)),
        ends: Arc::new(Mutex::new(vec![EndReason::Reset, EndReason::Reset])),
        ..Default::default()
    };
    let job = install_job(&paths, &eng);
    let powered_off = job.powered_off.clone();
    supervise(job, &mut |_| {}).unwrap();
    assert_eq!(
        eng.installs.lock().unwrap().len(),
        3,
        "two restarts, then off"
    );
    assert!(powered_off.load(Ordering::SeqCst));
    assert_eq!(eng.vms_alive.load(Ordering::SeqCst), 0);
}

/// Issue #67: a restart from inside the guest ends QEMU (WHPX does not
/// reset a guest properly), and the sandbox starts it again.
#[test]
fn a_sandbox_comes_back_after_a_restart_from_inside() {
    let paths = setup();
    let eng = FakeEngine {
        ends: Arc::new(Mutex::new(vec![EndReason::Reset])),
        ..FakeEngine::ready_then_exit(50, 400)
    };
    let mut states = Vec::new();
    let status = supervise(job(&paths, &eng, spec()), &mut |s| states.push(s.state)).unwrap();
    let launches = eng.launches.lock().unwrap().clone();
    assert_eq!(launches.len(), 2, "started again once");
    assert_eq!(launches[0], launches[1], "on the same disk");
    let ready: Vec<usize> = (0..states.len())
        .filter(|&i| states[i] == State::Ready)
        .collect();
    assert!(
        ready.len() >= 2,
        "ready again after the restart: {states:?}"
    );
    assert!(
        states[ready[0]..ready[ready.len() - 1]].contains(&State::Starting),
        "starting while it restarts: {states:?}"
    );
    assert_eq!(status.os, spec().os);
    assert_eq!(eng.vms_alive.load(Ordering::SeqCst), 0);
}

/// The start time is the first start's: a restart later on is no slow
/// start, and a throwaway sandbox keeps no logs for it.
#[test]
fn a_restart_keeps_the_first_start_time() {
    let paths = setup();
    let eng = FakeEngine {
        ends: Arc::new(Mutex::new(vec![EndReason::Reset])),
        ..FakeEngine::ready_then_exit(50, 400)
    };
    let mut times = Vec::new();
    let status = supervise(job(&paths, &eng, spec()), &mut |s| times.push(s.start_ms)).unwrap();
    let first = status.start_ms.unwrap();
    assert!(first < 400, "{first} ms, {times:?}");
    assert_eq!(eng.launches.lock().unwrap().len(), 2);
}

/// Only a guest that restarts before it is ready again counts towards the
/// limit: a long session may restart as often as it likes.
#[test]
fn a_guest_that_gets_ready_between_restarts_may_restart_often() {
    let paths = setup();
    let eng = FakeEngine {
        ends: Arc::new(Mutex::new(vec![EndReason::Reset; 30])),
        ..FakeEngine::ready_then_exit(10, 60)
    };
    supervise(job(&paths, &eng, spec()), &mut |_| {}).unwrap();
    assert_eq!(eng.launches.lock().unwrap().len(), 31);
}

/// A copy that was running when the guest restarted ends with the old
/// machine, not with the sandbox.
#[test]
fn a_restart_cancels_a_copy_in_progress() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        copy_step_ms: 200,
        ends: Arc::new(Mutex::new(vec![EndReason::Reset])),
        ..FakeEngine::ready_then_exit(50, 1500)
    };
    let file = paths.root.join("drop.txt");
    fs::write(&file, "hello").unwrap();
    thread::scope(|scope| {
        let job = job(&paths, &eng, spec());
        scope.spawn(move || supervise(job, &mut |_| {}));
        let id = wait_for_state(&paths, State::Ready);
        let began = Instant::now();
        let answer = copy_in(
            &paths.run().join(&id),
            std::slice::from_ref(&file),
            &mut |_, _| true,
        );
        let took = began.elapsed();
        assert!(answer.is_err(), "the copy cannot finish: {answer:?}");
        assert!(took < Duration::from_millis(2500), "ended after {took:?}");
    });
}

#[test]
fn a_sandbox_that_keeps_restarting_ends() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        exit_after: Some(Duration::from_millis(20)),
        ends: Arc::new(Mutex::new(vec![EndReason::Reset; 100])),
        ..Default::default()
    };
    supervise(job(&paths, &eng, spec()), &mut |_| {}).unwrap();
    let launches = eng.launches.lock().unwrap().len();
    assert!((2..100).contains(&launches), "{launches} starts");
    assert_eq!(eng.vms_alive.load(Ordering::SeqCst), 0);
}

#[test]
fn an_install_that_crashes_is_not_a_power_off() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        exit_after: Some(Duration::from_millis(200)),
        ends: Arc::new(Mutex::new(vec![EndReason::Unknown])),
        ..Default::default()
    };
    let job = install_job(&paths, &eng);
    let powered_off = job.powered_off.clone();
    supervise(job, &mut |_| {}).unwrap();
    assert_eq!(eng.installs.lock().unwrap().len(), 1);
    assert!(!powered_off.load(Ordering::SeqCst));
}

#[test]
fn closing_an_install_is_not_a_power_off() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        ..Default::default()
    };
    let job = install_job(&paths, &eng);
    let (stop, powered_off) = (job.stop.clone(), job.powered_off.clone());
    thread::scope(|scope| {
        let sandbox = scope.spawn(move || supervise(job, &mut |_| {}));
        wait_for_state(&paths, State::Ready);
        stop.store(true, Ordering::SeqCst);
        sandbox.join().unwrap().unwrap();
    });
    assert!(!powered_off.load(Ordering::SeqCst));
}

/// Everything in the run folder, whatever its name.
fn run_ids(paths: &DataPaths) -> Vec<String> {
    let Ok(entries) = fs::read_dir(paths.run()) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn ask(paths: &DataPaths, id: &str, req: &Request) -> Result<Status> {
    request(&paths.run().join(id), req, SECOND)
}

fn wait_for_state(paths: &DataPaths, state: State) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        for id in list_ids(paths).unwrap_or_default() {
            if ask(paths, &id, &Request::Status).is_ok_and(|status| status.state == state) {
                return id;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("no sandbox reached {state:?}");
}

/// Runs a sandbox on another thread while `client` talks to it. The sandbox
/// is told to stop when `client` is done, however it ended.
fn with_running<R>(
    paths: &DataPaths,
    engine: &FakeEngine,
    spec: VmSpec,
    client: impl FnOnce() -> R,
) -> (Result<Status>, R) {
    let job = job(paths, engine, spec);
    let stop = job.stop.clone();
    thread::scope(|scope| {
        let sandbox = scope.spawn(move || supervise(job, &mut |_| {}));
        let outcome = catch_unwind(AssertUnwindSafe(client));
        stop.store(true, Ordering::SeqCst);
        let result = sandbox.join().unwrap();
        match outcome {
            Ok(value) => (result, value),
            Err(panic) => resume_unwind(panic),
        }
    })
}

/// `with_running` for a sandbox that must close without an error.
fn while_running<R>(
    paths: &DataPaths,
    engine: &FakeEngine,
    spec: VmSpec,
    client: impl FnOnce() -> R,
) -> R {
    let (result, value) = with_running(paths, engine, spec, client);
    result.unwrap();
    value
}

/// A process to stand in for the app that owns a sandbox.
fn owner_process() -> std::process::Child {
    let mut ping = std::process::Command::new("ping");
    if cfg!(windows) {
        ping.args(["-n", "30", "127.0.0.1"]);
    } else {
        ping.args(["-c", "30", "127.0.0.1"]);
    }
    ping.stdout(std::process::Stdio::null()).spawn().unwrap()
}

/// Runs a sandbox owned by a process, kills the owner once the sandbox is
/// ready, and gives what the supervisor returned and how long it took.
fn owner_dies(paths: &DataPaths, eng: &FakeEngine, spec: VmSpec) -> (Result<Status>, Duration) {
    let mut owner = owner_process();
    let spec = VmSpec {
        owner_pid: Some(owner.id()),
        ..spec
    };
    let job = job(paths, eng, spec);
    thread::scope(|scope| {
        let sandbox = scope.spawn(move || supervise(job, &mut |_| {}));
        wait_for_state(paths, State::Ready);
        owner.kill().unwrap();
        owner.wait().unwrap();
        let killed = Instant::now();
        let result = sandbox.join().unwrap();
        (result, killed.elapsed())
    })
}

#[test]
fn a_throwaway_sandbox_closes_when_its_owner_dies() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let (result, took) = owner_dies(&paths, &eng, spec());
    assert_eq!(result.unwrap().state, State::Closing);
    assert!(took < 3 * SECOND, "{took:?}");
    assert_eq!(eng.shutdowns(), [ShutdownMode::Kill]);
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn a_kept_sandbox_shuts_down_cleanly_when_its_owner_dies() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let (result, _) = owner_dies(&paths, &eng, kept("owned"));
    result.unwrap();
    assert!(
        matches!(eng.shutdowns()[..], [ShutdownMode::Graceful { .. }]),
        "{:?}",
        eng.shutdowns()
    );
    assert!(paths.sandboxes().join("owned").exists(), "its disk is kept");
}

#[test]
fn no_owner_means_no_watch() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let ready_a_while = while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        thread::sleep(Duration::from_millis(500));
        ask(&paths, &id, &Request::Status).unwrap().state
    });
    assert_eq!(ready_a_while, State::Ready);
}

#[test]
fn the_status_names_the_display_socket() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let display = while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        ask(&paths, &id, &Request::Status).unwrap().display
    });
    let display = display.expect("every sandbox has a display socket");
    assert_eq!(display.file_name().unwrap(), "vnc.sock");
}

#[test]
fn throwaway_run_leaves_nothing() {
    let (paths, eng) = (setup(), FakeEngine::ready_then_exit(50, 300));
    let mut seen = vec![];
    let last = supervise(job(&paths, &eng, spec()), &mut |s| seen.push(s.state)).unwrap();
    assert!(run_ids(&paths).is_empty());
    assert_eq!(seen, [State::Starting, State::Ready, State::Closing]);
    assert_eq!(last.state, State::Closing);
    assert_eq!(last.facts, Some(facts()));
    assert!(
        eng.shutdowns().is_empty(),
        "the machine had ended by itself"
    );
    assert_eq!(eng.vms_alive.load(Ordering::SeqCst), 0);
    assert!(
        !paths.sandboxes().exists(),
        "a throwaway sandbox keeps nothing"
    );
}

#[test]
fn the_agent_version_reaches_the_status() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        ..FakeEngine::ready_then_exit(50, 300)
    };
    let mut ready_agent = None;
    supervise(job(&paths, &eng, spec()), &mut |s| {
        if s.state == State::Ready {
            ready_agent = s.agent;
        }
    })
    .unwrap();
    assert_eq!(ready_agent, Some(1));
    let old = FakeEngine::ready_then_exit(50, 300);
    let last = supervise(job(&paths, &old, spec()), &mut |_| {}).unwrap();
    assert_eq!(last.agent, None, "an image without the agent reports none");
}

#[test]
fn a_program_run_streams_its_output_then_the_report() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(2),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let run_dir = paths.run().join(&id);
        let req = RunRequest {
            argv: vec!["uname".into(), "-a".into()],
            cwd: None,
            timeout_s: 60,
            max_output: 1024,
        };
        let (mut out, mut err, mut pid) = (String::new(), String::new(), 0);
        let report = run_program(&run_dir, &req, &mut |event| {
            match event {
                RunEvent::Started { pid: p } => pid = p,
                RunEvent::Output { err: false, text } => out.push_str(text),
                RunEvent::Output { err: true, text } => err.push_str(text),
                RunEvent::Tick => {}
            }
            true
        })
        .unwrap();
        assert_eq!((pid, out.as_str()), (77, "uname-a"));
        assert_eq!(
            err, "\u{1b}]0;title\u{7}warn",
            "the client filters, not the channel"
        );
        assert_eq!(report.code, Some(5));
        let sample = proc_stats(&run_dir, 77).unwrap();
        assert_eq!((sample.pid, sample.rss_kb), (77, 4096));
    });
}

#[test]
fn an_image_with_an_old_agent_says_to_rebuild_it() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let req = RunRequest {
            argv: vec!["true".into()],
            cwd: None,
            timeout_s: 60,
            max_output: 1024,
        };
        let said = run_program(&paths.run().join(&id), &req, &mut |_| true)
            .unwrap_err()
            .to_string();
        assert!(said.contains("petri image build <name>"), "{said}");
    });
}

#[test]
fn a_copy_out_streams_progress_then_lands() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(3),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let dest = paths.root.join("out");
        let req = CopyOutRequest {
            path: "data.bin".into(),
            dest: dest.clone(),
            max_bytes: 1024,
        };
        let mut seen = vec![];
        let landed = copy_out(&paths.run().join(&id), &req, &mut |done| {
            seen.push(done);
            true
        })
        .unwrap();
        assert_eq!((landed.files, landed.bytes), (1, 4));
        assert_eq!(seen.last(), Some(&4));
        assert_eq!(fs::read(dest.join("data.bin")).unwrap(), b"data");
    });
    // An image whose agent cannot send files says to rebuild it.
    let eng = FakeEngine {
        agent: Some(2),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let req = CopyOutRequest {
            path: "data.bin".into(),
            dest: paths.root.join("out2"),
            max_bytes: 1024,
        };
        let said = copy_out(&paths.run().join(&id), &req, &mut |_| true)
            .unwrap_err()
            .to_string();
        assert!(said.contains("petri image build <name>"), "{said}");
        assert!(!paths.root.join("out2").exists());
    });
}

#[test]
fn copy_in_streams_progress_then_the_report() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        copy_step_ms: 10,
        ..FakeEngine::ready_forever(50)
    };
    let file = paths.root.join("drop.txt");
    fs::write(&file, "hello").unwrap();
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let mut seen = vec![];
        let report = copy_in(
            &paths.run().join(&id),
            std::slice::from_ref(&file),
            &mut |done, total| {
                seen.push((done, total));
                true
            },
        )
        .unwrap();
        assert_eq!(report.names, ["drop.txt"]);
        assert_eq!(report.bytes, 5);
        assert!(!seen.is_empty());
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "{seen:?}");
        assert!(seen.iter().all(|(_, total)| *total == 5), "{seen:?}");
        // The supervisor still answers while nothing is copied.
        assert_eq!(
            ask(&paths, &id, &Request::Status).unwrap().state,
            State::Ready
        );
    });
}

#[test]
fn a_caller_that_hangs_up_cancels_the_copy() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        copy_step_ms: 100,
        ..FakeEngine::ready_forever(50)
    };
    let file = paths.root.join("drop.txt");
    fs::write(&file, "hello").unwrap();
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let answer = copy_in(
            &paths.run().join(&id),
            std::slice::from_ref(&file),
            &mut |_, _| false,
        );
        assert_eq!(answer.unwrap_err().code(), "cancelled");
        let deadline = Instant::now() + 5 * SECOND;
        while !eng.copy_cancelled.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "the copy went on after the caller left"
            );
            thread::sleep(Duration::from_millis(20));
        }
    });
}

#[test]
fn a_copy_of_a_missing_file_is_an_io_error() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let gone = paths.root.join("gone.txt");
        let answer = copy_in(&paths.run().join(&id), &[gone], &mut |_, _| true);
        assert_eq!(answer.unwrap_err().code(), "io");
    });
}

#[test]
fn a_vm_without_an_agent_is_ready_at_once() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        ..Default::default()
    };
    while_running(&paths, &eng, spec(), || {
        let started = Instant::now();
        let id = wait_for_state(&paths, State::Ready);
        assert!(started.elapsed() < 5 * SECOND, "no wait for a report");
        let status = ask(&paths, &id, &Request::Status).unwrap();
        assert_eq!(status.facts, None);
        assert_eq!(status.agent, None);
        assert!(status.start_ms.is_some());
    });
}

#[test]
fn agent_requests_to_a_vm_without_one_say_no_agent() {
    let paths = setup();
    let eng = FakeEngine {
        silent: true,
        ..Default::default()
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let run = paths.run().join(&id);
        let file = paths.root.join("x.txt");
        fs::write(&file, "x").unwrap();
        let req = RunRequest {
            argv: vec!["true".into()],
            cwd: None,
            timeout_s: 60,
            max_output: 1024,
        };
        let out = CopyOutRequest {
            path: "data.bin".into(),
            dest: paths.root.join("out"),
            max_bytes: 1024,
        };
        let answers = [
            stats(&run, SECOND).unwrap_err(),
            copy_in(&run, &[file], &mut |_, _| true).unwrap_err(),
            run_program(&run, &req, &mut |_| true).unwrap_err(),
            copy_out(&run, &out, &mut |_| true).unwrap_err(),
            proc_stats(&run, 1).unwrap_err(),
        ];
        for error in answers {
            assert_eq!(error.code(), "no_agent", "{error}");
            assert!(error.to_string().contains("no Petribox agent"), "{error}");
        }
    });
}

#[test]
fn stats_without_an_agent_is_unsupported() {
    let paths = setup();
    let old = FakeEngine::ready_forever(50);
    while_running(&paths, &old, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let answer = stats(&paths.run().join(&id), SECOND);
        assert_eq!(answer.unwrap_err().code(), "agent_missing");
        let file = paths.root.join("x.txt");
        fs::write(&file, "x").unwrap();
        let answer = copy_in(&paths.run().join(&id), &[file], &mut |_, _| true);
        assert_eq!(answer.unwrap_err().code(), "agent_missing");
    });
    let eng = FakeEngine {
        agent: Some(1),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        assert_eq!(stats(&paths.run().join(&id), SECOND).unwrap(), FAKE_STATS);
    });
}

#[test]
fn a_stuck_agent_gets_one_stats_request_at_a_time() {
    let paths = setup();
    let eng = FakeEngine {
        agent: Some(1),
        stats_take: 2 * SECOND,
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let run = paths.run().join(&id);
        // A window that gives up quickly and asks again, as the app does.
        let asked: Vec<_> = (0..20)
            .map(|_| {
                let run = run.clone();
                thread::spawn(move || stats(&run, Duration::from_millis(300)))
            })
            .collect();
        let answers: Vec<_> = asked.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(
            answers
                .iter()
                .any(|a| a.as_ref().is_err_and(|e| e.code() == "busy")),
            "extra requests are answered busy right away: {answers:?}"
        );
        assert_eq!(eng.stats_most_waiting.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn persistent_disk_survives() {
    let (paths, eng) = (setup(), FakeEngine::ready_then_exit(50, 300));
    supervise(job(&paths, &eng, kept("box-1")), &mut |_| {}).unwrap();
    let dir = paths.sandbox_dir("box-1");
    assert!(dir.join("disk.qcow2").exists() && dir.join("sandbox.json").exists());
    assert!(
        fs::read_to_string(dir.join("sandbox.json"))
            .unwrap()
            .contains("ubuntu")
    );
    assert!(run_ids(&paths).is_empty());

    fs::write(dir.join("disk.qcow2"), "what the guest wrote").unwrap();
    supervise(job(&paths, &eng, kept("box-1")), &mut |_| {}).unwrap();
    assert_eq!(
        eng.overlays.load(Ordering::SeqCst),
        1,
        "the second run uses the same disk"
    );
    assert_eq!(
        fs::read_to_string(dir.join("disk.qcow2")).unwrap(),
        "what the guest wrote"
    );
}

#[test]
fn stop_request_closes_a_throwaway_with_kill() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let (result, reply) = with_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        ask(&paths, &id, &Request::Stop { force: false }).unwrap()
    });
    assert_eq!(reply.state, State::Closing);
    assert_eq!(result.unwrap().state, State::Closing);
    assert_eq!(eng.shutdowns(), [ShutdownMode::Kill]);
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn persistent_stop_is_graceful_unless_forced() {
    for (force, expected) in [
        (
            false,
            ShutdownMode::Graceful {
                wait: GRACEFUL_WAIT,
            },
        ),
        (true, ShutdownMode::Kill),
    ] {
        let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
        let (result, _) = with_running(&paths, &eng, kept("box-1"), || {
            let id = wait_for_state(&paths, State::Ready);
            ask(&paths, &id, &Request::Stop { force }).unwrap();
        });
        result.unwrap();
        assert_eq!(eng.shutdowns(), [expected], "force = {force}");
    }
}

#[test]
fn same_name_twice_is_busy() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    while_running(&paths, &eng, kept("box-1"), || {
        let first = wait_for_state(&paths, State::Ready);
        let second = supervise(job(&paths, &eng, kept("box-1")), &mut |_| {});
        assert!(matches!(second, Err(Error::Busy(name)) if name == "box-1"));
        assert_eq!(run_ids(&paths), [first], "the refused start left no folder");
    });
    // The name is free again once the first one has closed.
    let again = FakeEngine::ready_then_exit(10, 50);
    supervise(job(&paths, &again, kept("box-1")), &mut |_| {}).unwrap();
}

#[test]
fn stop_flag_closes() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let job = job(&paths, &eng, spec());
    let stop = job.stop.clone();
    let (last, waited) = thread::scope(|scope| {
        let helper = scope.spawn(|| {
            // Set the flag also when the wait fails, or `supervise` never ends.
            let waited = catch_unwind(AssertUnwindSafe(|| wait_for_state(&paths, State::Ready)));
            stop.store(true, Ordering::SeqCst);
            waited
        });
        let last = supervise(job, &mut |_| {});
        (last, helper.join().unwrap())
    });
    if let Err(panic) = waited {
        resume_unwind(panic);
    }
    assert_eq!(last.unwrap().state, State::Closing);
    assert_eq!(eng.shutdowns(), [ShutdownMode::Kill]);
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn missing_image_is_reported() {
    let paths = setup();
    fs::remove_file(paths.golden_disk(GuestOs::Ubuntu)).unwrap();
    let result = supervise(
        job(&paths, &FakeEngine::ready_forever(50), spec()),
        &mut |_| {},
    );
    assert!(matches!(result, Err(Error::MissingImage(GuestOs::Ubuntu))));
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn failed_launch_cleans_up() {
    let paths = setup();
    let mut seen = vec![];
    let result = supervise(job(&paths, &FakeEngine::failing(), spec()), &mut |s| {
        seen.push(s.state)
    });
    assert!(matches!(result, Err(Error::Engine(_))));
    assert!(run_ids(&paths).is_empty());
    assert!(
        seen.is_empty(),
        "a sandbox that never started reports no state"
    );
}

#[test]
fn a_failed_overlay_leaves_no_disk() {
    let paths = setup();
    let eng = FakeEngine {
        fail_overlay: true,
        ..FakeEngine::ready_forever(50)
    };
    let result = supervise(job(&paths, &eng, kept("box-1")), &mut |_| {});
    assert!(matches!(result, Err(Error::Engine(_))));
    assert!(
        !paths.sandbox_dir("box-1").join("disk.qcow2").exists(),
        "a half-made disk is never used"
    );
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn silent_guest_becomes_unresponsive_and_can_be_stopped() {
    let (paths, eng) = (setup(), FakeEngine::silent());
    let (result, status) = with_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Unresponsive);
        let status = ask(&paths, &id, &Request::Status).unwrap();
        ask(&paths, &id, &Request::Stop { force: false }).unwrap();
        status
    });
    assert_eq!((status.facts, status.start_ms), (None, None));
    result.unwrap();
    assert!(run_ids(&paths).is_empty());
}

#[test]
fn a_late_guest_still_becomes_ready() {
    let (paths, eng) = (setup(), FakeEngine::ready_then_exit(600, 900));
    let mut seen = vec![];
    supervise(job(&paths, &eng, spec()), &mut |s| seen.push(s.state)).unwrap();
    assert_eq!(
        seen,
        [
            State::Starting,
            State::Unresponsive,
            State::Ready,
            State::Closing
        ]
    );
}

#[test]
fn status_reports_the_sandbox() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let headless = VmSpec {
        headless: true,
        ..kept("box-1")
    };
    let before = Instant::now();
    let (_, (id, status, seen)) = with_running(&paths, &eng, headless, || {
        let id = wait_for_state(&paths, State::Ready);
        let status = ask(&paths, &id, &Request::Status).unwrap();
        (id, status, before.elapsed())
    });
    assert_eq!(
        (status.id, status.os, status.state),
        (id, GuestOs::Ubuntu, State::Ready)
    );
    assert_eq!(
        (status.pid, status.supervisor_pid),
        (4242, std::process::id())
    );
    assert_eq!(
        (status.persist.as_deref(), status.headless),
        (Some("box-1"), true)
    );
    assert_eq!(status.facts, Some(facts()));
    // From the supervisor's start, so at least the engine's 50 ms, and
    // never more than the test saw pass. Setup is counted too, and it takes
    // seconds when many tests start sandboxes at once.
    let start_ms = u128::from(status.start_ms.unwrap());
    assert!(
        (50..=seen.as_millis()).contains(&start_ms),
        "{start_ms} {seen:?}"
    );
}

#[test]
fn screenshot_request_reaches_the_vm() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let shot = paths.root.join("shot.png");
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let status = ask(&paths, &id, &Request::Screenshot { path: shot.clone() }).unwrap();
        assert_eq!(status.state, State::Ready);
        assert!(shot.exists());
    });
}

#[test]
fn a_failed_screenshot_is_only_the_callers_problem() {
    let paths = setup();
    let eng = FakeEngine {
        fail_screenshot: true,
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let shot = paths.root.join("shot.png");
        let error = ask(&paths, &id, &Request::Screenshot { path: shot }).unwrap_err();
        assert_eq!(error.code(), "engine");
        assert!(error.to_string().contains("could not write"), "{error}");
        assert_eq!(
            ask(&paths, &id, &Request::Status).unwrap().state,
            State::Ready
        );
    });
}

#[test]
fn errors_and_the_log_do_not_name_the_home_folder() {
    let Some(home) = petribox_core::paths::home_dir() else {
        return;
    };
    let home_text = home.to_string_lossy().into_owned();
    let paths = setup();
    let eng = FakeEngine {
        fail_screenshot: true,
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let error = ask(
            &paths,
            &id,
            &Request::Screenshot {
                path: home.join("shot.png"),
            },
        )
        .unwrap_err();
        assert!(
            !error.to_string().contains(&home_text),
            "the reply names the home folder"
        );
        assert!(error.to_string().contains('~'), "{error}");
        let log = fs::read_to_string(paths.run().join(&id).join("supervisor.log")).unwrap();
        assert!(log.contains("ready") && log.contains("screenshot"), "{log}");
        assert!(!log.contains(&home_text), "the log names the home folder");
    });
}

fn raw_exchange(paths: &DataPaths, id: &str, line: &str) -> String {
    let mut stream = UnixStream::connect(paths.run().join(id).join("ctl.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).unwrap();
    reply
}

#[test]
fn a_request_that_is_not_understood_gets_an_error() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        for line in ["{\"cmd\":\"dance\"}\n", "hello\n"] {
            let reply: serde_json::Value =
                serde_json::from_str(&raw_exchange(&paths, &id, line)).unwrap();
            assert_eq!(reply["error"]["code"], "unsupported", "{line}");
        }
        assert_eq!(
            ask(&paths, &id, &Request::Status).unwrap().state,
            State::Ready
        );
    });
}

#[test]
fn a_silent_client_does_not_block_the_others() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    while_running(&paths, &eng, spec(), || {
        let id = wait_for_state(&paths, State::Ready);
        let _silent = UnixStream::connect(paths.run().join(&id).join("ctl.sock")).unwrap();
        let status = request(
            &paths.run().join(&id),
            &Request::Status,
            Duration::from_secs(4),
        );
        assert_eq!(status.unwrap().state, State::Ready);
    });
}

#[test]
fn status_answers_while_a_kept_sandbox_closes() {
    let paths = setup();
    let eng = FakeEngine {
        shutdown_takes: Duration::from_millis(1500),
        ..FakeEngine::ready_forever(50)
    };
    while_running(&paths, &eng, kept("box-1"), || {
        let id = wait_for_state(&paths, State::Ready);
        ask(&paths, &id, &Request::Stop { force: false }).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            ask(&paths, &id, &Request::Status).unwrap().state,
            State::Closing
        );
        let shot = Request::Screenshot {
            path: paths.root.join("late.png"),
        };
        assert!(
            ask(&paths, &id, &shot).is_err(),
            "no screenshot of a machine that is closing"
        );
        assert_eq!(
            ask(&paths, &id, &Request::Stop { force: true })
                .unwrap()
                .state,
            State::Closing
        );
    });
    assert_eq!(
        eng.shutdowns(),
        [ShutdownMode::Graceful {
            wait: GRACEFUL_WAIT
        }]
    );
}

#[test]
fn a_forced_stop_cuts_a_clean_shutdown_short() {
    let paths = setup();
    let eng = FakeEngine {
        shutdown_takes: Duration::from_secs(8),
        ..FakeEngine::ready_forever(50)
    };
    let began = std::cell::Cell::new(None);
    while_running(&paths, &eng, kept("box-1"), || {
        let id = wait_for_state(&paths, State::Ready);
        ask(&paths, &id, &Request::Stop { force: false }).unwrap();
        thread::sleep(Duration::from_millis(300));
        ask(&paths, &id, &Request::Stop { force: true }).unwrap();
        began.set(Some(Instant::now()));
    });
    let took = began.get().unwrap().elapsed();
    assert!(
        took < Duration::from_secs(3),
        "the forced stop waited {took:?}"
    );
}

#[test]
fn a_name_that_holds_another_system_is_refused() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    let dir = paths.sandbox_dir("box-1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("sandbox.json"), r#"{"os":"windows11"}"#).unwrap();
    let result = supervise(job(&paths, &eng, kept("box-1")), &mut |_| {});
    assert!(matches!(result, Err(Error::Config { field, .. }) if field == "name"));
    assert!(!dir.join("disk.qcow2").exists() && run_ids(&paths).is_empty());
    assert!(
        fs::read_to_string(dir.join("sandbox.json"))
            .unwrap()
            .contains("windows11")
    );
}

#[test]
fn a_name_that_is_a_path_is_refused() {
    let (paths, eng) = (setup(), FakeEngine::ready_forever(50));
    for name in ["..", "../out", "a/b", "", "Box"] {
        let result = supervise(job(&paths, &eng, kept(name)), &mut |_| {});
        assert!(matches!(result, Err(Error::Config { .. })), "{name:?}");
    }
    assert!(run_ids(&paths).is_empty() && !paths.sandboxes().exists());
    assert_eq!(eng.overlays.load(Ordering::SeqCst), 0);
}

#[test]
fn dead_socket_answers_fast() {
    let paths = setup();
    let dir = paths.run().join("aaaa0000");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("ctl.sock"), "").unwrap();
    let started = Instant::now();
    let result = request(&dir, &Request::Status, SECOND);
    assert!(matches!(result, Err(Error::NoSuchSandbox(id)) if id == "aaaa0000"));
    assert!(started.elapsed() < Duration::from_millis(1500));
    let missing = request(&paths.run().join("bbbb1111"), &Request::Status, SECOND);
    assert!(matches!(missing, Err(Error::NoSuchSandbox(id)) if id == "bbbb1111"));
}
