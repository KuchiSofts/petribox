//! Where petribox keeps its data on the host.

use crate::spec::GuestOs;
use crate::{Error, Result};
use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf};

const APP_FOLDER: &str = "petribox";
/// The environment variable that moves all data to another folder.
const HOME_VARIABLE: &str = "PETRIBOX_HOME";

/// The data folder and the fixed layout under it.
#[derive(Clone, Debug)]
pub struct DataPaths {
    pub root: PathBuf,
}

impl DataPaths {
    /// `PETRIBOX_HOME` when it is set, otherwise a `petribox` folder in the
    /// user's local application data. `env` reads one environment variable.
    pub fn resolve(env: &dyn Fn(&str) -> Option<String>) -> Result<DataPaths> {
        let set = |key: &str| env(key).filter(|value| !value.trim().is_empty());
        let root = match set(HOME_VARIABLE) {
            Some(home) => PathBuf::from(home),
            None => default_root(&set).ok_or_else(|| {
                Error::config(
                    HOME_VARIABLE,
                    "no data folder was found; set PETRIBOX_HOME to a folder",
                )
            })?,
        };
        let root =
            std::path::absolute(&root).map_err(|e| Error::io("resolving the data folder", e))?;
        if !crate::os::fits_code_page(&root) {
            return Err(Error::config(
                HOME_VARIABLE,
                "the data folder's path has letters QEMU cannot open on this PC; \
                 set PETRIBOX_HOME to a folder whose path uses plain letters, such as C:\\petribox",
            ));
        }
        Ok(DataPaths { root })
    }

    /// Makes the data folder, with access for the current user only, when
    /// it is not there yet. The folders above it are made as usual. A data
    /// folder that is already there is left as it is.
    pub fn create_root(&self) -> Result<()> {
        const CONTEXT: &str = "creating the data folder";
        if let Some(parent) = self.root.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(CONTEXT, e))?;
        }
        match crate::os::create_private_dir(&self.root) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(Error::io(CONTEXT, e)),
            _ => Ok(()),
        }
    }

    /// Engines that `petri setup` installed.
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

    /// The logs of recent slow or failed starts, one folder per sandbox id.
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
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

/// The current user's home folder, as the environment gives it.
pub fn home_dir() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// A home folder shorter than this is a root or close to one. Replacing it
/// would garble ordinary text.
const MIN_HOME_CHARS: usize = 4;

/// Free text, such as an error from the engine, with every mention of the
/// home folder written as `~`. On Windows the match ignores letter case and
/// the direction of the slashes.
pub fn redact_text(text: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let home: Vec<char> = home
        .trim_end_matches(std::path::is_separator)
        .chars()
        .collect();
    if home.len() < MIN_HOME_CHARS {
        return text.to_string();
    }
    let same = |a: char, b: char| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(&b) || (std::path::is_separator(a) && std::path::is_separator(b))
        } else {
            a == b
        }
    };
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let rest = &chars[at..];
        if rest.len() >= home.len() && home.iter().zip(rest).all(|(h, c)| same(*h, *c)) {
            out.push('~');
            at += home.len();
        } else {
            out.push(chars[at]);
            at += 1;
        }
    }
    out
}

/// A name Windows treats as a device in any folder, such as `con`, `NUL`
/// or `com1.txt`: the part before the first dot, without trailing spaces,
/// in any case.
pub fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let stem = stem.to_ascii_lowercase();
    match stem.as_str() {
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" => true,
        _ => match (stem.get(..3), stem.get(3..)) {
            (Some("com" | "lpt"), Some(n)) => {
                matches!(
                    n,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            }
            _ => false,
        },
    }
}

/// Whether Windows can hold a file or folder by this exact name: no device
/// name, no `<>:"/\|?*` or control characters, no trailing dot or space.
pub fn fits_windows(name: &str) -> bool {
    !name.is_empty()
        && !is_device_name(name)
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
}

/// `redact_text` with this user's home folder. Everything that is logged or
/// sent to another process goes through this.
pub fn scrub(text: &str) -> String {
    match home_dir() {
        Some(home) => redact_text(text, &home),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    /// Other accounts on the PC must not be able to swap QEMU, an image or
    /// a kept disk, also when `PETRIBOX_HOME` is on a drive where every account
    /// may write.
    #[test]
    fn the_data_folder_is_made_private_when_it_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().join("a").join("data"),
        };
        paths.create_root().unwrap();
        assert!(paths.root.is_dir());
        #[cfg(windows)]
        assert_eq!(crate::os::access_entries(&paths.root).len(), 1);
        paths.create_root().unwrap();
    }

    #[test]
    fn a_data_folder_that_is_there_is_left_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().to_path_buf(),
        };
        std::fs::write(dir.path().join("keep"), "x").unwrap();
        paths.create_root().unwrap();
        assert!(dir.path().join("keep").is_file());
    }

    use super::*;
    use crate::Error;
    use crate::spec::GuestOs;
    use std::path::{Path, PathBuf};

    #[test]
    fn petribox_home_wins() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap().to_string();
        let p = DataPaths::resolve(&|k| match k {
            "PETRIBOX_HOME" => Some(home.clone()),
            _ => Some("X:/elsewhere".to_string()),
        })
        .unwrap();
        assert_eq!(p.root, dir.path());
    }

    #[test]
    fn relative_petribox_home_becomes_absolute() {
        let p =
            DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| "data".to_string())).unwrap();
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
            "PETRIBOX_HOME" => Some(String::new()), // an empty value counts as not set
            "LOCALAPPDATA" => Some(r"X:\local".to_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(p.root, PathBuf::from(r"X:\local\petribox"));
    }

    /// QEMU on Windows opens files through the PC's code page, and a folder
    /// name with letters outside it makes QEMU fail with "Invalid argument".
    /// Such a data folder is refused before anything is made in it.
    #[test]
    #[cfg(windows)]
    fn a_data_folder_the_engine_cannot_open_is_refused() {
        if crate::os::ansi_code_page() == 65001 {
            return; // with UTF-8 for programs, every name fits
        }
        // No Windows code page has both Hebrew and Cyrillic letters.
        let home = "C:\\petri \u{5d0}\u{436}";
        let env = |key: &str| (key == "PETRIBOX_HOME").then(|| home.to_string());
        let err = DataPaths::resolve(&env).unwrap_err();
        assert!(
            matches!(&err, Error::Config { field, .. } if field == "PETRIBOX_HOME"),
            "{err}"
        );
    }

    #[test]
    fn a_plain_data_folder_name_is_accepted() {
        let home = if cfg!(windows) {
            "C:\\petri data, 1"
        } else {
            "/petri data, 1"
        };
        let env = |key: &str| (key == "PETRIBOX_HOME").then(|| home.to_string());
        assert!(DataPaths::resolve(&env).is_ok());
    }

    #[test]
    fn no_data_folder_is_a_config_error() {
        let err = DataPaths::resolve(&|_| None).unwrap_err();
        assert!(
            matches!(&err, Error::Config { field, .. } if field == "PETRIBOX_HOME"),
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

    /// A home folder in this system's style, built from parts.
    fn a_home() -> PathBuf {
        let sep = std::path::MAIN_SEPARATOR;
        let text = if cfg!(windows) {
            format!("C:{sep}Users{sep}tester")
        } else {
            "/home/tester".to_string()
        };
        PathBuf::from(text)
    }

    #[test]
    fn text_is_scrubbed_of_the_home_folder() {
        let (home, sep) = (a_home(), std::path::MAIN_SEPARATOR);
        let shown = home.display();
        let text = format!("could not open '{shown}{sep}a{sep}b.png': denied");
        assert_eq!(
            redact_text(&text, &home),
            format!("could not open '~{sep}a{sep}b.png': denied")
        );
        assert_eq!(
            redact_text(&format!("{shown} and {shown}"), &home),
            "~ and ~"
        );
        assert_eq!(redact_text("nothing to hide", &home), "nothing to hide");
        assert_eq!(redact_text("", &home), "");
    }

    #[test]
    fn a_home_that_is_empty_or_a_root_changes_nothing() {
        let drive_root = format!("C:{}", '\u{5c}');
        for home in ["", "/", "/a", drive_root.as_str()] {
            let text = "see /a/b and C:/x";
            assert_eq!(redact_text(text, Path::new(home)), text, "{home}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn text_scrubbing_ignores_case_and_slash_direction() {
        assert_eq!(
            redact_text("at c:/users/TESTER/x.png", &a_home()),
            "at ~/x.png"
        );
    }

    #[test]
    fn the_home_folder_comes_from_the_environment() {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let expected = std::env::var_os(variable)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        assert_eq!(home_dir(), expected);
    }
}
