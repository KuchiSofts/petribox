//! Acceptance tests on a real Ubuntu sandbox. They use the real data folder,
//! the image built by `petri image build ubuntu` and the release build of
//! `petri`, and they expect that no other sandbox is running. Run them with
//! `cargo build --release && cargo test -p petribox-cli --test real_vm -- --ignored --test-threads 1`.

use petribox_core::control::{State, Status};
use petribox_core::fetch::sha256_file;
use petribox_core::paths::DataPaths;
use petribox_core::spec::GuestOs;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread::sleep;
use std::time::{Duration, Instant};

const CPU_NAME: &str = "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz";
const KEPT_NAME: &str = "petribox-acceptance";
/// Variables that would point `petri` away from the real data folder or the
/// measured engine settings.
const OVERRIDES: [&str; 4] = [
    "PETRIBOX_HOME",
    "PETRIBOX_QEMU_DIR",
    "PETRIBOX_ACCEL",
    "PETRIBOX_CPU_BASE",
];

/// The release build of `petri`. It sits beside the folder of the build that
/// `cargo test` makes.
fn program() -> PathBuf {
    let test_build = PathBuf::from(env!("CARGO_BIN_EXE_petri"));
    let name = test_build.file_name().unwrap();
    let target = test_build.parent().unwrap().parent().unwrap();
    let release = target.join("release").join(name);
    assert!(release.is_file(), "run `cargo build --release` first");
    release
}

fn petri(args: &[&str]) -> Output {
    let mut command = assert_cmd::Command::new(program());
    for variable in OVERRIDES {
        command.env_remove(variable);
    }
    command
        .args(args)
        .timeout(Duration::from_secs(300))
        .output()
        .unwrap()
}

fn said(output: &Output) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    format!("{}{}", text(&output.stdout), text(&output.stderr))
}

/// Runs `petri` with `--json` and expects it to succeed.
fn petri_json(args: &[&str]) -> Value {
    let mut all = args.to_vec();
    all.push("--json");
    let output = petri(&all);
    assert!(output.status.success(), "petri {args:?}: {}", said(&output));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn paths() -> DataPaths {
    let env = |key: &str| {
        std::env::var(key)
            .ok()
            .filter(|_| !OVERRIDES.contains(&key))
    };
    DataPaths::resolve(&env).unwrap()
}

fn run_dir(id: &str) -> PathBuf {
    paths().run().join(id)
}

fn golden() -> PathBuf {
    paths().golden_disk(GuestOs::Ubuntu)
}

/// A running sandbox. It is closed when the test ends, also when the test
/// fails halfway.
struct Sandbox(Status);

impl std::ops::Deref for Sandbox {
    type Target = Status;

    fn deref(&self) -> &Status {
        &self.0
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = petri(&["stop", &self.0.id, "--force"]);
    }
}

/// `petri run <target> --detach --headless --json` with `args` added.
fn start_target(target: &str, args: &[&str]) -> Sandbox {
    let mut all = vec!["run", target, "--detach", "--headless", "--json"];
    all.extend(args);
    let output = petri(&all);
    let status = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("petri {all:?}: {}", said(&output)));
    Sandbox(status)
}

fn start(args: &[&str]) -> Sandbox {
    start_target("ubuntu", args)
}

fn stop(id: &str) {
    let output = petri(&["stop", id]);
    assert!(output.status.success(), "petri stop: {}", said(&output));
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(100));
    }
    true
}

#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    let out = Command::new("tasklist")
        .args(["/NH", "/FI", &format!("PID eq {pid}")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&format!(" {pid} "))
}

#[cfg(not(windows))]
fn process_exists(pid: u32) -> bool {
    let checked = Command::new("kill").args(["-0", &pid.to_string()]).status();
    checked.unwrap().success()
}

/// Ends a process the way a crash would, giving it no chance to clean up.
fn kill_hard(pid: u32) {
    let pid = pid.to_string();
    let killed = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/PID", &pid]).output()
    } else {
        Command::new("kill").args(["-9", &pid]).output()
    };
    assert!(killed.unwrap().status.success());
}

/// The width and height in the header of a PNG file.
fn png_size(file: &Path) -> (u32, u32) {
    let bytes = std::fs::read(file).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG file");
    assert_eq!(&bytes[12..16], b"IHDR");
    let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (number(16), number(20))
}

fn screen_size(id: &str) -> (u32, u32) {
    let folder = tempfile::tempdir().unwrap();
    let png = folder.path().join("shot.png");
    let output = petri(&["screenshot", id, png.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "petri screenshot: {}",
        said(&output)
    );
    png_size(&png)
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn default_sandbox_matches_the_defaults() {
    let s = start(&[]);
    let f = s.facts.clone().expect("the guest reported");
    assert_eq!(s.state, State::Ready);
    assert_eq!((f.cpus, f.nics), (4, 1));
    assert!((3_600_000..=4_194_304).contains(&f.mem_total_kb), "{f:?}");
    assert!(s.persist.is_none() && s.headless);
    assert_eq!(screen_size(&s.id), (1920, 1080));
    stop(&s.id);
    assert!(!run_dir(&s.id).exists());
    assert_eq!(petri_json(&["list"]), serde_json::json!([]));
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn hardware_flags_reach_the_guest() {
    let flags = [
        "--cpus",
        "2",
        "--memory",
        "2G",
        "--display",
        "1280x720",
        "--no-net",
    ];
    let mut args = flags.to_vec();
    args.extend(["--cpu-name", CPU_NAME]);
    let s = start(&args);
    let f = s.facts.clone().expect("the guest reported");
    assert_eq!((f.cpus, f.nics, f.cpu_name.as_str()), (2, 0, CPU_NAME));
    assert!((1_700_000..=2_097_152).contains(&f.mem_total_kb), "{f:?}");
    assert_eq!(screen_size(&s.id), (1280, 720));
    stop(&s.id);
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn golden_image_is_never_written() {
    let before = sha256_file(&golden()).unwrap();
    let s = start(&[]);
    assert_eq!(s.state, State::Ready);
    stop(&s.id);
    assert_eq!(sha256_file(&golden()).unwrap(), before);
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn hard_kill_leaves_nothing() {
    let s = start(&[]);
    assert!(process_exists(s.pid), "QEMU runs");
    kill_hard(s.supervisor_pid);
    let qemu_went_with_it = wait_until(Duration::from_secs(5), || !process_exists(s.pid));
    assert!(qemu_went_with_it);
    assert_eq!(petri_json(&["list"]), serde_json::json!([]));
    assert!(!run_dir(&s.id).exists());
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn persistent_sandbox_keeps_its_disk_and_reset_removes_it() {
    let _ = petri(&["reset", KEPT_NAME]);
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("kept.toml");
    let text = format!("os = \"ubuntu\"\npersist = true\nname = \"{KEPT_NAME}\"\n");
    std::fs::write(&config, text).unwrap();
    let kept = paths().sandbox_dir(KEPT_NAME);

    let s = start_target(config.to_str().unwrap(), &[]);
    assert_eq!(s.state, State::Ready);
    assert_eq!(s.persist.as_deref(), Some(KEPT_NAME));
    let busy = petri(&["reset", KEPT_NAME, "--json"]);
    let refused: Value = serde_json::from_slice(&busy.stdout).unwrap();
    assert_eq!(
        refused["error"]["code"], "busy",
        "a running sandbox is not reset"
    );
    let output = petri(&["stop", &s.id, "--force"]);
    assert!(output.status.success(), "petri stop: {}", said(&output));
    assert!(!run_dir(&s.id).exists());
    assert!(
        kept.join("disk.qcow2").is_file(),
        "the disk outlives the sandbox"
    );

    let again = start_target(config.to_str().unwrap(), &[]);
    assert_eq!(again.state, State::Ready, "the kept disk starts again");
    stop(&again.id);
    assert!(kept.join("disk.qcow2").is_file());

    let output = petri(&["reset", KEPT_NAME]);
    assert!(output.status.success(), "petri reset: {}", said(&output));
    assert!(!kept.exists());
}
