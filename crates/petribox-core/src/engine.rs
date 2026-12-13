//! The interface every virtual machine engine implements. The supervisor
//! knows a sandbox only through these two traits.

use crate::dropplan::{CopyReport, DropPlan};
pub use crate::landing::Landed;
use crate::rundir::RunDir;
use crate::spec::{SystemKind, VmSpec};
use crate::{Error, Result};
pub use petribox_proto::{GuestStats, ProcSample};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// What an engine can do, so a request for something it cannot do is
/// refused before anything starts.
#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    /// The guest can be shown a CPU name of the user's choice.
    pub cpu_name: bool,
    /// Commands can be run inside the guest.
    pub agent: bool,
    /// A sandbox can start from a saved running state.
    pub snapshot_start: bool,
}

/// What the guest reports about itself once it is up. This is how the
/// hardware a sandbox was asked for is checked against what the guest sees.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuestFacts {
    pub cpus: u32,
    pub mem_total_kb: u64,
    pub mem_used_kb: u64,
    /// Network cards other than loopback.
    pub nics: u32,
    pub cpu_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShutdownMode {
    /// End the engine at once. Right for a sandbox whose disk is thrown away.
    Kill,
    /// Ask the guest to shut down and give it `wait` to do so, then end the
    /// engine anyway. Right for a sandbox whose disk is kept.
    Graceful { wait: Duration },
}

pub trait Engine: Send + Sync {
    fn capabilities(&self) -> Capabilities;

    /// Makes `overlay`, an empty disk that reads through to `backing` and
    /// takes every write itself.
    fn create_overlay(&self, backing: &Path, overlay: &Path) -> Result<()>;

    /// Starts a virtual machine on `disk`. Its sockets and logs go into `run`.
    fn launch(&self, spec: &VmSpec, run: &RunDir, disk: &Path) -> Result<Box<dyn Vm>>;

    /// Starts a machine that installs the user's own system from an ISO
    /// onto `install.disk`, which it writes directly.
    fn launch_install(
        &self,
        _spec: &VmSpec,
        _run: &RunDir,
        _install: &Install,
    ) -> Result<Box<dyn Vm>> {
        Err(Error::Unsupported(
            "installing from an ISO on this engine".into(),
        ))
    }
}

/// An install of the user's own system from their ISO.
#[derive(Clone, Debug)]
pub struct Install {
    /// The installer, opened read-only.
    pub iso: PathBuf,
    /// The new, empty disk the system is installed on.
    pub disk: PathBuf,
    /// The UEFI settings the install keeps, across restarts and into the
    /// image. Made on the first start.
    pub vars: PathBuf,
    pub kind: SystemKind,
    /// `uefi` or `bios`, as in an image's manifest.
    pub firmware: String,
}

/// Why a machine ended by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// The guest restarted, and the engine ended in place of resetting.
    Reset,
    /// The guest powered off.
    PowerOff,
    /// A crash, or no word from the engine.
    Unknown,
}

/// A running virtual machine. Dropping it ends the machine.
pub trait Vm: Send {
    /// The process id of the engine.
    fn pid(&self) -> u32;

    /// The guest's report once it has sent one. Returns within about 100 ms.
    fn poll_ready(&mut self) -> Result<Option<GuestFacts>>;

    /// The guest agent's protocol version, once it has said hello. Images
    /// built before the agent existed have none.
    fn agent_version(&self) -> Option<u32> {
        None
    }

    /// Whether the guest says when it is ready. A system without the
    /// Petribox agent, such as one the user installed by hand, never does;
    /// it counts as ready once the engine runs.
    fn reports_ready(&self) -> bool {
        true
    }

    /// A handle to the guest agent that other threads can use, once the
    /// agent has said hello.
    fn agent(&self) -> Option<Arc<dyn AgentHandle>> {
        None
    }

    /// The engine's exit code if it has ended.
    fn try_wait_exit(&mut self) -> Result<Option<i32>>;

    /// Why the engine ended, once `try_wait_exit` has said it did.
    fn end_reason(&mut self) -> EndReason {
        EndReason::Unknown
    }

    /// Saves what the guest's screen shows as a PNG file.
    fn screenshot(&mut self, dest: &Path) -> Result<()>;

    /// Returns once the engine process is gone.
    fn shutdown(&mut self, mode: ShutdownMode) -> Result<()>;

    /// A flag another thread sets to cut a graceful `shutdown` short: the
    /// wait for the guest ends at once and the engine is ended.
    fn cut_short(&self) -> Arc<AtomicBool>;
}

/// The guest agent of a running sandbox. Calls from several threads take
/// turns; a copy holds the agent until it ends.
pub trait AgentHandle: Send + Sync {
    fn stats(&self) -> Result<GuestStats>;
    /// Copies `plan` onto the guest's Desktop. `progress` gets the bytes sent
    /// so far and returns `false` to cancel, which gives `Error::Cancelled`.
    fn copy_in(&self, plan: &DropPlan, progress: &mut dyn FnMut(u64) -> bool)
    -> Result<CopyReport>;

    /// Runs a program in the guest. `on` hears it start, each piece of its
    /// output and a tick about every quarter second; it returns `false` to
    /// end the program. Stats and process readings still answer meanwhile.
    fn run(
        &self,
        request: &RunRequest,
        on: &mut dyn FnMut(RunEvent<'_>) -> bool,
    ) -> Result<RunReport> {
        let _ = (request, on);
        Err(Error::Unsupported(
            "running programs in this sandbox".into(),
        ))
    }

    /// CPU and memory of guest process `pid`, read over about 200 ms.
    fn proc_stats(&self, pid: u32) -> Result<ProcSample> {
        let _ = pid;
        Err(Error::Unsupported(
            "reading processes in this sandbox".into(),
        ))
    }

    /// Copies a file or folder out of the guest into a new folder on this
    /// PC, through `crate::landing::Landing`. `progress` gets the bytes so
    /// far and returns `false` to cancel. On any error the new folder is
    /// gone.
    fn copy_out(
        &self,
        request: &CopyOutRequest,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Landed> {
        let _ = (request, progress);
        Err(Error::Unsupported(
            "copying files out of this sandbox".into(),
        ))
    }
}

/// A file or folder to copy out of a guest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CopyOutRequest {
    /// Relative to the guest user's home, such as `Desktop/report`.
    pub path: String,
    /// A folder on this PC that does not exist yet.
    pub dest: std::path::PathBuf,
    /// The most file data to take.
    pub max_bytes: u64,
}

/// The default size limit of a copy out of a guest.
pub const COPY_OUT_MAX: u64 = 1024 * 1024 * 1024;

/// A program to run in a guest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRequest {
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// A folder relative to the guest user's home; the home when `None`.
    pub cwd: Option<String>,
    /// The guest ends the program after this many seconds.
    pub timeout_s: u32,
    /// Past this much output the program is ended and the rest dropped.
    pub max_output: u64,
}

/// The default time limit of a program run in a guest.
pub const RUN_TIMEOUT_S: u32 = 600;
/// The default output limit of a program run in a guest.
pub const RUN_MAX_OUTPUT: u64 = 16 * 1024 * 1024;

/// How a program run in a guest ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub pid: u32,
    /// Its exit code, when it ended by itself.
    pub code: Option<i32>,
    /// The signal that ended it, on Linux guests.
    pub signal: Option<i32>,
    /// It ran past its time limit and was ended.
    pub timed_out: bool,
    /// It printed more than the output limit and was ended.
    pub output_cut: bool,
}

/// What a running program did, for `AgentHandle::run`'s callback.
#[derive(Debug, PartialEq)]
pub enum RunEvent<'a> {
    Started { pid: u32 },
    Output { err: bool, text: &'a str },
    Tick,
}
