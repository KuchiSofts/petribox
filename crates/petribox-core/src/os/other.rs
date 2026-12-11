//! The host layer for systems other than Windows. No engine runs on them
//! yet, so this holds only what keeps the core compiling there.

use crate::{Error, Result};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

pub use std::os::unix::net::{UnixListener, UnixStream};

fn unsupported() -> Error {
    Error::Unsupported("this host".into())
}

pub struct KillOnDropJob(());

impl KillOnDropJob {
    pub fn new() -> Result<Self> {
        Err(unsupported())
    }

    pub fn assign(&self, _child: &Child) -> Result<()> {
        Err(unsupported())
    }
}

/// Elsewhere a process group already ends with the supervisor's signal.
pub fn end_children_with_this_process() -> Result<()> {
    Ok(())
}

pub fn spawn_detached(_cmd: &mut Command) -> Result<Child> {
    Err(unsupported())
}

/// Puts the child in its own process group, so Ctrl+C in this terminal does not reach it.
pub fn own_process_group(cmd: &mut Command) {
    cmd.process_group(0);
}

/// Elsewhere file names are passed on as bytes, so every name fits.
pub fn fits_code_page(_path: &Path) -> bool {
    true
}

/// Makes the folder `dir` with access for the current user only. Fails
/// with `AlreadyExists` when `dir` is there.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    const OWNER_ONLY: u32 = 0o700;
    std::fs::DirBuilder::new().mode(OWNER_ONLY).create(dir)
}

pub fn run_elevated(_exe: &Path, _args: &[String]) -> Result<i32> {
    Err(unsupported())
}

pub fn windows_feature_enabled(_name: &str) -> Option<bool> {
    None
}

/// A command that reads no input.
pub fn quiet_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    cmd
}

pub fn run_as_invoker(_exe: &Path, _arguments: &str) -> Result<i32> {
    Err(unsupported())
}

pub fn open_web_page(_url: &str) -> Result<()> {
    Err(Error::Unsupported(
        "opening a web page on this system".into(),
    ))
}

pub fn enable_windows_feature(_name: &str) -> Result<()> {
    Err(unsupported())
}

/// Watches another process, to notice when it has ended.
pub struct ProcessWatch(u32);

impl ProcessWatch {
    pub fn open(pid: u32) -> Result<ProcessWatch> {
        if pid == 0 || !Path::new(&format!("/proc/{pid}")).exists() {
            return Err(Error::Engine("no process to watch".into()));
        }
        Ok(ProcessWatch(pid))
    }

    /// Only Linux is checked; this crate's other hosts come with the Mac
    /// engine later.
    pub fn exited(&self) -> bool {
        !Path::new(&format!("/proc/{}", self.0)).exists()
    }
}

/// The host's own IPv4 networks. Only loopback is known here; the guest
/// network refuses private ranges anyway, and the Linux and Mac hosts come
/// with their engines later.
pub fn host_ipv4_networks() -> Vec<(std::net::Ipv4Addr, u8)> {
    vec![(std::net::Ipv4Addr::LOCALHOST, 8)]
}
