//! Runs the real `vsb` binary against an empty data folder.

use std::path::Path;

/// `vsb` with a data folder of its own and no QEMU to be found anywhere.
fn vsb(home: &Path) -> assert_cmd::Command {
    let mut c = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("vsb"));
    c.env("VSB_HOME", home)
        .env("VSB_QEMU_DIR", home.join("none"))
        .env("ProgramFiles", home.join("none"))
        .env("PATH", "");
    c
}

#[test]
fn setup_reports_missing_qemu() {
    let d = tempfile::tempdir().unwrap();
    let out = vsb(d.path())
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
            "Run `vsb setup --yes` to download QEMU 11.1.0 (197 MB) and install it."
        ])
    );
}

#[test]
fn setup_in_plain_text_names_the_next_step() {
    let d = tempfile::tempdir().unwrap();
    let out = vsb(d.path())
        .arg("setup")
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("QEMU: not found"), "{text}");
    assert!(
        text.contains("  Run `vsb setup --yes` to download QEMU 11.1.0"),
        "{text}"
    );
}

#[test]
fn setup_does_not_install_when_nobody_can_answer() {
    // The test has no terminal, so setup may only report.
    let d = tempfile::tempdir().unwrap();
    vsb(d.path()).arg("setup").assert().code(1);
    assert!(!d.path().join("engines").exists());
}
