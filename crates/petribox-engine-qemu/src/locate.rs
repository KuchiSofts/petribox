//! Finds a QEMU that is new enough, checks that it can use the Windows
//! hypervisor, and installs the pinned version when there is none.

use petribox_core::fetch::{Digest, download_verified_until};
use petribox_core::paths::DataPaths;
use petribox_core::{Error, Result, os};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// A QEMU version as major, minor and patch.
pub type Version = (u32, u32, u32);

/// The oldest QEMU that works. Earlier versions do not pass the CPU name to
/// the guest under the Windows hypervisor.
pub const MIN_VERSION: Version = (11, 1, 0);

/// The one QEMU release `petri setup` installs.
pub mod pin {
    pub const VERSION: &str = "11.1.0";
    pub const URL: &str = "https://qemu.weilnetz.de/w64/2026/qemu-w64-setup-20260811.exe";
    pub const SHA512: &str = "5bcf9eed634e8575a37b74f445af41a2fe4106da512d0c30c368301d4c105037fdfab40a5287367a28a957624cddebbc8c07e16c88ab6634f554cdf3d16bf543";
}

const SYSTEM_PROGRAM: &str = if cfg!(windows) {
    "qemu-system-x86_64.exe"
} else {
    "qemu-system-x86_64"
};
const IMG_PROGRAM: &str = if cfg!(windows) {
    "qemu-img.exe"
} else {
    "qemu-img"
};
/// Installed copies live in `<data>/engines/qemu-<version>`.
const ENGINE_FOLDER_PREFIX: &str = "qemu-";
const INSTALLER_NAME: &str = "qemu-setup.exe";
/// A QEMU that is still running after this long has its accelerator.
const WHPX_PROBE_TIME: Duration = Duration::from_secs(3);
const WHPX_POLL: Duration = Duration::from_millis(50);
const WHPX_FEATURE: &str = "HypervisorPlatform";
/// A paused machine of the kind a sandbox uses, with no disk, network or
/// window. The machine type matters: with `-machine none` QEMU's hypervisor
/// support stops with an internal error on every host.
const WHPX_PROBE_ARGS: [&str; 10] = [
    "-accel",
    "whpx",
    "-machine",
    "q35",
    "-cpu",
    "host",
    "-nodefaults",
    "-display",
    "none",
    "-S",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QemuInstall {
    pub dir: PathBuf,
    pub version: Version,
}

impl QemuInstall {
    /// The program that runs a virtual machine.
    pub fn system(&self) -> PathBuf {
        self.dir.join(SYSTEM_PROGRAM)
    }

    /// The disk image tool.
    pub fn img(&self) -> PathBuf {
        self.dir.join(IMG_PROGRAM)
    }

    /// The UEFI firmware, shared read-only by all sandboxes.
    pub fn firmware_code(&self) -> PathBuf {
        self.dir.join("share").join("edk2-x86_64-code.fd")
    }

    /// The empty UEFI settings store each sandbox gets its own copy of.
    pub fn firmware_vars_template(&self) -> PathBuf {
        self.dir.join("share").join("edk2-i386-vars.fd")
    }
}

/// Reads `(11, 1, 0)` out of the first line of `qemu-system-x86_64 --version`.
pub fn parse_version(output: &str) -> Option<Version> {
    let mut words = output.lines().next()?.split_whitespace();
    words.find(|word| *word == "version")?;
    let mut numbers = words.next()?.split('.').map(|n| n.parse::<u32>().ok());
    Some((numbers.next()??, numbers.next()??, numbers.next()??))
}

/// The folders in `engines` named `qemu-<version>`, highest version first.
fn installed_engines(engines: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(engines) else {
        return Vec::new();
    };
    let mut found: Vec<(Version, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let version = name.to_str()?.strip_prefix(ENGINE_FOLDER_PREFIX)?;
            Some((parse_version(&format!("version {version}"))?, entry.path()))
        })
        .collect();
    found.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    found.into_iter().map(|(_, path)| path).collect()
}

/// Looks for QEMU in `PETRIBOX_QEMU_DIR`, then in the engines folder, then on
/// `PATH`, then in Program Files. A folder counts when it holds the program
/// and `version_of` reports at least `MIN_VERSION` for it.
pub fn find_with(
    paths: &DataPaths,
    env: &dyn Fn(&str) -> Option<String>,
    version_of: &dyn Fn(&Path) -> Option<Version>,
) -> Result<QemuInstall> {
    let set = |key: &str| env(key).filter(|value| !value.is_empty());
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.extend(set("PETRIBOX_QEMU_DIR").map(PathBuf::from));
    candidates.extend(installed_engines(&paths.engines()));
    if let Some(search_path) = set("PATH") {
        // A relative entry points into whatever folder petri was started from.
        candidates.extend(std::env::split_paths(&search_path).filter(|dir| dir.is_absolute()));
    }
    candidates.extend(set("ProgramFiles").map(|folder| PathBuf::from(folder).join("qemu")));
    candidates
        .into_iter()
        .find_map(|dir| {
            let program = dir.join(SYSTEM_PROGRAM);
            let version = program.is_file().then(|| version_of(&program)).flatten()?;
            (version >= MIN_VERSION).then_some(QemuInstall { dir, version })
        })
        .ok_or(Error::MissingEngine)
}

fn version_of(program: &Path) -> Option<Version> {
    let output = os::quiet_command(program)
        .arg("--version")
        .stderr(Stdio::null())
        .output()
        .ok()?;
    parse_version(&String::from_utf8_lossy(&output.stdout))
}

pub fn find(paths: &DataPaths) -> Result<QemuInstall> {
    find_with(paths, &|key| std::env::var(key).ok(), &version_of)
}

/// Whether QEMU can use the Windows hypervisor on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whpx {
    Ok,
    /// The Windows Hypervisor Platform feature is turned off.
    FeatureOff,
    /// QEMU stopped for another reason; the text is its first error line.
    Failed(String),
}

/// `exited_stderr` is what QEMU wrote if it stopped by itself, `None` if it
/// was still running when the probe time was up.
fn whpx_verdict(exited_stderr: Option<&str>, feature_on: Option<bool>) -> Whpx {
    match (exited_stderr, feature_on) {
        (None, _) => Whpx::Ok,
        (Some(_), Some(false)) => Whpx::FeatureOff,
        (Some(stderr), _) => {
            let first_line = stderr.lines().map(str::trim).find(|line| !line.is_empty());
            Whpx::Failed(
                first_line
                    .unwrap_or("QEMU stopped without a message")
                    .to_string(),
            )
        }
    }
}

/// Starts QEMU with the Windows hypervisor and no machine. Without the
/// hypervisor it stops at once with an error.
pub fn check_whpx(q: &QemuInstall) -> Whpx {
    let spawned = os::quiet_command(&q.system())
        .args(WHPX_PROBE_ARGS)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => return Whpx::Failed(error.to_string()),
    };
    // The check ends with this program: a Petribox closed during these
    // seconds left a paused QEMU running for good.
    let _job = os::KillOnDropJob::new()
        .and_then(|job| job.assign(&child).map(|()| job))
        .ok();
    let deadline = Instant::now() + WHPX_PROBE_TIME;
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        sleep(WHPX_POLL);
    }
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
        let _ = child.wait();
        return Whpx::Ok;
    }
    let stderr = child
        .wait_with_output()
        .map(|output| String::from_utf8_lossy(&output.stderr).into_owned())
        .unwrap_or_default();
    whpx_verdict(Some(&stderr), os::windows_feature_enabled(WHPX_FEATURE))
}

/// `/S` installs without questions. The installer takes everything after
/// `/D=` as the folder, so it must come last and must not be quoted.
fn installer_arguments(dir: &Path) -> String {
    format!("/S /D={}", dir.display())
}

/// Downloads the pinned QEMU, checks it and installs it into the engines
/// folder as the current user. No permission prompt is shown.
pub fn install_pinned(
    paths: &DataPaths,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<QemuInstall> {
    install_pinned_until(paths, progress, &AtomicBool::new(false))
}

/// [`install_pinned`] that ends with `Error::Cancelled` soon after `cancel`
/// is set during the download, leaving no partial file.
pub fn install_pinned_until(
    paths: &DataPaths,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<QemuInstall> {
    let engines = paths.engines();
    let installer = engines.join(INSTALLER_NAME);
    let dir = engines.join(format!("{ENGINE_FOLDER_PREFIX}{}", pin::VERSION));
    let digest = Digest::Sha512(pin::SHA512.to_string());
    download_verified_until(pin::URL, &digest, &installer, progress, cancel)?;
    if cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&installer);
        return Err(Error::Cancelled);
    }
    let code = os::run_as_invoker(&installer, &installer_arguments(&dir))?;
    let _ = fs::remove_file(&installer);
    match version_of(&dir.join(SYSTEM_PROGRAM)) {
        Some(version) if version >= MIN_VERSION => Ok(QemuInstall { dir, version }),
        _ => Err(Error::Engine(format!(
            "the QEMU installer ended with code {code} and QEMU does not start"
        ))),
    }
}

/// The Linux guest agent's file name. It has no extension.
pub const AGENT_FILE: &str = LINUX_AGENT.name;

/// A guest agent build: its file name and the cargo target `cargo xtask
/// agent` builds it for.
pub struct AgentBuild {
    pub name: &'static str,
    pub target: &'static str,
}

pub const LINUX_AGENT: AgentBuild = AgentBuild {
    name: "petribox-agent",
    target: "x86_64-unknown-linux-musl",
};

/// One `.exe` with the C runtime linked in, so a fresh Windows needs nothing
/// installed to run it.
pub const WINDOWS_AGENT: AgentBuild = AgentBuild {
    name: "petribox-agent.exe",
    target: "x86_64-pc-windows-msvc",
};

/// Where the guest agent is: next to `petri.exe` in a release, or where
/// `cargo xtask agent` puts it during development.
pub fn agent_binary(agent: &AgentBuild) -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| Error::io("finding the running program", e))?;
    agent_binary_near(&exe, agent)
}

pub fn agent_binary_near(exe: &Path, agent: &AgentBuild) -> Result<PathBuf> {
    let beside = exe.with_file_name(agent.name);
    // A development build and its tests sit somewhere under cargo's `target`
    // folder, where `cargo xtask agent` puts the agent. Only that folder is
    // searched, never any other parent. The file beside the program is not
    // used there: cargo puts a host build of the agent beside it, and that
    // build cannot start in a guest.
    let dev = exe
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "target"))
        .map(|target| target.join(agent.target).join("release").join(agent.name));
    let missing = || {
        let place = if dev.is_some() {
            format!(r"from target\{}\release", agent.target)
        } else {
            let program = exe.file_name().unwrap_or_default().to_string_lossy();
            format!("next to {program}")
        };
        Error::Engine(format!(
            "{} is missing {place}; run `cargo xtask agent`",
            agent.name
        ))
    };
    Some(dev.clone().unwrap_or(beside))
        .filter(|path| path.is_file())
        .ok_or_else(missing)
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_development_build_takes_the_cross_built_agent() {
        // Cargo puts a host build of the agent beside petri.exe. It is not
        // the static guest build and must not end up in an image.
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("target").join("debug").join("petri.exe");
        let dev = d.path().join("target/x86_64-pc-windows-msvc/release");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join(WINDOWS_AGENT.name), b"guest").unwrap();
        fs::write(exe.with_file_name(WINDOWS_AGENT.name), b"host").unwrap();
        assert_eq!(
            agent_binary_near(&exe, &WINDOWS_AGENT).unwrap(),
            dev.join(WINDOWS_AGENT.name)
        );
    }

    #[test]
    fn a_development_build_never_takes_the_host_agent_beside_it() {
        // Without `cargo xtask agent`, only cargo's host build is there. It
        // needs the debug runtime DLLs, so a guest could not start it.
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("target").join("debug").join("petri.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(exe.with_file_name(WINDOWS_AGENT.name), b"host").unwrap();
        let error = agent_binary_near(&exe, &WINDOWS_AGENT)
            .unwrap_err()
            .to_string();
        assert!(error.contains("cargo xtask agent"), "{error}");
        assert!(
            error.contains(r"target\x86_64-pc-windows-msvc\release"),
            "names the folder searched, not the host build beside petri.exe: {error}"
        );
        assert!(!error.contains(&d.path().display().to_string()), "{error}");
    }

    #[test]
    fn an_installed_program_takes_the_agent_beside_it() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Petribox").join("petri.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(exe.with_file_name(AGENT_FILE), b"release").unwrap();
        assert_eq!(
            agent_binary_near(&exe, &LINUX_AGENT).unwrap(),
            exe.with_file_name(AGENT_FILE)
        );
    }

    #[test]
    fn a_missing_agent_says_how_to_build_it() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Petribox.exe");
        let error = agent_binary_near(&exe, &LINUX_AGENT)
            .unwrap_err()
            .to_string();
        assert!(error.contains("cargo xtask agent"), "{error}");
        assert!(
            error.contains("next to Petribox.exe"),
            "names the program running: {error}"
        );
        assert!(!error.contains(&d.path().display().to_string()), "{error}");
    }

    #[test]
    fn a_test_build_finds_the_development_agent() {
        let d = tempfile::tempdir().unwrap();
        let dev = d.path().join("target/x86_64-unknown-linux-musl/release");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join(AGENT_FILE), b"dev").unwrap();
        for test_exe in [
            "target/release/deps/petribox_gui-1a2b.exe",
            "target/release/build/petribox-gui/c493/out/Petribox-c493.exe",
        ] {
            let exe = d.path().join(test_exe);
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            assert_eq!(
                agent_binary_near(&exe, &LINUX_AGENT).unwrap(),
                dev.join(AGENT_FILE),
                "{test_exe}"
            );
        }
    }

    #[test]
    fn the_windows_agent_is_its_own_exe_from_its_own_target() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("target").join("debug").join("petri.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let linux = d.path().join("target/x86_64-unknown-linux-musl/release");
        fs::create_dir_all(&linux).unwrap();
        fs::write(linux.join("petribox-agent"), b"linux").unwrap();
        assert!(
            agent_binary_near(&exe, &WINDOWS_AGENT).is_err(),
            "the Linux agent never stands in for the Windows one"
        );
        let dev = d.path().join("target/x86_64-pc-windows-msvc/release");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("petribox-agent.exe"), b"dev").unwrap();
        assert_eq!(
            agent_binary_near(&exe, &WINDOWS_AGENT).unwrap(),
            dev.join("petribox-agent.exe")
        );
    }

    #[test]
    fn only_a_folder_named_target_is_searched() {
        let d = tempfile::tempdir().unwrap();
        let stray = d.path().join("x86_64-unknown-linux-musl/release");
        fs::create_dir_all(&stray).unwrap();
        fs::write(stray.join(AGENT_FILE), b"someone else's").unwrap();
        let exe = d.path().join("apps/Petribox/Petribox.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        assert!(
            agent_binary_near(&exe, &LINUX_AGENT).is_err(),
            "a file in some parent folder is never used"
        );
    }

    use super::*;
    use petribox_core::Error;
    use petribox_core::paths::DataPaths;
    use std::fs;
    use std::path::Path;

    fn fake(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(SYSTEM_PROGRAM), "").unwrap();
    }

    /// Reads the version from a folder name such as `qemu-11.2.0`.
    fn by_folder_name(program: &Path) -> Option<Version> {
        let folder = program.parent()?.file_name()?.to_str()?;
        parse_version(&format!("version {}", folder.strip_prefix("qemu-")?))
    }

    #[test]
    fn parses_version() {
        assert_eq!(
            parse_version("QEMU emulator version 11.1.0 (v11.1.0-12345-gabcdef)\nCopyright"),
            Some((11, 1, 0))
        );
        assert_eq!(
            parse_version("QEMU emulator version 12.0.50\n"),
            Some((12, 0, 50))
        );
        assert_eq!(parse_version("QEMU emulator version 11.1\n"), None);
        assert_eq!(parse_version("nonsense"), None);
    }

    /// A relative folder on PATH, such as `.`, means "the current folder".
    /// A QEMU someone left there must never be run.
    #[test]
    fn a_relative_folder_on_path_is_skipped() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().join("home"),
        };
        // Tests run in the crate folder, so this name is a real relative path.
        let here = tempfile::Builder::new()
            .prefix(".petribox-test-")
            .tempdir_in(".")
            .unwrap();
        fake(here.path());
        let relative = here
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(Path::new(&relative).join(SYSTEM_PROGRAM).is_file());
        let asked = std::cell::Cell::new(0);
        let new = |_: &Path| {
            asked.set(asked.get() + 1);
            Some((11, 1, 0))
        };
        let env = |k: &str| (k == "PATH").then(|| relative.clone());
        assert!(matches!(
            find_with(&paths, &env, &new),
            Err(Error::MissingEngine)
        ));
        assert_eq!(asked.get(), 0, "the program in the relative folder was run");
    }

    #[test]
    fn search_order() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().join("home"),
        };
        let (a, b) = (d.path().join("a"), paths.engines().join("qemu-11.1.0"));
        let (c, pf) = (d.path().join("c"), d.path().join("pf"));
        fake(&a);
        fake(&b);
        fake(&c);
        fake(&pf.join("qemu"));
        let new = |_: &Path| Some((11, 1, 0));
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let on_path = std::env::join_paths([d.path().join("empty"), c.clone()]).unwrap();
        let env = |with_dir: bool| {
            let (a, pf, on_path) = (text(&a), text(&pf), text(Path::new(&on_path)));
            move |k: &str| match k {
                "PETRIBOX_QEMU_DIR" if with_dir => Some(a.clone()),
                "PATH" => Some(on_path.clone()),
                "ProgramFiles" => Some(pf.clone()),
                _ => None,
            }
        };
        assert_eq!(find_with(&paths, &env(true), &new).unwrap().dir, a);
        assert_eq!(find_with(&paths, &env(false), &new).unwrap().dir, b);
        fs::remove_dir_all(paths.engines()).unwrap();
        assert_eq!(find_with(&paths, &env(false), &new).unwrap().dir, c);
        fs::remove_dir_all(&c).unwrap();
        assert_eq!(
            find_with(&paths, &env(false), &new).unwrap().dir,
            pf.join("qemu")
        );
        assert_eq!(
            find_with(&paths, &env(false), &new).unwrap().version,
            (11, 1, 0)
        );
    }

    #[test]
    fn too_old_counts_as_missing() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().into(),
        };
        fake(&paths.engines().join("qemu-10.2.0"));
        assert!(matches!(
            find_with(&paths, &|_| None, &|_| Some((10, 2, 0))),
            Err(Error::MissingEngine)
        ));
    }

    #[test]
    fn the_highest_installed_version_wins() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().into(),
        };
        for name in [
            "qemu-11.1.0",
            "qemu-11.10.0",
            "qemu-11.2.0",
            "qemu-9.0.0",
            "notes",
        ] {
            fake(&paths.engines().join(name));
        }
        let found = find_with(&paths, &|_| None, &by_folder_name).unwrap();
        assert_eq!(
            (found.dir, found.version),
            (paths.engines().join("qemu-11.10.0"), (11, 10, 0))
        );
    }

    #[test]
    fn a_folder_without_the_program_is_passed_over() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().join("home"),
        };
        let empty = d.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        fake(&paths.engines().join("qemu-11.1.0"));
        let env =
            |k: &str| (k == "PETRIBOX_QEMU_DIR").then(|| empty.to_string_lossy().into_owned());
        let found = find_with(&paths, &env, &by_folder_name).unwrap();
        assert_eq!(found.dir, paths.engines().join("qemu-11.1.0"));
    }

    #[test]
    fn install_files_sit_in_the_install_folder() {
        let q = QemuInstall {
            dir: "Q".into(),
            version: (11, 1, 0),
        };
        assert_eq!(q.system(), Path::new("Q").join(SYSTEM_PROGRAM));
        assert_eq!(q.img(), Path::new("Q").join(IMG_PROGRAM));
        assert_eq!(q.firmware_code(), Path::new("Q/share/edk2-x86_64-code.fd"));
        assert_eq!(
            q.firmware_vars_template(),
            Path::new("Q/share/edk2-i386-vars.fd")
        );
    }

    #[cfg(windows)]
    #[test]
    fn program_names_end_in_exe_on_windows() {
        assert_eq!(
            (SYSTEM_PROGRAM, IMG_PROGRAM),
            ("qemu-system-x86_64.exe", "qemu-img.exe")
        );
    }

    #[test]
    fn the_pin_is_one_release() {
        assert!(pin::URL.starts_with("https://"));
        assert_eq!(pin::SHA512.len(), 128);
        assert_eq!(
            parse_version(&format!("version {}", pin::VERSION)),
            Some(MIN_VERSION)
        );
    }

    #[test]
    fn installer_gets_the_folder_last_and_without_quotes() {
        // The installer reads everything after `/D=` as the folder, spaces included.
        let args = installer_arguments(Path::new(r"C:\some folder\qemu-11.1.0"));
        assert_eq!(args, r"/S /D=C:\some folder\qemu-11.1.0");
    }

    /// QEMU's hypervisor support only starts with a real PC machine type.
    /// With `-machine none` it stops with an internal error on every host,
    /// which once made a working hypervisor look like a missing feature.
    #[test]
    fn the_whpx_probe_starts_a_real_machine() {
        let args = WHPX_PROBE_ARGS;
        let has = |flag: &str, value: &str| args.windows(2).any(|w| w[0] == flag && w[1] == value);
        assert!(has("-accel", "whpx") && has("-machine", "q35") && has("-cpu", "host"));
        assert!(has("-display", "none") && args.contains(&"-S") && args.contains(&"-nodefaults"));
    }

    #[test]
    fn whpx_answer_follows_what_qemu_did() {
        assert_eq!(whpx_verdict(None, Some(false)), Whpx::Ok);
        assert_eq!(
            whpx_verdict(Some("WHPX: No accelerator found\nmore"), Some(false)),
            Whpx::FeatureOff
        );
        assert_eq!(
            whpx_verdict(Some("  \nfailed to initialize whpx\nmore"), Some(true)),
            Whpx::Failed("failed to initialize whpx".into())
        );
        assert_eq!(
            whpx_verdict(Some(""), None),
            Whpx::Failed("QEMU stopped without a message".into())
        );
    }

    #[test]
    #[ignore = "needs QEMU installed; run `petri setup --yes` first"]
    fn whpx_check_on_this_machine() {
        let paths = DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap();
        let verdict = check_whpx(&find(&paths).unwrap());
        if std::env::var("PETRIBOX_TEST_EXPECT_WHPX").as_deref() == Ok("ok") {
            assert_eq!(verdict, Whpx::Ok);
        }
        assert!(!matches!(verdict, Whpx::Failed(_)), "{verdict:?}");
    }

    #[test]
    #[ignore = "runs the real installer for 30 s; put the pinned installer in PETRIBOX_TEST_INSTALLER"]
    fn installs_the_pinned_qemu_without_a_permission_prompt() {
        let installer =
            std::env::var("PETRIBOX_TEST_INSTALLER").expect("PETRIBOX_TEST_INSTALLER is set");
        let d = tempfile::tempdir().unwrap();
        // A space in the path, as in a Windows account name with two words.
        let paths = DataPaths {
            root: d.path().join("two words"),
        };
        fs::create_dir_all(paths.engines()).unwrap();
        fs::copy(installer, paths.engines().join(INSTALLER_NAME)).unwrap();
        let found = install_pinned(&paths, &mut |_, _| {}).unwrap();
        assert_eq!(found.version, MIN_VERSION);
        assert!(found.system().is_file() && found.firmware_code().is_file());
        assert!(
            !paths.engines().join(INSTALLER_NAME).exists(),
            "the installer is deleted"
        );
    }
}
