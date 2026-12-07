//! The host layer for systems other than Windows. No engine runs on them
//! yet, so this holds only what keeps the core compiling there.

use crate::{Error, Result};
use std::os::unix::fs::PermissionsExt;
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

pub fn spawn_detached(_cmd: &mut Command) -> Result<Child> {
    Err(unsupported())
}

/// Puts the child in its own process group, so Ctrl+C in this terminal does not reach it.
pub fn own_process_group(cmd: &mut Command) {
    cmd.process_group(0);
}

/// Leaves the current user as the only account with access to `dir`.
pub fn restrict_to_current_user(dir: &Path) -> Result<()> {
    const OWNER_ONLY: u32 = 0o700;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(OWNER_ONLY))
        .map_err(|e| Error::io("setting folder permissions", e))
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

pub fn enable_windows_feature(_name: &str) -> Result<()> {
    Err(unsupported())
}
