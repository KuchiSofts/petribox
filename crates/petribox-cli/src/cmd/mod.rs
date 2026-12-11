//! One module per `petri` command, and what the commands share.

pub mod copy;
pub mod copy_out;
pub mod exec;
pub mod image;
pub mod list;
pub mod reset;
pub mod run;
pub mod screenshot;
pub mod setup;
pub mod stop;
pub mod supervise;
pub mod watch;

use petribox_core::config::check_sandbox_name;
use petribox_core::paths::DataPaths;
use petribox_core::rundir::list_ids;
use petribox_core::{Error, Result};
use petribox_engine_qemu::QemuEngine;
use petribox_engine_qemu::host_check;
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

/// The engine on this PC, or `MissingEngine`.
pub fn engine(paths: &DataPaths) -> Result<QemuEngine> {
    host_check::engine(paths, &env)
}

/// The run folder of the running sandbox `id`. Only an id that `petri list`
/// could show has one, so nothing typed as an id is ever used as a path.
pub fn run_dir_of(paths: &DataPaths, id: &str) -> Result<PathBuf> {
    if list_ids(paths)?.iter().any(|known| known == id) {
        return Ok(paths.run().join(id));
    }
    if check_sandbox_name(id).is_ok() && paths.sandbox_dir(id).is_dir() {
        return Err(Error::Remote {
            code: "no_such_sandbox",
            message: format!(
                "no running sandbox with id {id}. '{id}' is a saved sandbox: run `petri list` to find its running id, or `petri reset {id}` to delete it."
            ),
        });
    }
    Err(Error::NoSuchSandbox(id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_core::Error;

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

    #[test]
    fn a_saved_sandbox_name_gets_a_helpful_next_step() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        std::fs::create_dir_all(paths.sandbox_dir("my-box")).unwrap();
        let err = run_dir_of(&paths, "my-box").unwrap_err();
        assert_eq!(err.code(), "no_such_sandbox");
        let text = err.to_string();
        assert!(text.contains("saved sandbox"), "{text}");
        assert!(text.contains("petri list"), "{text}");
        assert!(text.contains("petri reset my-box"), "{text}");
    }
}
