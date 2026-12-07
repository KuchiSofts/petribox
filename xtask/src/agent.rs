//! `cargo xtask agent`: builds the static Linux guest agent.
use std::path::{Path, PathBuf};
use std::process::Command;

pub const TARGET: &str = "x86_64-unknown-linux-musl";

pub fn build(root: &Path) -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root)
        .args([
            "build",
            "--release",
            "-p",
            "petribox-agent",
            "--target",
            TARGET,
        ])
        .status()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed ({status})"));
    }
    let binary = root
        .join("target")
        .join(TARGET)
        .join("release")
        .join("petribox-agent");
    let head = std::fs::read(&binary).map_err(|e| format!("{}: {e}", binary.display()))?;
    if !head.starts_with(b"\x7fELF") {
        return Err(format!("{} is not a Linux program", binary.display()));
    }
    Ok(binary)
}
