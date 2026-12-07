//! One module per `petri` command, and what the commands share.

pub mod copy;
pub mod image;
pub mod list;
pub mod reset;
pub mod run;
pub mod screenshot;
pub mod setup;
pub mod stop;
pub mod supervise;

use petribox_core::paths::DataPaths;
use petribox_core::rundir::list_ids;
use petribox_core::{Error, Result};
use petribox_engine_qemu::QemuEngine;
use petribox_engine_qemu::args::Tuning;
use petribox_engine_qemu::locate;
use std::path::PathBuf;
use std::time::Duration;

/// How long a command waits for a running sandbox to answer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

pub fn data_paths() -> Result<DataPaths> {
    DataPaths::resolve(&env)
}

/// The engine settings this project measured, unless the environment
/// replaces the accelerator (`PETRIBOX_ACCEL`) or the CPU model the guest's CPU
/// is built from (`PETRIBOX_CPU_BASE`). `PETRIBOX_ACCEL=tcg` with `PETRIBOX_CPU_BASE=max`
/// runs without the Windows hypervisor, slowly. The tests use that.
fn tuning(env: &dyn Fn(&str) -> Option<String>) -> Tuning {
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
pub fn engine(paths: &DataPaths) -> Result<QemuEngine> {
    Ok(QemuEngine {
        install: locate::find(paths)?,
        tuning: tuning(&env),
        paths: paths.clone(),
    })
}

/// The run folder of the running sandbox `id`. Only an id that `petri list`
/// could show has one, so nothing typed as an id is ever used as a path.
pub fn run_dir_of(paths: &DataPaths, id: &str) -> Result<PathBuf> {
    if list_ids(paths)?.iter().any(|known| known == id) {
        Ok(paths.run().join(id))
    } else {
        Err(Error::NoSuchSandbox(id.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_core::Error;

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
    fn only_a_listed_sandbox_has_a_run_folder() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        std::fs::create_dir_all(paths.run().join("3fa9c2d1")).unwrap();
        assert_eq!(
            run_dir_of(&paths, "3fa9c2d1").unwrap(),
            paths.run().join("3fa9c2d1")
        );
        for id in ["nope1234", "..", "", "3FA9C2D1", "3fa9c2d1/.."] {
            assert!(
                matches!(run_dir_of(&paths, id), Err(Error::NoSuchSandbox(said)) if said == id),
                "{id}"
            );
        }
    }
}
