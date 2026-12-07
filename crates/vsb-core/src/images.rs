//! What is written down on disk about images and about sandboxes that keep
//! their data.

use crate::spec::GuestOs;
use crate::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;

const SANDBOX_FILE: &str = "sandbox.json";

/// What is kept beside the disk of a sandbox that keeps its data.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SandboxInfo {
    /// The system on the disk. The disk only works with that system's image.
    pub os: GuestOs,
}

/// Reads `sandbox.json` from the folder of a kept sandbox. `None` when the
/// folder has none.
pub fn load_sandbox_info(dir: &Path) -> Result<Option<SandboxInfo>> {
    read_json(&dir.join(SANDBOX_FILE))
}

pub fn save_sandbox_info(dir: &Path, info: &SandboxInfo) -> Result<()> {
    write_json(&dir.join(SANDBOX_FILE), info)
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let context = || format!("reading {}", file_name(path));
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(context(), e)),
    };
    let parsed = serde_json::from_str(&text);
    parsed
        .map(Some)
        .map_err(|e| Error::io(context(), io::Error::new(io::ErrorKind::InvalidData, e)))
}

/// Writes the whole file under another name and then renames it, so a crash
/// never leaves half a file under the real name.
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let context = || format!("writing {}", file_name(path));
    let mut text = serde_json::to_string(value).expect("stored types hold plain data");
    text.push('\n');
    let partial = path.with_extension("json.partial");
    let written = fs::write(&partial, text).and_then(|()| fs::rename(&partial, path));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map_err(|e| Error::io(context(), e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::GuestOs;
    use std::fs;

    #[test]
    fn sandbox_info_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_sandbox_info(dir.path()).unwrap(), None);
        let info = SandboxInfo {
            os: GuestOs::Ubuntu,
        };
        save_sandbox_info(dir.path(), &info).unwrap();
        assert_eq!(load_sandbox_info(dir.path()).unwrap(), Some(info));
        let text = fs::read_to_string(dir.path().join("sandbox.json")).unwrap();
        assert_eq!(text.trim(), r#"{"os":"ubuntu"}"#);
        let left: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file stays behind");
    }

    #[test]
    fn saving_again_replaces_the_file() {
        let dir = tempfile::tempdir().unwrap();
        save_sandbox_info(
            dir.path(),
            &SandboxInfo {
                os: GuestOs::Ubuntu,
            },
        )
        .unwrap();
        save_sandbox_info(
            dir.path(),
            &SandboxInfo {
                os: GuestOs::Android,
            },
        )
        .unwrap();
        let info = load_sandbox_info(dir.path()).unwrap().unwrap();
        assert_eq!(info.os, GuestOs::Android);
    }

    #[test]
    fn damaged_sandbox_info_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("sandbox.json"), "{").unwrap();
        assert!(load_sandbox_info(dir.path()).is_err());
    }
}
