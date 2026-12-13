//! Runs the real `petri` binary against an empty data folder.

use std::path::Path;

/// `petri` with a data folder of its own and no QEMU to be found anywhere.
fn petri(home: &Path) -> assert_cmd::Command {
    let mut c = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("petri"));
    c.env("PETRIBOX_HOME", home)
        .env("PETRIBOX_QEMU_DIR", home.join("none"))
        .env("ProgramFiles", home.join("none"))
        .env("PATH", "");
    c
}

#[test]
#[cfg(windows)]
fn setup_makes_the_data_folder_private() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("data");
    petri(&home).args(["setup", "--json"]).assert().code(1);
    assert_eq!(petribox_core::os::access_entries(&home).len(), 1);
}

#[test]
#[cfg(windows)]
fn image_build_makes_the_data_folder_private() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("data");
    // No engine, so the build stops before it downloads anything.
    petri(&home)
        .args(["image", "build", "ubuntu", "--json"])
        .assert()
        .code(1);
    assert_eq!(petribox_core::os::access_entries(&home).len(), 1);
}

#[test]
fn setup_reports_missing_qemu() {
    let d = tempfile::tempdir().unwrap();
    let out = petri(d.path())
        .args(["setup", "--json"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert!(
        v["qemu"].is_null() && v["whpx"].is_null() && v["ok"] == false,
        "{v}"
    );
    assert_eq!(
        v["next"],
        serde_json::json!([
            "Run `petri setup --yes` to download QEMU 11.1.0 (197 MB download, about 1.2 GB on disk) and install it."
        ])
    );
}

#[test]
fn setup_in_plain_text_names_the_next_step() {
    let d = tempfile::tempdir().unwrap();
    let out = petri(d.path())
        .arg("setup")
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("QEMU: not found"), "{text}");
    assert!(
        text.contains("  Run `petri setup --yes` to download QEMU 11.1.0"),
        "{text}"
    );
}

#[test]
fn setup_does_not_install_when_nobody_can_answer() {
    // The test has no terminal, so setup may only report.
    let d = tempfile::tempdir().unwrap();
    petri(d.path()).arg("setup").assert().code(1);
    assert!(!d.path().join("engines").exists());
}

fn json(output: &[u8]) -> serde_json::Value {
    serde_json::from_slice(output).unwrap()
}

#[test]
fn run_without_engine_points_to_setup() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["run", "ubuntu"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("petri setup"));
}

#[test]
fn other_os_says_not_yet() {
    let d = tempfile::tempdir().unwrap();
    let run = petri(d.path())
        .args(["run", "windowsxp", "--json"])
        .assert()
        .code(1);
    let v = json(&run.get_output().stdout);
    assert_eq!(v["error"]["code"], "unsupported");
    assert_eq!(
        v["error"]["message"],
        "windowsxp guests are not ready yet. Ubuntu is: run `petri run ubuntu`."
    );
}

#[test]
fn bad_config_names_the_field() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("t.toml");
    std::fs::write(&f, "os = \"ubuntu\"\n[hardware]\ncpus = 0").unwrap();
    petri(d.path())
        .arg("run")
        .arg(&f)
        .assert()
        .code(1)
        .stderr(predicates::str::contains("hardware.cpus"));
}

#[test]
fn a_bad_flag_value_names_the_flag() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["run", "ubuntu", "--memory", "lots"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("memory"));
}

#[test]
fn list_is_empty_json_array() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["list", "--json"])
        .assert()
        .success()
        .stdout("[]\n");
}

#[test]
fn list_in_plain_text_says_when_nothing_runs() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .arg("list")
        .assert()
        .success()
        .stdout("No sandboxes are running.\n");
}

#[test]
fn list_skips_dead_folder() {
    let d = tempfile::tempdir().unwrap();
    let dead = d.path().join("run").join("aaaa0000");
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::write(dead.join("lock"), "").unwrap();
    std::fs::write(dead.join("ctl.sock"), "").unwrap();
    petri(d.path())
        .args(["list", "--json"])
        .timeout(std::time::Duration::from_secs(5))
        .assert()
        .success()
        .stdout("[]\n");
    assert!(!dead.exists());
}

#[test]
fn stop_unknown_id() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["stop", "nope1234"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("no sandbox with id nope1234"))
        .stderr(predicates::str::contains("petri list"));
}

#[test]
fn stop_with_kept_sandbox_name_points_to_list() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("sandboxes").join("dev-box")).unwrap();
    let out = petri(d.path())
        .args(["stop", "dev-box"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(
            "dev-box is a saved sandbox, not an id",
        ))
        .stderr(predicates::str::contains("petri list"))
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8_lossy(&out);
    assert!(
        !text.contains("petri reset"),
        "never suggest a deleting command: {text}"
    );
}

#[test]
fn stop_with_an_id_that_is_a_path_finds_nothing() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("run")).unwrap();
    let run = petri(d.path())
        .args(["stop", "..", "--json"])
        .assert()
        .code(1);
    assert_eq!(
        json(&run.get_output().stdout)["error"]["code"],
        "no_such_sandbox"
    );
}

#[test]
fn stop_all_with_nothing_running() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["stop", "--all", "--json"])
        .assert()
        .success()
        .stdout("{\"stopped\":[]}\n");
    petri(d.path())
        .args(["stop", "--all"])
        .assert()
        .success()
        .stdout("No sandboxes are running.\n");
}

#[test]
fn stop_needs_an_id_or_all() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path()).arg("stop").assert().code(2);
    petri(d.path())
        .args(["stop", "aaaa0000", "--all"])
        .assert()
        .code(2);
}

#[test]
fn screenshot_unknown_id() {
    let d = tempfile::tempdir().unwrap();
    let shot = d.path().join("shot.png");
    petri(d.path())
        .args(["screenshot", "nope1234"])
        .arg(&shot)
        .assert()
        .code(1)
        .stderr(predicates::str::contains("no sandbox with id nope1234"));
    assert!(!shot.exists());
}

#[test]
fn copy_unknown_id() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("drop.txt");
    std::fs::write(&file, "x").unwrap();
    petri(d.path())
        .args(["copy", "nope1234"])
        .arg(&file)
        .assert()
        .code(1)
        .stderr(predicates::str::contains("no sandbox with id nope1234"));
}

#[test]
fn copy_needs_a_path() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path()).args(["copy", "aaaa0000"]).assert().code(2);
}

#[test]
fn copy_unknown_id_in_json() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("drop.txt");
    std::fs::write(&file, "x").unwrap();
    let out = petri(d.path())
        .args(["copy", "--json", "nope1234"])
        .arg(&file)
        .assert()
        .code(1);
    let json: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(json["error"]["code"], "no_such_sandbox");
}

#[test]
fn reset_unknown_name() {
    let d = tempfile::tempdir().unwrap();
    let run = petri(d.path())
        .args(["reset", "ghost", "--json"])
        .assert()
        .code(1);
    assert_eq!(
        json(&run.get_output().stdout)["error"]["code"],
        "no_such_sandbox"
    );
}

#[test]
fn reset_deletes_a_kept_sandbox() {
    let d = tempfile::tempdir().unwrap();
    let kept = d.path().join("sandboxes").join("box-1");
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::write(kept.join("disk.qcow2"), "data").unwrap();
    petri(d.path())
        .args(["reset", "box-1", "--json"])
        .assert()
        .success()
        .stdout("{\"reset\":\"box-1\"}\n");
    assert!(!kept.exists());
}

#[test]
fn reset_refuses_a_sandbox_that_runs() {
    let d = tempfile::tempdir().unwrap();
    let kept = d.path().join("sandboxes").join("box-1");
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::write(kept.join("disk.qcow2"), "data").unwrap();
    let lock = petribox_core::supervisor::lock_sandbox(&kept, "box-1").unwrap();
    petri(d.path())
        .args(["reset", "box-1"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("box-1 is in use"));
    assert!(kept.join("disk.qcow2").exists());
    drop(lock);
    petri(d.path())
        .args(["reset", "box-1"])
        .assert()
        .success()
        .stdout("Deleted sandbox 'box-1'.\n");
    assert!(!kept.exists());
}

#[test]
fn reset_never_follows_a_name_out_of_the_sandboxes_folder() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("data");
    std::fs::create_dir_all(home.join("sandboxes")).unwrap();
    std::fs::write(home.join("keep.txt"), "").unwrap();
    std::fs::create_dir_all(home.join("images")).unwrap();
    for name in ["..", "../images", ".", "a/b", ""] {
        petri(&home).args(["reset", name]).assert().failure();
    }
    assert!(home.join("keep.txt").exists() && home.join("images").exists());
    assert!(home.join("sandboxes").exists());
}

#[test]
fn supervise_is_not_in_the_help() {
    let d = tempfile::tempdir().unwrap();
    let help = petri(d.path()).arg("--help").assert().success();
    let text = String::from_utf8(help.get_output().stdout.clone()).unwrap();
    assert!(
        text.contains("screenshot") && text.contains("copy") && !text.contains("supervise"),
        "{text}"
    );
}

#[test]
fn supervise_reports_its_error_as_one_json_line() {
    let d = tempfile::tempdir().unwrap();
    let spec = r#"{"os":"ubuntu","persist":null,"hardware":{"cpus":1,"memory_mib":512,"cpu_name":null,"display":[800,600]},"network":"nat","headless":true}"#;
    let run = petri(d.path())
        .arg("supervise")
        .write_stdin(spec)
        .assert()
        .code(1);
    let v = json(&run.get_output().stdout);
    assert_eq!(v["error"]["code"], "missing_engine");
    assert!(run.get_output().stderr.is_empty());

    let run = petri(d.path())
        .arg("supervise")
        .write_stdin("hello")
        .assert()
        .code(1);
    assert_eq!(json(&run.get_output().stdout)["error"]["code"], "config");
}

#[test]
fn image_list_is_empty_json_array() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["image", "list", "--json"])
        .assert()
        .success()
        .stdout("[]\n");
    petri(d.path())
        .args(["image", "list"])
        .assert()
        .success()
        .stdout("No images are built.\n");
}

#[test]
fn a_windows_build_needs_the_license_accepted_first() {
    let d = tempfile::tempdir().unwrap();
    // Not a terminal, so nobody can be asked: nothing is downloaded and the
    // error says how to accept.
    let run = petri(d.path())
        .args(["image", "build", "windows11", "--json"])
        .assert()
        .code(1);
    let v = json(&run.get_output().stdout);
    assert_eq!(v["error"]["code"], "license_not_accepted");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--accept-license"),
        "{v}"
    );
    assert!(!d.path().join("images").exists(), "nothing was started");
}

#[test]
fn image_build_for_another_system_says_not_yet() {
    let d = tempfile::tempdir().unwrap();
    let run = petri(d.path())
        .args(["image", "build", "windowsxp", "--json"])
        .assert()
        .code(1);
    assert_eq!(
        json(&run.get_output().stdout)["error"]["code"],
        "unsupported"
    );
    petri(d.path())
        .args(["image", "build", "solaris"])
        .assert()
        .failure();
}

#[test]
fn image_build_without_engine_points_to_setup() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["image", "build", "ubuntu"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("petri setup"));
    assert!(!d.path().join("images").exists(), "nothing was downloaded");
}

#[test]
fn image_build_refuses_to_replace_an_image() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("images").join("ubuntu");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = r#"{"os":"ubuntu","release":"26.04","source_url":"https://example.com/u.img","source_sha256":"00","built_utc":"2026-12-07T10:00:00Z","firmware":"uefi","disk_bytes":3221225472,"idle_used_kb":614400}"#;
    std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    let run = petri(d.path())
        .args(["image", "build", "ubuntu", "--json"])
        .assert()
        .code(1);
    let v = json(&run.get_output().stdout);
    assert_eq!(v["error"]["code"], "image_exists");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("petri image remove ubuntu")
    );

    let list = petri(d.path())
        .args(["image", "list", "--json"])
        .assert()
        .success();
    assert_eq!(json(&list.get_output().stdout)[0]["os"], "ubuntu");
    let table = petri(d.path()).args(["image", "list"]).assert().success();
    let table = String::from_utf8(table.get_output().stdout.clone()).unwrap();
    assert_eq!(
        table,
        "OS      RELEASE  SIZE    IDLE MEMORY  BUILT\nubuntu  26.04    3.0 GB  600 MB       2026-12-07T10:00:00Z\n"
    );
}

#[test]
fn image_remove_deletes_and_then_finds_nothing() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("images").join("ubuntu");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("disk.qcow2"), "disk").unwrap();
    petri(d.path())
        .args(["image", "remove", "ubuntu", "--json"])
        .assert()
        .success()
        .stdout("{\"removed\":\"ubuntu\"}\n");
    assert!(!dir.exists());
    let run = petri(d.path())
        .args(["image", "remove", "ubuntu", "--json"])
        .assert()
        .code(1);
    assert_eq!(
        json(&run.get_output().stdout)["error"]["code"],
        "missing_image"
    );
}

#[test]
fn no_net_and_net_together_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    let out = petri(d.path())
        .args(["run", "ubuntu", "--no-net", "--net", "host"])
        .assert()
        .code(2);
    let text = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(
        text.contains("--no-net") && text.contains("--net"),
        "{text}"
    );
}

#[test]
fn net_takes_only_known_modes() {
    let d = tempfile::tempdir().unwrap();
    let out = petri(d.path())
        .args(["run", "ubuntu", "--net", "wifi"])
        .assert()
        .code(2);
    let text = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(text.contains("internet") && text.contains("host"), "{text}");
}

#[test]
fn image_build_accepts_quiet_flag() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["image", "build", "ubuntu", "--quiet"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("petri setup"));
}

#[test]
fn run_without_a_system_starts_the_default_one() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("settings.toml"),
        "default_system = \"windowsxp\"\n",
    )
    .unwrap();
    let run = petri(d.path()).args(["run", "--json"]).assert().code(1);
    let v = json(&run.get_output().stdout);
    assert_eq!(v["error"]["code"], "unsupported");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("windowsxp"),
        "{v}"
    );
}

#[test]
fn image_build_other_os_names_next_step() {
    let d = tempfile::tempdir().unwrap();
    petri(d.path())
        .args(["image", "build", "windowsxp"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("petri image build ubuntu"));
}
