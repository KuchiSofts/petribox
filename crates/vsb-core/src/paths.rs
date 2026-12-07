//! Where vmsandbox keeps its data on the host.

use crate::spec::GuestOs;
use crate::{Error, Result};
use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf};

const APP_FOLDER: &str = "vmsandbox";
/// The environment variable that moves all data to another folder.
const HOME_VARIABLE: &str = "VSB_HOME";

/// The data folder and the fixed layout under it.
#[derive(Clone, Debug)]
pub struct DataPaths {
    pub root: PathBuf,
}

impl DataPaths {
    /// `VSB_HOME` when it is set, otherwise a `vmsandbox` folder in the
    /// user's local application data. `env` reads one environment variable.
    pub fn resolve(env: &dyn Fn(&str) -> Option<String>) -> Result<DataPaths> {
        let set = |key: &str| env(key).filter(|value| !value.trim().is_empty());
        let root = match set(HOME_VARIABLE) {
            Some(home) => PathBuf::from(home),
            None => default_root(&set).ok_or_else(|| {
                Error::config(
                    HOME_VARIABLE,
                    "no data folder was found; set VSB_HOME to a folder",
                )
            })?,
        };
        let root =
            std::path::absolute(&root).map_err(|e| Error::io("resolving the data folder", e))?;
        Ok(DataPaths { root })
    }

    /// Engines that `vsb setup` installed.
    pub fn engines(&self) -> PathBuf {
        self.root.join("engines")
    }

    pub fn images(&self) -> PathBuf {
        self.root.join("images")
    }

    pub fn image_dir(&self, os: GuestOs) -> PathBuf {
        self.images().join(os.as_str())
    }

    /// The read-only disk every sandbox of `os` starts from.
    pub fn golden_disk(&self, os: GuestOs) -> PathBuf {
        self.image_dir(os).join("disk.qcow2")
    }

    /// Disks of the sandboxes that keep their data.
    pub fn sandboxes(&self) -> PathBuf {
        self.root.join("sandboxes")
    }

    pub fn sandbox_dir(&self, name: &str) -> PathBuf {
        self.sandboxes().join(name)
    }

    /// One folder per running sandbox.
    pub fn run(&self) -> PathBuf {
        self.root.join("run")
    }
}

#[cfg(windows)]
fn default_root(set: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    Some(PathBuf::from(set("LOCALAPPDATA")?).join(APP_FOLDER))
}

#[cfg(not(windows))]
fn default_root(set: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let base = match set("XDG_DATA_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(set("HOME")?).join(".local").join("share"),
    };
    Some(base.join(APP_FOLDER))
}

/// Windows file names ignore letter case, so a path and the home folder can
/// name the same place with different capitals.
fn same_component(a: Component, b: Component) -> bool {
    if cfg!(windows) {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    } else {
        a == b
    }
}

/// The path as text, with the user's home folder written as `~`. Output and
/// logs use this so they never carry the account name.
pub fn redact_home(path: &Path, home: &Path) -> String {
    let unchanged = || path.display().to_string();
    if home.as_os_str().is_empty() {
        return unchanged();
    }
    let mut rest = path.components();
    for expected in home.components() {
        match rest.next() {
            Some(found) if same_component(found, expected) => {}
            _ => return unchanged(),
        }
    }
    let rest = rest.as_path();
    if rest.as_os_str().is_empty() {
        "~".to_string()
    } else {
        format!("~{MAIN_SEPARATOR}{}", rest.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::spec::GuestOs;
    use std::path::{Path, PathBuf};

    #[test]
    fn vsb_home_wins() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap().to_string();
        let p = DataPaths::resolve(&|k| match k {
            "VSB_HOME" => Some(home.clone()),
            _ => Some("X:/elsewhere".to_string()),
        })
        .unwrap();
        assert_eq!(p.root, dir.path());
    }

    #[test]
    fn relative_vsb_home_becomes_absolute() {
        let p = DataPaths::resolve(&|k| (k == "VSB_HOME").then(|| "data".to_string())).unwrap();
        assert!(
            p.root.is_absolute() && p.root.ends_with("data"),
            "{:?}",
            p.root
        );
    }

    #[cfg(windows)]
    #[test]
    fn default_is_under_local_app_data() {
        let p = DataPaths::resolve(&|k| match k {
            "VSB_HOME" => Some(String::new()), // an empty value counts as not set
            "LOCALAPPDATA" => Some(r"X:\local".to_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(p.root, PathBuf::from(r"X:\local\vmsandbox"));
    }

    #[test]
    fn no_data_folder_is_a_config_error() {
        let err = DataPaths::resolve(&|_| None).unwrap_err();
        assert!(
            matches!(&err, Error::Config { field, .. } if field == "VSB_HOME"),
            "{err}"
        );
    }

    #[test]
    fn layout_under_the_root() {
        let p = DataPaths {
            root: PathBuf::from("R"),
        };
        assert_eq!(p.engines(), Path::new("R/engines"));
        assert_eq!(p.images(), Path::new("R/images"));
        assert_eq!(p.image_dir(GuestOs::Ubuntu), Path::new("R/images/ubuntu"));
        assert_eq!(
            p.golden_disk(GuestOs::Ubuntu),
            Path::new("R/images/ubuntu/disk.qcow2")
        );
        assert_eq!(p.sandboxes(), Path::new("R/sandboxes"));
        assert_eq!(p.sandbox_dir("box-1"), Path::new("R/sandboxes/box-1"));
        assert_eq!(p.run(), Path::new("R/run"));
    }

    #[test]
    fn home_is_redacted() {
        let home = Path::new("H:/people/me");
        assert_eq!(
            redact_home(&home.join("a"), home),
            format!("~{}a", std::path::MAIN_SEPARATOR)
        );
        assert_eq!(redact_home(home, home), "~");
        assert_eq!(redact_home(Path::new("Z:/else"), home), "Z:/else");
    }

    #[cfg(windows)]
    #[test]
    fn redaction_ignores_letter_case() {
        let home = Path::new("H:/people/me");
        assert_eq!(redact_home(Path::new(r"h:\PEOPLE\Me\a"), home), r"~\a");
        // A longer name that only starts the same way is a different folder.
        assert_eq!(
            redact_home(Path::new(r"H:\people\me2\a"), home),
            r"H:\people\me2\a"
        );
    }
}
