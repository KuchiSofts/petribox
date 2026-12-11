//! What this PC needs before a sandbox can start: QEMU, and the Windows
//! Hypervisor Platform. `petri setup` and the Petribox app both use these, so
//! the two always agree.

use crate::args::Tuning;
use crate::locate::{self, QemuInstall, Whpx};
use crate::vm::QemuEngine;
use petribox_core::paths::DataPaths;
use petribox_core::{Error, Result, os};

/// The Windows feature QEMU's hypervisor accelerator needs.
pub const WHPX_FEATURE: &str = "HypervisorPlatform";
/// The size of the pinned QEMU installer, for the question before it is
/// downloaded.
pub const QEMU_DOWNLOAD_MB: u64 = 197;
/// Approximate space QEMU takes on disk once extracted and installed.
pub const QEMU_INSTALLED_MB: u64 = 1207;

/// QEMU and the hypervisor, as found on this PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostCheck {
    pub qemu: Option<QemuInstall>,
    /// `None` when there is no QEMU to ask.
    pub whpx: Option<Whpx>,
}

impl HostCheck {
    pub fn ready(&self) -> bool {
        self.qemu.is_some() && self.whpx == Some(Whpx::Ok)
    }
}

/// The QEMU this PC has, or `None` when there is none.
pub fn find_qemu(paths: &DataPaths) -> Result<Option<QemuInstall>> {
    match locate::find(paths) {
        Ok(found) => Ok(Some(found)),
        Err(Error::MissingEngine) => Ok(None),
        Err(other) => Err(other),
    }
}

/// Looks for QEMU and, when it is there, whether its accelerator works.
/// Starts QEMU for a moment, so it is not for a drawing thread.
pub fn check(paths: &DataPaths) -> Result<HostCheck> {
    let qemu = find_qemu(paths)?;
    let whpx = qemu.as_ref().map(locate::check_whpx);
    Ok(HostCheck { qemu, whpx })
}

/// Turns the Windows Hypervisor Platform on. Windows asks the user for
/// permission, and it takes effect after a restart.
pub fn turn_on_whpx() -> Result<()> {
    os::enable_windows_feature(WHPX_FEATURE)
}

/// The engine settings this project measured, unless the environment
/// replaces the accelerator (`PETRIBOX_ACCEL`) or the CPU model the guest's CPU
/// is built from (`PETRIBOX_CPU_BASE`). `PETRIBOX_ACCEL=tcg` with `PETRIBOX_CPU_BASE=max`
/// runs without the Windows hypervisor, slowly. The tests use that.
pub fn tuning(env: &dyn Fn(&str) -> Option<String>) -> Tuning {
    let set = |key: &str| env(key).filter(|value| !value.is_empty());
    let mut tuning = Tuning::default();
    if let Some(accel) = set("PETRIBOX_ACCEL") {
        tuning.accel = accel;
    }
    if let Some(cpu_base) = set("PETRIBOX_CPU_BASE") {
        tuning.cpu_base = cpu_base;
    }
    tuning
}

/// The engine on this PC, or `MissingEngine`.
pub fn engine(paths: &DataPaths, env: &dyn Fn(&str) -> Option<String>) -> Result<QemuEngine> {
    Ok(QemuEngine {
        install: locate::find(paths)?,
        tuning: tuning(env),
        paths: paths.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_is_the_measured_default() {
        let t = tuning(&|_| None);
        let d = Tuning::default();
        assert_eq!(
            (t.accel, t.cpu_base, t.firmware, t.display_device),
            (d.accel, d.cpu_base, d.firmware, d.display_device)
        );
    }

    #[test]
    fn two_variables_replace_the_accelerator_and_the_cpu_model() {
        let env = |key: &str| match key {
            "PETRIBOX_ACCEL" => Some("tcg".to_string()),
            "PETRIBOX_CPU_BASE" => Some("max".to_string()),
            _ => None,
        };
        let t = tuning(&env);
        assert_eq!((t.accel.as_str(), t.cpu_base.as_str()), ("tcg", "max"));
        let empty = tuning(&|_| Some(String::new()));
        assert_eq!(empty.accel, Tuning::default().accel);
    }

    #[test]
    fn ready_needs_qemu_and_a_working_hypervisor() {
        let q = QemuInstall {
            dir: "Q".into(),
            version: (11, 1, 0),
        };
        let with = |qemu: Option<QemuInstall>, whpx| HostCheck { qemu, whpx }.ready();
        assert!(with(Some(q.clone()), Some(Whpx::Ok)));
        assert!(!with(Some(q), Some(Whpx::FeatureOff)));
        assert!(!with(None, None));
    }

    #[test]
    fn the_installer_size_matches_the_question_petri_asks() {
        assert_eq!(QEMU_DOWNLOAD_MB, 197);
        assert_eq!(QEMU_INSTALLED_MB, 1207);
        assert!(locate::pin::URL.ends_with(".exe"));
    }
}
