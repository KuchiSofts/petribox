//! The app's settings, in `settings.toml` in the data folder. A file that
//! cannot be read is kept aside as `settings.toml.bad` and the defaults are
//! used, so a broken file never stops the app.

use petribox_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

pub const FILE: &str = "settings.toml";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follows Windows' light or dark setting.
    #[default]
    System,
    Light,
    Dark,
}

/// What was chosen last time for one system.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct RunChoice {
    pub cpus: Option<u32>,
    /// For example "4G".
    pub memory: Option<String>,
    /// For example "1920x1080".
    pub display: Option<String>,
    /// Custom CPU brand string, up to 47 ASCII chars.
    pub cpu_name: Option<String>,
    /// internet, none or host.
    pub network: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub default_system: Option<String>,
    pub last_system: Option<String>,
    pub per_system: BTreeMap<String, RunChoice>,
    pub theme: Theme,
    pub open_last_right_away: bool,
    pub check_updates: bool,
    /// Seconds since 1970 of the last check for a new version.
    pub last_update_check: Option<u64>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            default_system: None,
            last_system: None,
            per_system: BTreeMap::new(),
            theme: Theme::System,
            open_last_right_away: false,
            check_updates: true,
            last_update_check: None,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        let Ok(text) = fs::read_to_string(path) else {
            return Settings::default();
        };
        match toml::from_str(&text) {
            Ok(settings) => settings,
            Err(_) => {
                // Kept for the user to look at; the next save writes a good file.
                let _ = fs::rename(path, path.with_extension("toml.bad"));
                Settings::default()
            }
        }
    }

    /// Writes a temporary file and renames it over the old one, so a crash
    /// never leaves half a file.
    pub fn save(&self, path: &Path) -> Result<()> {
        const CONTEXT: &str = "saving the settings";
        let text = toml::to_string(self).map_err(|e| Error::io(CONTEXT, io::Error::other(e)))?;
        let temporary = path.with_extension("toml.new");
        fs::write(&temporary, text).map_err(|e| Error::io(CONTEXT, e))?;
        fs::rename(&temporary, path).map_err(|e| {
            let _ = fs::remove_file(&temporary);
            Error::io(CONTEXT, e)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_settings_give_the_defaults() {
        let d = tempfile::tempdir().unwrap();
        let s = Settings::load(&d.path().join(FILE));
        assert_eq!(s, Settings::default());
        assert!(s.check_updates && !s.open_last_right_away);
        assert_eq!(s.theme, Theme::System);
    }

    #[test]
    fn a_broken_file_is_kept_as_bad_and_defaults_are_used() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(FILE);
        fs::write(&path, "theme = [this is not toml").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        assert!(!path.exists());
        let bad = d.path().join("settings.toml.bad");
        assert_eq!(
            fs::read_to_string(bad).unwrap(),
            "theme = [this is not toml"
        );
    }

    #[test]
    fn settings_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(FILE);
        let mut s = Settings {
            default_system: Some("custom".into()),
            last_system: Some("ubuntu".into()),
            theme: Theme::Dark,
            open_last_right_away: true,
            check_updates: false,
            last_update_check: Some(1_797_000_000),
            ..Settings::default()
        };
        s.per_system.insert(
            "ubuntu".into(),
            RunChoice {
                cpus: Some(4),
                memory: Some("4G".into()),
                display: Some("1280x720".into()),
                cpu_name: Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into()),
                network: Some("none".into()),
            },
        );
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        let names: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, [FILE], "no temporary file is left");
    }

    #[test]
    fn unknown_keys_from_a_newer_version_are_ignored() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(FILE);
        fs::write(
            &path,
            "theme = \"light\"\nsomething_new = 3\n[per_system.ubuntu]\ncpus = 2\nfuture = true\n",
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.per_system["ubuntu"].cpus, Some(2));
        assert!(path.exists(), "a newer file is not treated as broken");
    }

    #[test]
    fn default_system_is_read_by_core() {
        let d = tempfile::tempdir().unwrap();
        let paths = petribox_core::paths::DataPaths {
            root: d.path().to_path_buf(),
        };
        let s = Settings {
            default_system: Some("custom".into()),
            ..Settings::default()
        };
        s.save(&d.path().join(FILE)).unwrap();
        assert_eq!(
            petribox_core::config::default_system(&paths),
            petribox_core::spec::GuestOs::Custom
        );
    }
}
