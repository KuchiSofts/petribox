//! `cargo xtask agent`: builds the guest agents, one static program for
//! Linux guests and one `.exe` for Windows guests.
use std::path::{Path, PathBuf};
use std::process::Command;

struct Agent {
    target: &'static str,
    file: &'static str,
    /// The first bytes every program of this kind starts with.
    magic: &'static [u8],
    kind: &'static str,
    /// Extra settings for this target only.
    env: &'static [(&'static str, &'static str)],
}

const AGENTS: [Agent; 2] = [
    Agent {
        target: "x86_64-unknown-linux-musl",
        file: "petribox-agent",
        magic: b"\x7fELF",
        kind: "Linux",
        env: &[],
    },
    Agent {
        target: "x86_64-pc-windows-msvc",
        file: "petribox-agent.exe",
        magic: b"MZ",
        kind: "Windows",
        // The C runtime goes into the .exe, so a fresh Windows runs it
        // without a runtime installed.
        env: &[(
            "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS",
            "-C target-feature=+crt-static",
        )],
    },
];

pub fn build(root: &Path) -> Result<Vec<PathBuf>, String> {
    AGENTS.iter().map(|agent| build_one(root, agent)).collect()
}

fn build_one(root: &Path, agent: &Agent) -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root)
        .envs(agent.env.iter().copied())
        .args([
            "build",
            "--release",
            "-p",
            "petribox-agent",
            "--target",
            agent.target,
        ])
        .status()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err(format!(
            "cargo build for {} failed ({status})",
            agent.target
        ));
    }
    let binary = root
        .join("target")
        .join(agent.target)
        .join("release")
        .join(agent.file);
    let head = std::fs::read(&binary).map_err(|e| format!("{}: {e}", binary.display()))?;
    if !head.starts_with(agent.magic) {
        return Err(format!(
            "{} is not a {} program",
            binary.display(),
            agent.kind
        ));
    }
    Ok(binary)
}
