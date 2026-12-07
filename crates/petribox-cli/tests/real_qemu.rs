//! The commands against a real QEMU, with software emulation and an empty
//! disk. They need no Windows feature and no image. The guest never reports,
//! so each sandbox stays in the state "starting".

use petribox_core::paths::DataPaths;
use petribox_engine_qemu::locate::{self, QemuInstall};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const SMALL: [&str; 5] = ["--headless", "--cpus", "1", "--memory", "512M"];

fn qemu() -> QemuInstall {
    locate::find(&DataPaths::resolve(&|key| std::env::var(key).ok()).unwrap()).unwrap()
}

fn petri(home: &Path) -> assert_cmd::Command {
    let mut c = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("petri"));
    c.env("PETRIBOX_HOME", home)
        .env("PETRIBOX_QEMU_DIR", qemu().dir)
        .env("PETRIBOX_ACCEL", "tcg")
        .env("PETRIBOX_CPU_BASE", "max")
        .timeout(Duration::from_secs(120));
    c
}

fn json(output: &[u8]) -> Value {
    serde_json::from_slice(output)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(output)))
}

/// A data folder whose Ubuntu image is an empty disk.
fn home_with_an_empty_image() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let image = DataPaths {
        root: home.path().into(),
    }
    .golden_disk(petribox_core::spec::GuestOs::Ubuntu);
    std::fs::create_dir_all(image.parent().unwrap()).unwrap();
    let made = Command::new(qemu().img())
        .args(["create", "-q", "-f", "qcow2"])
        .arg(&image)
        .arg("1G")
        .status()
        .unwrap();
    assert!(made.success());
    home
}

fn list(home: &Path) -> Vec<Value> {
    let out = petri(home).args(["list", "--json"]).assert().success();
    json(&out.get_output().stdout).as_array().unwrap().clone()
}

fn wait_for_a_sandbox(home: &Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = list(home).into_iter().next() {
            return status;
        }
        assert!(Instant::now() < deadline, "no sandbox appeared");
        sleep(Duration::from_millis(100));
    }
}

fn run_folders(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(home.join("run")) else {
        return Vec::new();
    };
    entries.map(|entry| entry.unwrap().path()).collect()
}

fn process_exists(pid: u64) -> bool {
    let out = Command::new("tasklist")
        .args(["/NH", "/FI", &format!("PID eq {pid}")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&format!(" {pid} "))
}

/// Starts `petri run` with `args` on another thread and gives `client` the
/// status of the sandbox once `petri list` shows it.
fn with_run(home: &Path, args: &[&str], client: impl FnOnce(&Value)) -> Output {
    thread::scope(|scope| {
        let run = scope.spawn(|| petri(home).arg("run").args(args).output().unwrap());
        let status = wait_for_a_sandbox(home);
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| client(&status)));
        let _ = petri(home).args(["stop", "--all", "--force"]).output();
        let output = run.join().unwrap();
        if let Err(panic) = checked {
            std::panic::resume_unwind(panic);
        }
        output
    })
}

#[test]
#[ignore = "needs QEMU"]
fn detached_run_then_list_screenshot_and_stop() {
    let home = home_with_an_empty_image();
    let home = home.path();
    let mut args = vec!["ubuntu", "--detach", "--json"];
    args.extend(SMALL);
    let run = with_run(home, &args, |status| {
        let id = status["id"].as_str().unwrap();
        assert_eq!(
            (&status["os"], &status["state"]),
            (&Value::from("ubuntu"), &Value::from("starting"))
        );
        assert_eq!(
            (&status["headless"], &status["persist"]),
            (&Value::from(true), &Value::Null)
        );
        assert!(process_exists(status["pid"].as_u64().unwrap()));

        let shot = home.join("shot.png");
        petri(home)
            .args(["screenshot", id])
            .arg(&shot)
            .assert()
            .success();
        assert_eq!(&std::fs::read(&shot).unwrap()[..4], b"\x89PNG");

        let table = petri(home).arg("list").assert().success();
        let table = String::from_utf8(table.get_output().stdout.clone()).unwrap();
        assert!(
            table.starts_with("ID") && table.contains(id) && table.contains("starting"),
            "{table}"
        );

        let stop = petri(home).args(["stop", id, "--json"]).assert().success();
        assert_eq!(json(&stop.get_output().stdout)["stopped"][0], id);
        assert!(
            !home.join("run").join(id).exists(),
            "stop returns once the folder is gone"
        );
        assert!(!process_exists(status["pid"].as_u64().unwrap()));
    });
    // The sandbox was stopped before its guest reported, so the start failed.
    assert_eq!(run.status.code(), Some(1));
    assert_eq!(json(&run.stdout)["error"]["code"], "engine");
    assert!(list(home).is_empty() && run_folders(home).is_empty());
}

#[test]
#[ignore = "needs QEMU"]
fn attached_run_says_what_it_starts_and_cleans_up() {
    let home = home_with_an_empty_image();
    let home = home.path();
    let mut args = vec!["ubuntu"];
    args.extend(SMALL);
    let mut id = String::new();
    let run = with_run(home, &args, |status| {
        id = status["id"].as_str().unwrap().to_string();
        assert!(status["supervisor_pid"].as_u64().is_some());
        petri(home)
            .args(["stop", &id])
            .assert()
            .success()
            .stdout(format!("Stopped {id}.\n"));
    });
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("Starting ubuntu sandbox {id} ...\n")
    );
    assert!(run_folders(home).is_empty());
}

#[test]
#[ignore = "needs QEMU"]
fn detached_run_passes_on_why_it_could_not_start() {
    let home = tempfile::tempdir().unwrap();
    let run = petri(home.path())
        .args(["run", "ubuntu", "--detach", "--json"])
        .assert()
        .code(1);
    let v = json(&run.get_output().stdout);
    assert_eq!(v["error"]["code"], "missing_image");
    assert_eq!(
        v["error"]["message"],
        "No ubuntu image yet. Run `petri image build ubuntu`."
    );
    assert!(run_folders(home.path()).is_empty());

    let run = petri(home.path())
        .args(["run", "ubuntu", "--detach"])
        .assert()
        .code(1);
    let text = String::from_utf8_lossy(&run.get_output().stderr).into_owned();
    assert!(text.contains("petri image build ubuntu"), "{text}");
}

#[test]
#[ignore = "needs QEMU"]
fn kept_sandbox_keeps_its_disk_until_reset() {
    let home = home_with_an_empty_image();
    let home = home.path();
    let config = home.join("box.toml");
    std::fs::write(
        &config,
        "os = \"ubuntu\"\npersist = true\nname = \"box-1\"\n",
    )
    .unwrap();
    let mut args = vec![config.to_str().unwrap(), "--detach", "--json"];
    args.extend(SMALL);
    let disk = home.join("sandboxes").join("box-1").join("disk.qcow2");
    with_run(home, &args, |status| {
        assert_eq!(status["persist"], "box-1");
        assert!(disk.exists());
        let reset = petri(home).args(["reset", "box-1"]).assert().code(1);
        let text = String::from_utf8_lossy(&reset.get_output().stderr).into_owned();
        assert!(text.contains("box-1 is in use"), "{text}");
        petri(home)
            .args(["stop", status["id"].as_str().unwrap(), "--force"])
            .assert()
            .success();
    });
    assert!(disk.exists() && run_folders(home).is_empty());
    petri(home).args(["reset", "box-1"]).assert().success();
    assert!(!home.join("sandboxes").join("box-1").exists());
}

#[test]
#[ignore = "needs QEMU"]
fn a_killed_supervisor_takes_qemu_with_it_and_the_next_command_cleans_up() {
    let home = home_with_an_empty_image();
    let home = home.path();
    let mut args = vec!["ubuntu", "--detach", "--json"];
    args.extend(SMALL);
    with_run(home, &args, |status| {
        let (supervisor, engine) = (
            status["supervisor_pid"].as_u64().unwrap(),
            status["pid"].as_u64().unwrap(),
        );
        assert!(process_exists(supervisor) && process_exists(engine));
        let killed = Command::new("taskkill")
            .args(["/F", "/PID", &supervisor.to_string()])
            .output()
            .unwrap();
        assert!(killed.status.success());
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_exists(engine) {
            assert!(Instant::now() < deadline, "QEMU outlived its supervisor");
            sleep(Duration::from_millis(100));
        }
        assert_eq!(
            run_folders(home).len(),
            1,
            "the crash left its folder behind"
        );
        assert!(list(home).is_empty());
        assert!(run_folders(home).is_empty(), "the next command swept it");
    });
}
