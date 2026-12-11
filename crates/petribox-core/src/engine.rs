//! The interface every virtual machine engine implements. The supervisor
//! knows a sandbox only through these two traits.

use crate::Result;
use crate::dropplan::{CopyReport, DropPlan};
use crate::rundir::RunDir;
use crate::spec::VmSpec;
use petribox_proto::GuestStats;
use serde::{Deserialize, Serialize};
use std::path::Path;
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

    /// A handle to the guest agent that other threads can use, once the
    /// agent has said hello.
    fn agent(&self) -> Option<Arc<dyn AgentHandle>> {
        None
    }

    /// The engine's exit code if it has ended.
    fn try_wait_exit(&mut self) -> Result<Option<i32>>;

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
}
