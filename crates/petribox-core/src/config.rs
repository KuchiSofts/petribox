//! Turns a sandbox config file and command-line flags into a `VmSpec`.

use crate::paths::DataPaths;
use crate::spec::{GuestOs, Hardware, NetworkMode, VmSpec};
use crate::{Error, Result};
use serde::Deserialize;

const DEFAULT_CPUS: u32 = 4;
const DEFAULT_MEMORY_MIB: u64 = 4096;
const DEFAULT_DISPLAY: (u32, u32) = (1920, 1080);
const MIN_MEMORY_MIB: u64 = 512;
const MIN_DISPLAY: (u32, u32) = (640, 480);
const MAX_DISPLAY: (u32, u32) = (7680, 4320);
/// The CPUID brand string holds 48 bytes including its terminator.
/// The longest CPU name a processor reports: 48 bytes with its end mark.
pub const MAX_CPU_NAME: usize = 47;
const MAX_SANDBOX_NAME: usize = 32;

/// Values given on the command line. They win over the config file.
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub cpus: Option<u32>,
    pub memory: Option<String>,
    pub cpu_name: Option<String>,
    pub display: Option<String>,
    pub no_net: bool,
    /// The network mode, which `no_net` overrides.
    pub net: Option<NetworkMode>,
    pub headless: bool,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    os: String,
    #[serde(default)]
    persist: bool,
    name: Option<String>,
    #[serde(default)]
    hardware: FileHardware,
    #[serde(default)]
    network: FileNetwork,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileHardware {
    cpus: Option<u32>,
    memory: Option<String>,
    cpu_name: Option<String>,
    display: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileNetwork {
    mode: Option<String>,
}

/// The settings file the app writes, in the data folder.
pub const SETTINGS_FILE: &str = "settings.toml";

/// The system `petri run` starts when none is named: `default_system` in
/// the app's settings, or Ubuntu when it is missing or not a system.
pub fn default_system(paths: &DataPaths) -> GuestOs {
    #[derive(Deserialize)]
    struct Settings {
        default_system: Option<String>,
    }
    std::fs::read_to_string(paths.root.join(SETTINGS_FILE))
        .ok()
        .and_then(|text| toml::from_str::<Settings>(&text).ok())
        .and_then(|settings| settings.default_system?.parse().ok())
        .unwrap_or(GuestOs::Ubuntu)
}

/// `target` is an OS name such as `ubuntu`, or the path of a `.toml` config file.
pub fn resolve(target: &str, overrides: &Overrides, host_cpus: u32) -> Result<VmSpec> {
    if target.to_ascii_lowercase().ends_with(".toml") {
        let text =
            std::fs::read_to_string(target).map_err(|e| Error::io("reading the config file", e))?;
        return resolve_str(&text, overrides, host_cpus);
    }
    build(
        FileConfig {
            os: target.to_string(),
            ..FileConfig::default()
        },
        overrides,
        host_cpus,
    )
}

pub fn resolve_str(toml_text: &str, overrides: &Overrides, host_cpus: u32) -> Result<VmSpec> {
    let file: FileConfig =
        toml::from_str(toml_text).map_err(|e| Error::config("file", e.message()))?;
    build(file, overrides, host_cpus)
}

fn build(file: FileConfig, overrides: &Overrides, host_cpus: u32) -> Result<VmSpec> {
    let os: GuestOs = file.os.parse().map_err(|()| {
        Error::config(
            "os",
            "expected ubuntu, windows11, windowsxp, android or custom",
        )
    })?;
    if !matches!(os, GuestOs::Ubuntu | GuestOs::Windows11 | GuestOs::Custom) {
        return Err(Error::UnsupportedOs(os));
    }

    let host_cpus = host_cpus.max(1);
    let cpus = overrides
        .cpus
        .or(file.hardware.cpus)
        .unwrap_or(DEFAULT_CPUS.min(host_cpus));
    if cpus == 0 || cpus > host_cpus {
        return Err(Error::config(
            "hardware.cpus",
            format!("must be between 1 and {host_cpus}"),
        ));
    }

    let memory_mib = match overrides.memory.as_ref().or(file.hardware.memory.as_ref()) {
        Some(text) => parse_memory(text)?,
        None => DEFAULT_MEMORY_MIB,
    };
    let display = match overrides
        .display
        .as_ref()
        .or(file.hardware.display.as_ref())
    {
        Some(text) => parse_display(text)?,
        None => DEFAULT_DISPLAY,
    };

    let cpu_name = overrides.cpu_name.clone().or(file.hardware.cpu_name);
    if let Some(name) = &cpu_name {
        let printable = name.bytes().all(|b| (0x20..=0x7e).contains(&b));
        if name.is_empty() || name.len() > MAX_CPU_NAME || !printable {
            return Err(Error::config(
                "hardware.cpu_name",
                format!("must be 1 to {MAX_CPU_NAME} plain ASCII characters"),
            ));
        }
    }

    let from_file = match file.network.mode.as_deref() {
        None => None,
        // Step 1 called the internet mode "nat".
        Some("nat") => Some(NetworkMode::Internet),
        Some(text) => Some(
            NetworkMode::ALL
                .into_iter()
                .find(|m| m.as_str() == text)
                .ok_or_else(|| Error::config("network.mode", "expected internet, none or host"))?,
        ),
    };
    let network = if overrides.no_net {
        NetworkMode::None
    } else {
        overrides.net.or(from_file).unwrap_or(NetworkMode::Internet)
    };

    let persist = if file.persist {
        let name = file
            .name
            .ok_or_else(|| Error::config("name", "a sandbox that keeps its data needs a name"))?;
        check_sandbox_name(&name)?;
        Some(name)
    } else {
        None
    };

    Ok(VmSpec {
        os,
        persist,
        hardware: Hardware {
            cpus,
            memory_mib,
            cpu_name,
            display,
        },
        network,
        headless: overrides.headless,
        owner_pid: None,
        selftest: None,
    })
}

/// Checks the name of a sandbox that keeps its data. The name becomes a
/// folder name, so nothing that could point outside the sandboxes folder is
/// allowed, and no name Windows reads as a device (`con`, `com1` ...).
pub fn check_sandbox_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= MAX_SANDBOX_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if valid && crate::paths::is_device_name(name) {
        return Err(Error::config(
            "name",
            format!("{name} is reserved by Windows (like con, nul, com1); pick another name"),
        ));
    }
    if valid {
        return Ok(());
    }
    Err(Error::config(
        "name",
        format!("use 1 to {MAX_SANDBOX_NAME} lowercase letters, digits or dashes"),
    ))
}

/// Reads sizes such as `512M` or `4G` and returns mebibytes.
pub fn parse_memory(s: &str) -> Result<u64> {
    let bad = || {
        Error::config(
            "hardware.memory",
            format!("write a size such as 2G or 512M, at least {MIN_MEMORY_MIB}M"),
        )
    };
    let (digits, factor) = match s.strip_suffix('G') {
        Some(d) => (d, 1024),
        None => (s.strip_suffix('M').ok_or_else(bad)?, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let mib = digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(bad)?;
    if mib < MIN_MEMORY_MIB {
        return Err(bad());
    }
    Ok(mib)
}

/// Reads a screen size such as `1920x1080`.
pub fn parse_display(s: &str) -> Result<(u32, u32)> {
    let bad = || {
        Error::config(
            "hardware.display",
            format!(
                "write a size such as 1920x1080, from {}x{} to {}x{}",
                MIN_DISPLAY.0, MIN_DISPLAY.1, MAX_DISPLAY.0, MAX_DISPLAY.1
            ),
        )
    };
    let (w, h) = s.split_once('x').ok_or_else(bad)?;
    let (w, h) = (
        w.parse::<u32>().map_err(|_| bad())?,
        h.parse::<u32>().map_err(|_| bad())?,
    );
    let fits = (MIN_DISPLAY.0..=MAX_DISPLAY.0).contains(&w)
        && (MIN_DISPLAY.1..=MAX_DISPLAY.1).contains(&h);
    if !fits {
        return Err(bad());
    }
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::spec::{GuestOs, NetworkMode};

    fn ov() -> Overrides {
        Overrides::default()
    }

    #[test]
    fn defaults_for_an_os_name() {
        let s = resolve("ubuntu", &ov(), 16).unwrap();
        assert_eq!(s.os, GuestOs::Ubuntu);
        assert_eq!(
            (s.hardware.cpus, s.hardware.memory_mib, s.hardware.display),
            (4, 4096, (1920, 1080))
        );
        assert_eq!(s.network, NetworkMode::Internet);
        assert!(s.persist.is_none() && !s.headless && s.hardware.cpu_name.is_none());
    }

    #[test]
    fn the_default_is_internet() {
        let s = resolve("ubuntu", &ov(), 16).unwrap();
        assert_eq!(s.network, NetworkMode::Internet);
        let s = resolve_str(
            "os = \"ubuntu\"
[network]
mode = \"internet\"",
            &ov(),
            16,
        )
        .unwrap();
        assert_eq!(s.network, NetworkMode::Internet);
    }

    #[test]
    fn step_one_nat_means_internet() {
        let s = resolve_str(
            "os = \"ubuntu\"
[network]
mode = \"nat\"",
            &ov(),
            16,
        )
        .unwrap();
        assert_eq!(s.network, NetworkMode::Internet);
        let old: crate::spec::VmSpec = serde_json::from_str(
            r#"{"os":"ubuntu","persist":null,"hardware":{"cpus":1,"memory_mib":512,"cpu_name":null,"display":[800,600]},"network":"nat","headless":true}"#,
        )
        .unwrap();
        assert_eq!(old.network, NetworkMode::Internet);
    }

    #[test]
    fn host_must_be_written_out() {
        let s = resolve_str(
            "os = \"ubuntu\"
[network]
mode = \"host\"",
            &ov(),
            16,
        )
        .unwrap();
        assert_eq!(s.network, NetworkMode::Host);
        let flag = Overrides {
            net: Some(NetworkMode::Host),
            ..ov()
        };
        assert_eq!(
            resolve("ubuntu", &flag, 16).unwrap().network,
            NetworkMode::Host
        );
        let off = Overrides {
            no_net: true,
            ..ov()
        };
        let s = resolve_str(
            "os = \"ubuntu\"
[network]
mode = \"host\"",
            &off,
            16,
        )
        .unwrap();
        assert_eq!(s.network, NetworkMode::None, "--no-net wins over the file");
    }

    #[test]
    fn default_cpus_capped_by_host() {
        assert_eq!(resolve("ubuntu", &ov(), 2).unwrap().hardware.cpus, 2);
    }

    #[test]
    fn flags_beat_the_file() {
        let file =
            "os = \"ubuntu\"\n[hardware]\ncpus = 2\nmemory = \"2G\"\n[network]\nmode = \"none\"";
        let s = resolve_str(
            file,
            &Overrides {
                cpus: Some(6),
                ..ov()
            },
            16,
        )
        .unwrap();
        assert_eq!(
            (s.hardware.cpus, s.hardware.memory_mib, s.network),
            (6, 2048, NetworkMode::None)
        );
    }

    #[test]
    fn switches_come_from_flags() {
        let flags = Overrides {
            no_net: true,
            headless: true,
            display: Some("1280x720".into()),
            ..ov()
        };
        let s = resolve("ubuntu", &flags, 16).unwrap();
        assert_eq!(
            (s.network, s.headless, s.hardware.display),
            (NetworkMode::None, true, (1280, 720))
        );
    }

    #[test]
    fn persist_needs_a_name() {
        let s = resolve_str(
            "os = \"ubuntu\"\npersist = true\nname = \"box-1\"",
            &ov(),
            16,
        )
        .unwrap();
        assert_eq!(s.persist.as_deref(), Some("box-1"));
    }

    #[test]
    fn bad_values_name_their_field() {
        for (toml, field) in [
            ("os = \"ubuntu\"\n[hardware]\ncpus = 0", "hardware.cpus"),
            ("os = \"ubuntu\"\n[hardware]\ncpus = 99", "hardware.cpus"),
            (
                "os = \"ubuntu\"\n[hardware]\nmemory = \"4 gigs\"",
                "hardware.memory",
            ),
            (
                "os = \"ubuntu\"\n[hardware]\nmemory = \"128M\"",
                "hardware.memory",
            ),
            (
                "os = \"ubuntu\"\n[hardware]\ndisplay = \"big\"",
                "hardware.display",
            ),
            (
                "os = \"ubuntu\"\n[hardware]\ndisplay = \"100x100\"",
                "hardware.display",
            ),
            (
                "os = \"ubuntu\"\n[network]\nmode = \"wifi\"",
                "network.mode",
            ),
            ("os = \"ubuntu\"\npersist = true", "name"),
            ("os = \"ubuntu\"\npersist = true\nname = \"My Box\"", "name"),
            ("os = \"beos\"", "os"),
        ] {
            let err = resolve_str(toml, &ov(), 16).unwrap_err();
            assert!(
                matches!(&err, Error::Config { field: f, .. } if f == field),
                "{toml}: {err}"
            );
        }
    }

    #[test]
    fn step_two_sections_are_unknown_fields() {
        let err = resolve_str("os = \"ubuntu\"\n[startup]\nrun = \"x\"", &ov(), 16).unwrap_err();
        assert!(err.to_string().contains("startup"), "{err}");
    }

    #[test]
    fn cpu_name_fits_the_brand_string() {
        let ok = Overrides {
            cpu_name: Some("x".repeat(47)),
            ..ov()
        };
        assert!(resolve("ubuntu", &ok, 16).is_ok());
        for bad in ["x".repeat(48), "caf\u{e9}".to_string(), String::new()] {
            let o = Overrides {
                cpu_name: Some(bad),
                ..ov()
            };
            assert!(matches!(
                resolve("ubuntu", &o, 16),
                Err(Error::Config { field, .. }) if field == "hardware.cpu_name"
            ));
        }
    }

    fn home_with(settings: Option<&str>) -> (tempfile::TempDir, DataPaths) {
        let d = tempfile::tempdir().unwrap();
        if let Some(text) = settings {
            std::fs::write(d.path().join("settings.toml"), text).unwrap();
        }
        let paths = DataPaths {
            root: d.path().to_path_buf(),
        };
        (d, paths)
    }

    #[test]
    fn the_default_system_is_ubuntu_without_a_setting() {
        let (_d, paths) = home_with(None);
        assert_eq!(default_system(&paths), GuestOs::Ubuntu);
        let (_d, paths) = home_with(Some("theme = \"dark\"\n"));
        assert_eq!(default_system(&paths), GuestOs::Ubuntu);
    }

    #[test]
    fn the_default_system_comes_from_settings() {
        let (_d, paths) = home_with(Some("default_system = \"custom\"\n"));
        assert_eq!(default_system(&paths), GuestOs::Custom);
    }

    #[test]
    fn an_unknown_default_falls_back_to_ubuntu() {
        for text in [
            "default_system = \"solaris\"",
            "default_system = 3",
            "not toml [",
        ] {
            let (_d, paths) = home_with(Some(text));
            assert_eq!(default_system(&paths), GuestOs::Ubuntu, "{text}");
        }
    }

    #[test]
    fn custom_resolves_with_the_usual_hardware() {
        let spec = resolve("custom", &ov(), 16).unwrap();
        assert_eq!(spec.os, GuestOs::Custom);
        assert_eq!(spec.hardware.cpus, 4);
    }

    #[test]
    fn windows11_resolves_with_the_usual_hardware() {
        let spec = resolve("windows11", &ov(), 16).unwrap();
        assert_eq!(spec.os, GuestOs::Windows11);
        assert_eq!(spec.hardware.cpus, 4);
        assert_eq!(spec.hardware.memory_mib, 4096);
    }

    #[test]
    fn other_systems_are_not_built_yet() {
        assert!(matches!(
            resolve("windowsxp", &ov(), 16),
            Err(Error::UnsupportedOs(GuestOs::WindowsXp))
        ));
    }

    #[test]
    fn memory_sizes() {
        assert_eq!(parse_memory("512M").unwrap(), 512);
        assert_eq!(parse_memory("4G").unwrap(), 4096);
        assert!(parse_memory("99999999999999999999G").is_err());
    }

    #[test]
    fn reads_a_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.toml");
        std::fs::write(&path, "os = \"ubuntu\"\n[hardware]\ncpus = 1\n").unwrap();
        assert_eq!(
            resolve(path.to_str().unwrap(), &ov(), 16)
                .unwrap()
                .hardware
                .cpus,
            1
        );
        let missing = dir.path().join("missing.toml");
        assert!(matches!(
            resolve(missing.to_str().unwrap(), &ov(), 16),
            Err(Error::Io { .. })
        ));
    }

    #[test]
    fn error_codes_and_messages() {
        assert_eq!(Error::MissingEngine.code(), "missing_engine");
        assert_eq!(
            Error::MissingEngine.to_string(),
            "QEMU was not found. Run `petri setup`."
        );
        let missing = Error::MissingImage(GuestOs::Ubuntu);
        assert_eq!(missing.code(), "missing_image");
        assert_eq!(
            missing.to_string(),
            "No ubuntu image yet. Run `petri image build ubuntu`."
        );
        assert_eq!(
            Error::UnsupportedOs(GuestOs::Windows11).to_string(),
            "windows11 guests are not ready yet. Ubuntu is: run `petri run ubuntu`."
        );
        assert_eq!(
            Error::NoSuchSandbox("ab".into()).to_string(),
            "no sandbox with id ab. Run `petri list` to see running sandboxes."
        );
        assert_eq!(
            Error::SavedNotRunning("my-box".into()).to_string(),
            "my-box is a saved sandbox, not an id. Run `petri list` and use its ID; if it is not listed, it is not running."
        );
    }

    #[test]
    fn sandbox_names() {
        let longest = "x".repeat(32);
        for good in [
            "a",
            "box-1",
            "0",
            "con1",
            "com10",
            "lpt",
            "console",
            longest.as_str(),
        ] {
            assert!(check_sandbox_name(good).is_ok(), "{good}");
        }
        let too_long = "x".repeat(33);
        let backslash = format!("a{}b", '\u{5c}');
        let not_ascii = format!("b{}x", '\u{f6}');
        let bad = [
            "", "My Box", "..", "a/b", "box_1", &backslash, &not_ascii, &too_long,
        ];
        let devices = [
            "con", "aux", "prn", "nul", "com1", "com9", "lpt1", "lpt9", "com0", "lpt0",
        ];
        let said = check_sandbox_name("com1").unwrap_err().to_string();
        assert!(said.contains("reserved by Windows"), "{said}");
        for name in bad.into_iter().chain(devices) {
            let result = check_sandbox_name(name);
            assert!(
                matches!(result, Err(Error::Config { field, .. }) if field == "name"),
                "{name}"
            );
        }
    }
}
