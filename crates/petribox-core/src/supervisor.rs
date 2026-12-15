//! Runs one sandbox from start to cleanup. One supervisor process owns one
//! sandbox, and there is no background service.
//!
//! Nothing here prints. What happens goes to `supervisor.log` in the run
//! folder and to the caller's `on_change`.

use crate::config::check_sandbox_name;
use crate::control::{self, Caller, Listener, Request, State, Status};
use crate::dropplan::{self, CopyReport};
use crate::engine::{
    AgentHandle, EndReason, Engine, Install, RunEvent, RunReport, RunRequest, ShutdownMode, Vm,
};
use crate::images::{SandboxInfo, load_sandbox_info, save_sandbox_info};
use crate::os;
use crate::paths::{DataPaths, scrub};
use crate::rundir::{LOCKLESS_GRACE, RunDir, sweep};
use crate::spec::{GuestOs, VmSpec};
use crate::{Error, Result};
use petribox_proto::{FETCH_VERSION, RUN_VERSION};
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long the guest gets to report that it is up.
pub const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// How long a guest that keeps its data gets to shut down by itself.
pub const GRACEFUL_WAIT: Duration = Duration::from_secs(90);
/// How often the supervisor looks at the engine, the guest and the stop flag.
const TICK: Duration = Duration::from_millis(100);
const DISK_FILE: &str = "disk.qcow2";
const LOCK_FILE: &str = "lock";
const LOG_FILE: &str = "supervisor.log";

pub struct Supervise<'a> {
    pub paths: &'a DataPaths,
    pub engine: &'a dyn Engine,
    pub spec: VmSpec,
    /// When the user's command began. The start time is measured from here.
    pub started: Instant,
    pub ready_timeout: Duration,
    /// Set this to close the sandbox, for example from a Ctrl+C handler.
    pub stop: Arc<AtomicBool>,
    /// Install the user's own system instead of running an image.
    pub install: Option<Install>,
    /// Set when the machine ended because the guest powered off, which for
    /// an install means the system is ready to be kept.
    pub powered_off: Arc<AtomicBool>,
}

/// How often a sandbox or an install may restart the machine in a row,
/// before its guest is ready again. Setups restart a few times; far more
/// means one is going round in circles.
const MAX_RESTARTS: u32 = 20;

/// Runs the sandbox `job` describes and returns when it has closed and its
/// run folder is gone. `on_change` is called each time the state changes.
pub fn supervise(job: Supervise, on_change: &mut dyn FnMut(&Status)) -> Result<Status> {
    if let Some(name) = &job.spec.persist {
        check_sandbox_name(name)?;
    }
    sweep(job.paths, LOCKLESS_GRACE)?;
    let image = job.paths.golden_disk(job.spec.os);
    if job.install.is_none() && !image.is_file() {
        return Err(Error::MissingImage(job.spec.os));
    }
    let _single = single_copy_lock(job.paths, job.spec.os)?;
    let run = RunDir::create(job.paths)?;
    let outcome = run_sandbox(&job, &run, &image, on_change);
    // Everything that had a file open in the run folder is gone by now.
    let start_ms = outcome.as_ref().ok().and_then(|status| status.start_ms);
    if start_was_slow(start_ms, outcome.is_err()) {
        keep_start_logs(job.paths, &run.path, &run.id);
    }
    let removed = run.remove();
    let status = outcome?;
    removed?;
    Ok(status)
}

/// A start slower than this keeps its logs, to explain it later.
const SLOW_START_MS: u64 = 30_000;
/// How many of those log folders are kept; older ones are deleted.
const KEPT_LOGS: usize = 5;
/// The most of one log that is kept.
const LOG_COPY_LIMIT: u64 = 4 * 1024 * 1024;
/// The logs worth keeping from a run folder.
const START_LOGS: [&str; 3] = [LOG_FILE, "serial.log", "qemu.log"];

/// Whether a start was slow or never finished. A sandbox stopped before it
/// was ready has nothing to explain.
fn start_was_slow(start_ms: Option<u64>, failed: bool) -> bool {
    match start_ms {
        Some(ms) => ms > SLOW_START_MS,
        None => failed,
    }
}

/// Copies the logs of the run folder `run` to `logs/<id>`, and deletes the
/// oldest kept folders beyond `KEPT_LOGS`. Best effort: a log that cannot
/// be kept must not get in the way of cleaning up.
fn keep_start_logs(paths: &DataPaths, run: &Path, id: &str) {
    let dest = paths.logs().join(id);
    if !paths.logs().is_dir() && os::create_private_dir(&paths.logs()).is_err() {
        return;
    }
    if fs::create_dir_all(&dest).is_err() {
        return;
    }
    for name in START_LOGS {
        if let Ok(from) = File::open(run.join(name))
            && let Ok(mut to) = File::create(dest.join(name))
        {
            let _ = std::io::copy(&mut std::io::Read::take(from, LOG_COPY_LIMIT), &mut to);
        }
    }
    let Ok(entries) = fs::read_dir(paths.logs()) else {
        return;
    };
    let mut kept: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    kept.sort();
    let extra = kept.len().saturating_sub(KEPT_LOGS);
    for (_, old) in kept.into_iter().take(extra) {
        let _ = fs::remove_dir_all(old);
    }
}

/// For a system whose license allows one running copy, takes a lock on its
/// image folder for as long as the returned file lives. Windows 11 is the
/// Enterprise Evaluation, whose license allows one instance per license.
fn single_copy_lock(paths: &DataPaths, os: GuestOs) -> Result<Option<File>> {
    if os != GuestOs::Windows11 {
        return Ok(None);
    }
    let dir = paths.image_dir(os);
    fs::create_dir_all(&dir).map_err(|e| Error::io("opening the image folder", e))?;
    let reason = "the windows11 image (one Windows 11 sandbox runs at a time, as its \
                  evaluation license allows one copy; close the other one first)";
    lock_sandbox(&dir, reason).map(Some)
}

/// Takes the lock of a sandbox that keeps its data, so that one process at a
/// time uses its disk. The lock lasts until the returned file is dropped, or
/// until the process ends in any way.
pub fn lock_sandbox(dir: &Path, name: &str) -> Result<File> {
    const CONTEXT: &str = "locking the sandbox";
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE));
    let lock = lock.map_err(|e| Error::io(CONTEXT, e))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(Error::Busy(name.to_string())),
        Err(TryLockError::Error(e)) => Err(Error::io(CONTEXT, e)),
    }
}

/// Opens the folder of a sandbox that keeps its data, making it on first use.
fn open_kept(paths: &DataPaths, name: &str, os: GuestOs) -> Result<(PathBuf, File)> {
    let dir = paths.sandbox_dir(name);
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the sandbox folder", e))?;
    let lock = lock_sandbox(&dir, name)?;
    match load_sandbox_info(&dir)? {
        Some(info) if info.os != os => {
            let reason = format!(
                "sandbox '{name}' already holds {}. Use another name, or delete it with `petri reset {name}`.",
                info.os
            );
            return Err(Error::config("name", reason));
        }
        Some(_) => {}
        None => save_sandbox_info(&dir, &SandboxInfo { os })?,
    }
    Ok((dir, lock))
}

/// Makes the sandbox's disk on top of the image unless it is there already.
/// The disk appears under its real name only once it is complete.
fn ensure_disk(engine: &dyn Engine, image: &Path, disk: &Path) -> Result<()> {
    if disk.exists() {
        return Ok(());
    }
    let partial = disk.with_extension("qcow2.partial");
    let _ = fs::remove_file(&partial);
    let made = engine.create_overlay(image, &partial).and_then(|()| {
        fs::rename(&partial, disk).map_err(|e| Error::io("putting the disk in place", e))
    });
    if made.is_err() {
        let _ = fs::remove_file(&partial);
    }
    made
}

/// The supervisor's own log. It sits in the run folder and goes with it.
struct Log {
    file: Option<File>,
    started: Instant,
}

impl Log {
    fn open(dir: &Path, started: Instant) -> Log {
        Log {
            file: File::create(dir.join(LOG_FILE)).ok(),
            started,
        }
    }

    fn line(&mut self, text: &str) {
        if let Some(file) = &mut self.file {
            let seconds = self.started.elapsed().as_secs_f64();
            let _ = writeln!(file, "{seconds:9.3} {}", scrub(text));
        }
    }
}

struct Session<'a> {
    job: &'a Supervise<'a>,
    status: Status,
    log: Log,
    on_change: &'a mut dyn FnMut(&Status),
}

impl Session<'_> {
    fn current(&mut self) -> Status {
        self.status.uptime_s = self.job.started.elapsed().as_secs();
        self.status.clone()
    }

    fn enter(&mut self, state: State) {
        self.status.state = state;
        let status = self.current();
        self.log.line(&format!("state {}", state.as_str()));
        (self.on_change)(&status);
    }
}

fn run_sandbox(
    job: &Supervise,
    run: &RunDir,
    image: &Path,
    on_change: &mut dyn FnMut(&Status),
) -> Result<Status> {
    let kept = match &job.spec.persist {
        Some(name) => Some(open_kept(job.paths, name, job.spec.os)?),
        None => None,
    };
    let disk = match (&job.install, &kept) {
        (Some(install), _) => install.disk.clone(),
        (None, Some((dir, _lock))) => dir.join(DISK_FILE),
        (None, None) => run.path.join(DISK_FILE),
    };
    if job.install.is_none() {
        ensure_disk(job.engine, image, &disk)?;
    }
    let launch = || match &job.install {
        Some(install) => job.engine.launch_install(&job.spec, run, install),
        None => job.engine.launch(&job.spec, run, &disk),
    };

    let mut log = Log::open(&run.path, job.started);
    let listener = Listener::start(&run.socket(control::SOCKET_NAME)?)?;
    log.line(&format!(
        "sandbox {} {} on {}",
        run.id,
        job.spec.os,
        disk.display()
    ));
    let mut vm = match launch() {
        Ok(vm) => vm,
        Err(error) => {
            log.line(&format!("the engine did not start: {error}"));
            return Err(error);
        }
    };
    let mut launched = Instant::now();
    let status = Status {
        id: run.id.clone(),
        os: job.spec.os,
        state: State::Starting,
        persist: job.spec.persist.clone(),
        pid: vm.pid(),
        supervisor_pid: std::process::id(),
        headless: job.spec.headless,
        network: job.spec.network,
        display: Some(run.path.join(DISPLAY_FILE)),
        start_ms: None,
        facts: None,
        agent: None,
        uptime_s: 0,
    };
    let mut session = Session {
        job,
        status,
        log,
        on_change,
    };
    session.enter(State::Starting);

    let mut force = false;
    // An owner that cannot be watched is an owner that is gone already.
    let owner = match job.spec.owner_pid.map(os::ProcessWatch::open) {
        Some(Err(_)) => {
            session
                .log
                .line("the owner is gone before the sandbox started");
            None
        }
        Some(Ok(watch)) => Some(watch),
        None => None,
    };
    let mut owner_gone = job.spec.owner_pid.is_some() && owner.is_none();
    let mut stop_callers: Vec<Caller> = Vec::new();
    // Stats and copies run on their own threads so the loop stays quick.
    let mut cancel_copies = Arc::new(AtomicBool::new(false));
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    // One stats request reaches the guest at a time. A slow or silent agent
    // must not make this process start a thread for every request.
    let stats_busy = Arc::new(AtomicBool::new(false));
    let mut port_works = vm.reports_ready();
    // Without an agent nothing will report in: the guest is as ready as it
    // gets once the engine runs. `missing` is what agent requests get.
    let missing: fn(&str) -> Error = if port_works {
        |_| Error::AgentMissing
    } else {
        let since_start = job.started.elapsed().as_millis();
        session.status.start_ms = Some(since_start.try_into().unwrap_or(u64::MAX));
        session.enter(State::Ready);
        |what| Error::NoAgent(what.into())
    };
    let mut restarts = 0;
    let ended_by_itself = loop {
        let tick = Instant::now();
        if session.status.facts.is_none() && port_works {
            match vm.poll_ready() {
                Ok(Some(facts)) => {
                    // The first start's time: a restart later is no slow start.
                    let since_start = job.started.elapsed().as_millis();
                    session
                        .status
                        .start_ms
                        .get_or_insert(since_start.try_into().unwrap_or(u64::MAX));
                    // Ready again: only restarts in a row count to the limit.
                    restarts = 0;
                    session.status.facts = Some(facts);
                    session.status.agent = vm.agent_version();
                    session.enter(State::Ready);
                }
                Ok(None) => {}
                Err(error) => {
                    port_works = false;
                    session.log.line(&format!("the guest port failed: {error}"));
                }
            }
        }
        if session.status.state == State::Starting && launched.elapsed() >= job.ready_timeout {
            session.enter(State::Unresponsive);
        }
        if let Some(code) = vm.try_wait_exit()? {
            let reason = vm.end_reason();
            session
                .log
                .line(&format!("the engine ended with code {code} ({reason:?})"));
            // The engine ends at a restart from inside, as WHPX does not
            // reset a guest properly: start it again on the same disk. A
            // guest that keeps restarting ends.
            if reason == EndReason::Reset && restarts < MAX_RESTARTS {
                restarts += 1;
                session
                    .log
                    .line("the guest restarted; starting the engine again");
                // Copies and programs in progress belonged to the machine
                // that ended: stop them rather than wait on it.
                cancel_copies.store(true, Ordering::SeqCst);
                cancel_copies = Arc::new(AtomicBool::new(false));
                vm = launch()?;
                launched = Instant::now();
                session.status.pid = vm.pid();
                port_works = vm.reports_ready();
                if port_works {
                    // Ready again once the guest reports in again.
                    session.status.facts = None;
                    session.status.agent = None;
                    session.enter(State::Starting);
                }
                continue;
            }
            if reason == EndReason::PowerOff {
                job.powered_off.store(true, Ordering::SeqCst);
            }
            break true;
        }

        let mut wait = TICK.saturating_sub(tick.elapsed());
        while let Some((request, caller)) = listener.next(wait) {
            wait = Duration::ZERO;
            workers.retain(|worker| !worker.is_finished());
            match request {
                Request::Status => caller.reply(&Ok(session.current())),
                Request::Stop { force: now } => {
                    session.log.line(&format!("asked to stop, force {now}"));
                    force |= now;
                    stop_callers.push(caller);
                }
                Request::Screenshot { path } => {
                    let answer = vm.screenshot(&path).map(|()| session.current());
                    session.log.line(&match &answer {
                        Ok(_) => format!("screenshot saved to {}", path.display()),
                        Err(error) => format!("screenshot failed: {error}"),
                    });
                    caller.reply(&answer);
                }
                Request::Stats => match vm.agent() {
                    Some(_) if stats_busy.swap(true, Ordering::SeqCst) => {
                        caller.reply::<Status>(&Err(Error::Busy("the sandbox's agent".into())))
                    }
                    Some(agent) => {
                        let busy = stats_busy.clone();
                        workers.push(thread::spawn(move || {
                            let answer = agent.stats();
                            busy.store(false, Ordering::SeqCst);
                            caller.reply(&answer);
                        }))
                    }
                    None => caller.reply::<Status>(&Err(missing("show its memory and CPU use"))),
                },
                Request::CopyIn { paths } => match vm.agent() {
                    Some(agent) => {
                        session
                            .log
                            .line(&format!("copying {} dropped items in", paths.len()));
                        let cancel = cancel_copies.clone();
                        workers.push(thread::spawn(move || {
                            let mut caller = caller;
                            let answer = serve_copy(agent.as_ref(), &paths, &mut caller, &cancel);
                            caller.reply(&answer);
                        }));
                    }
                    None => caller.reply::<Status>(&Err(missing("take files copied in"))),
                },
                Request::Run(run) => match vm.agent() {
                    Some(_) if vm.agent_version() < Some(RUN_VERSION) => {
                        caller.reply::<Status>(&Err(Error::OldAgent));
                    }
                    Some(agent) => {
                        session
                            .log
                            .line(&format!("running a program ({} words)", run.argv.len()));
                        let cancel = cancel_copies.clone();
                        workers.push(thread::spawn(move || {
                            let mut caller = caller;
                            let answer = serve_run(agent.as_ref(), &run, &mut caller, &cancel);
                            caller.reply(&answer);
                        }));
                    }
                    None => caller.reply::<Status>(&Err(missing("run programs for Petribox"))),
                },
                Request::CopyOut(copy) => match vm.agent() {
                    Some(_) if vm.agent_version() < Some(FETCH_VERSION) => {
                        caller.reply::<Status>(&Err(Error::OldAgent));
                    }
                    Some(agent) => {
                        session.log.line("copying out of the sandbox");
                        let cancel = cancel_copies.clone();
                        workers.push(thread::spawn(move || {
                            let mut caller = caller;
                            let answer = agent.copy_out(&copy, &mut |done| {
                                !cancel.load(Ordering::SeqCst) && caller.progress(done, 0)
                            });
                            caller.reply(&answer);
                        }));
                    }
                    None => caller.reply::<Status>(&Err(missing("give files to copy out"))),
                },
                Request::ProcStats { pid } => match vm.agent() {
                    Some(_) if vm.agent_version() < Some(RUN_VERSION) => {
                        caller.reply::<Status>(&Err(Error::OldAgent));
                    }
                    Some(agent) => workers.push(thread::spawn(move || {
                        caller.reply(&agent.proc_stats(pid));
                    })),
                    None => caller.reply::<Status>(&Err(missing("report on a process"))),
                },
            }
        }
        workers.retain(|worker| !worker.is_finished());
        if !owner_gone && owner.as_ref().is_some_and(os::ProcessWatch::exited) {
            session.log.line("the owner ended, so the sandbox closes");
            owner_gone = true;
        }
        if owner_gone || !stop_callers.is_empty() || job.stop.load(Ordering::SeqCst) {
            break false;
        }
    };

    session.enter(State::Closing);
    // A stop cancels copies first; their threads end at the next chunk.
    cancel_copies.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + WORKER_GRACE;
    while workers.iter().any(|w| !w.is_finished()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let closing = Ok(session.current());
    for caller in stop_callers {
        caller.reply(&closing);
    }
    let ended = if ended_by_itself {
        Ok(())
    } else {
        // A throwaway disk is deleted in a moment, so there is nothing to
        // save by waiting for the guest.
        let mode = if job.spec.persist.is_none() || force {
            ShutdownMode::Kill
        } else {
            ShutdownMode::Graceful {
                wait: GRACEFUL_WAIT,
            }
        };
        session.log.line(&format!("closing with {mode:?}"));
        shut_down(vm.as_mut(), mode, &listener, &mut session)
    };
    if let Err(error) = &ended {
        session.log.line(&format!("closing failed: {error}"));
    }
    // The engine goes first, then the control socket, then the lock on a
    // kept sandbox.
    drop(vm);
    drop(listener);
    drop(kept);
    ended?;
    Ok(session.current())
}

/// The VNC socket in the run folder that shows the guest's screen.
pub const DISPLAY_FILE: &str = "vnc.sock";

/// How long a stop waits for copies and stats calls to end.
const WORKER_GRACE: Duration = Duration::from_secs(5);

/// Plans a copy, checks the guest has room for it, and sends it.
fn serve_copy(
    agent: &dyn AgentHandle,
    paths: &[PathBuf],
    caller: &mut Caller,
    cancel: &AtomicBool,
) -> Result<CopyReport> {
    let plan = dropplan::plan(paths)?;
    plan.check_space(agent.stats()?.disk_free_kb)?;
    let total = plan.total_bytes;
    agent.copy_in(&plan, &mut |done| {
        !cancel.load(Ordering::SeqCst) && caller.progress(done, total)
    })
}

/// How often a running program's caller hears that it still runs.
const RUN_TICK_EVERY: Duration = Duration::from_secs(5);

/// Runs a program and streams what it does to the caller. A caller that
/// hangs up, or a stop, ends the program.
fn serve_run(
    agent: &dyn AgentHandle,
    run: &RunRequest,
    caller: &mut Caller,
    cancel: &AtomicBool,
) -> Result<RunReport> {
    forward_run(
        agent,
        run,
        &mut |line| caller.line(line),
        cancel,
        RUN_TICK_EVERY,
    )
}

/// Runs a program and hands each line for its caller to `send`, with a
/// tick after `tick_every` without a line. `send` returns `false` when the
/// caller has gone.
fn forward_run(
    agent: &dyn AgentHandle,
    run: &RunRequest,
    send: &mut dyn FnMut(&serde_json::Value) -> bool,
    cancel: &AtomicBool,
    tick_every: Duration,
) -> Result<RunReport> {
    let mut last_line = Instant::now();
    agent.run(run, &mut |event| {
        let line = match event {
            RunEvent::Started { pid } => serde_json::json!({"started": {"pid": pid}}),
            RunEvent::Output { err, text } => {
                serde_json::json!({"out": {"err": err, "text": text}})
            }
            RunEvent::Tick if last_line.elapsed() >= tick_every => serde_json::json!({"tick": {}}),
            // Only a line sent counts: a tick that is not due yet sends
            // nothing, so it must not restart the wait for the next one.
            RunEvent::Tick => return !cancel.load(Ordering::SeqCst),
        };
        if !send(&line) {
            return false;
        }
        last_line = Instant::now();
        !cancel.load(Ordering::SeqCst)
    })
}

/// Shuts the machine down on another thread and keeps answering requests
/// meanwhile, so `petri list` still shows a sandbox whose guest is slow to stop.
fn shut_down(
    vm: &mut dyn Vm,
    mode: ShutdownMode,
    listener: &Listener,
    session: &mut Session,
) -> Result<()> {
    let cut_short = vm.cut_short();
    thread::scope(|scope| {
        let closer = scope.spawn(move || vm.shutdown(mode));
        while !closer.is_finished() {
            let Some((request, caller)) = listener.next(TICK / 4) else {
                continue;
            };
            match request {
                Request::Stop { force: true } => {
                    session.log.line("asked to stop at once while closing");
                    cut_short.store(true, Ordering::SeqCst);
                    caller.reply(&Ok(session.current()));
                }
                Request::Status | Request::Stop { .. } => caller.reply(&Ok(session.current())),
                Request::Screenshot { .. }
                | Request::Stats
                | Request::CopyIn { .. }
                | Request::Run(_)
                | Request::CopyOut(_)
                | Request::ProcStats { .. } => {
                    caller.reply::<Status>(&Err(Error::Engine("the sandbox is closing".into())));
                }
            }
        }
        closer
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that prints nothing: the agent only ticks, every 20 ms.
    struct Silent;

    impl AgentHandle for Silent {
        fn stats(&self) -> Result<crate::engine::GuestStats> {
            Err(Error::Unsupported("stats".into()))
        }
        fn copy_in(
            &self,
            _: &crate::dropplan::DropPlan,
            _: &mut dyn FnMut(u64) -> bool,
        ) -> Result<CopyReport> {
            Err(Error::Unsupported("copy".into()))
        }
        fn run(
            &self,
            _: &RunRequest,
            on: &mut dyn FnMut(RunEvent<'_>) -> bool,
        ) -> Result<RunReport> {
            on(RunEvent::Started { pid: 7 });
            for _ in 0..25 {
                thread::sleep(Duration::from_millis(20));
                if !on(RunEvent::Tick) {
                    return Err(Error::Cancelled);
                }
            }
            Ok(RunReport {
                pid: 7,
                code: Some(0),
                signal: None,
                timed_out: false,
                output_cut: false,
            })
        }
    }

    #[test]
    fn a_stop_ends_a_program_that_prints_nothing() {
        let run = RunRequest {
            argv: vec!["sleep".into()],
            cwd: None,
            timeout_s: 60,
            max_output: 1 << 20,
        };
        let stopped = AtomicBool::new(true);
        let ended = forward_run(
            &Silent,
            &run,
            &mut |_| true,
            &stopped,
            Duration::from_secs(5),
        );
        assert!(matches!(ended, Err(Error::Cancelled)), "{ended:?}");
    }

    #[test]
    fn a_program_that_prints_nothing_still_tells_its_caller_it_runs() {
        let run = RunRequest {
            argv: vec!["sleep".into()],
            cwd: None,
            timeout_s: 60,
            max_output: 1 << 20,
        };
        let mut lines = Vec::new();
        let report = forward_run(
            &Silent,
            &run,
            &mut |line: &serde_json::Value| {
                lines.push(line.to_string());
                true
            },
            &AtomicBool::new(false),
            Duration::from_millis(100),
        )
        .unwrap();
        assert_eq!(report.code, Some(0));
        let ticks = lines.iter().filter(|l| l.contains("tick")).count();
        // 500 ms of silence with a tick due every 100 ms.
        assert!(ticks >= 3, "{lines:?}");
    }

    #[test]
    fn one_windows11_sandbox_runs_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        let first = single_copy_lock(&paths, GuestOs::Windows11).unwrap();
        assert!(first.is_some());
        let second = single_copy_lock(&paths, GuestOs::Windows11).unwrap_err();
        assert!(matches!(second, Error::Busy(_)), "{second}");
        assert!(
            second.to_string().contains("one Windows 11 sandbox"),
            "{second}"
        );
        drop(first);
        assert!(
            single_copy_lock(&paths, GuestOs::Windows11)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn ubuntu_sandboxes_have_no_such_limit() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        let first = single_copy_lock(&paths, GuestOs::Ubuntu).unwrap();
        assert!(first.is_none());
        assert!(single_copy_lock(&paths, GuestOs::Ubuntu).unwrap().is_none());
    }

    #[test]
    fn a_slow_or_failed_start_keeps_its_logs() {
        assert!(!start_was_slow(Some(12_000), false));
        assert!(start_was_slow(Some(30_001), false));
        assert!(start_was_slow(None, true), "a start that never finished");
        assert!(!start_was_slow(None, false), "stopped before it was ready");
    }

    #[test]
    fn kept_logs_are_copied_capped_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        let run = dir.path().join("run").join("ab12cd34");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join(LOG_FILE), "  0.001 started\n").unwrap();
        fs::write(
            run.join("serial.log"),
            vec![b'x'; (LOG_COPY_LIMIT + 10) as usize],
        )
        .unwrap();
        fs::write(run.join("disk.qcow2"), "not a log").unwrap();
        keep_start_logs(&paths, &run, "ab12cd34");
        let kept = paths.logs().join("ab12cd34");
        assert_eq!(
            fs::read_to_string(kept.join(LOG_FILE)).unwrap(),
            "  0.001 started\n"
        );
        assert_eq!(
            fs::metadata(kept.join("serial.log")).unwrap().len(),
            LOG_COPY_LIMIT
        );
        assert!(!kept.join("disk.qcow2").exists(), "only logs are kept");

        for n in 0..KEPT_LOGS + 2 {
            let id = format!("0000000{n}");
            let other = dir.path().join("run").join(&id);
            fs::create_dir_all(&other).unwrap();
            fs::write(other.join(LOG_FILE), "x").unwrap();
            std::thread::sleep(Duration::from_millis(20));
            keep_start_logs(&paths, &other, &id);
        }
        let left = fs::read_dir(paths.logs()).unwrap().count();
        assert_eq!(left, KEPT_LOGS);
        assert!(!kept.exists(), "the oldest went first");
    }
}
