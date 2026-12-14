//! The notice that a newer Petribox is out. Once a day at most, and only when
//! the settings allow it, the app asks GitHub for the latest release. The
//! request carries no data about the user or this PC.

use crate::session::petri_near;
use crate::settings::Settings;
use eframe::egui;
use petribox_core::paths::scrub;
use petribox_core::text::for_terminal;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

/// The latest published release. Drafts and pre-releases are never here.
pub use petribox_core::update::LATEST_URL;
/// Release pages are only ever opened from here.
pub const RELEASES: &str = "https://github.com/KuchiSofts/petribox/releases/";
const DAY_S: u64 = 24 * 60 * 60;
/// The only thing the request says about who asks.
const CLIENT: &str = concat!("Petribox/", env!("CARGO_PKG_VERSION"));

/// A release newer than this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub url: String,
}

pub use petribox_core::update::newer;

/// A check is due: none yet, or the last one was a day ago or more.
pub fn due(last: Option<u64>, now: u64) -> bool {
    match last {
        None => true,
        // A clock set back counts as due, so checks never stop for good.
        Some(last) if last > now => true,
        Some(last) => now - last >= DAY_S,
    }
}

/// The tag and release page of GitHub's answer, or `None` for anything
/// unexpected. The URL is always built from the validated `tag_name` rather
/// than trusting `html_url` from the network response.
pub fn parse_latest(json: &str) -> Option<(String, String)> {
    let tag = petribox_core::update::parse_latest_tag(json)?;
    let url = format!("{RELEASES}tag/{tag}");
    Some((tag, url))
}

/// The settings allow a check and one is due.
pub fn should_check(settings: &Settings, now: u64) -> bool {
    settings.check_updates && due(settings.last_update_check, now)
}

/// Arguments passed to `petri` next to `Petribox.exe` to install an update.
pub const UPDATE_ARGS: [&str; 3] = ["update", "--yes", "--json"];

/// Result of running `petri update --yes --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// A newer release was installed; the user must restart Petribox to use it.
    Updated { latest: String },
    /// Already on the newest release.
    UpToDate { current: String },
    /// The update failed or could not start; the message is ready to show as-is.
    Failed(String),
}

/// Parses the JSON output (or fallback stderr/stdout) of `petri update --yes --json`.
pub fn parse_install_output(stdout: &str, stderr: &str, success: bool) -> InstallOutcome {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout.trim()) {
        if let Some(msg) = value["error"]["message"].as_str() {
            let clean = for_terminal(&scrub(msg.trim()));
            if !clean.is_empty() {
                return InstallOutcome::Failed(clean);
            }
        }
        if let Some(updated) = value["updated"].as_bool() {
            if updated && let Some(latest) = value["latest"].as_str() {
                return InstallOutcome::Updated {
                    latest: for_terminal(latest.trim()),
                };
            }
            if !updated && let Some(current) = value["current"].as_str() {
                return InstallOutcome::UpToDate {
                    current: for_terminal(current.trim()),
                };
            }
        }
    }
    let fallback = stdout
        .lines()
        .chain(stderr.lines())
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| for_terminal(&scrub(line)))
        .filter(|line| !line.is_empty());
    let message = fallback.unwrap_or_else(|| {
        if success {
            "The update did not return a readable result.".into()
        } else {
            "The update did not finish.".into()
        }
    });
    InstallOutcome::Failed(message)
}

/// Returns `(clear_update_banner, notice_text)` for an update install outcome.
pub fn install_notice(outcome: &InstallOutcome) -> (bool, String) {
    match outcome {
        InstallOutcome::Updated { latest } => (
            true,
            format!(
                "Updated Petribox to {latest}. Close and reopen the Petribox app to use the new version."
            ),
        ),
        InstallOutcome::UpToDate { current } => {
            (true, format!("Petribox v{current} is already up to date."))
        }
        InstallOutcome::Failed(message) => (false, message.clone()),
    }
}

/// Drops a release the app has just installed, so a check that answers late
/// does not offer it again.
pub fn still_new(found: Option<Release>, installed: Option<&str>) -> Option<Release> {
    found.filter(|release| Some(release.tag.as_str()) != installed)
}

/// How long an update may take before it is stopped. The programs are about
/// 30 MB, so this is only reached when the network hangs.
const INSTALL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Starts the Petribox app again, from the same place: after an update that
/// is the new program.
pub fn restart() -> std::io::Result<()> {
    Command::new(std::env::current_exe()?).spawn().map(drop)
}

/// Runs `petri update --yes --json` next to `Petribox.exe` on a worker thread.
pub fn install(ctx: egui::Context) -> Receiver<InstallOutcome> {
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("petribox-update-install".into())
        .spawn({
            let tx = tx.clone();
            move || {
                let outcome = run_install();
                let _ = tx.send(outcome);
                ctx.request_repaint();
            }
        });
    if let Err(e) = spawned {
        let _ = tx.send(InstallOutcome::Failed(format!(
            "Could not start the update: {}",
            scrub(&e.to_string())
        )));
    }
    rx
}

fn run_install() -> InstallOutcome {
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => {
            return InstallOutcome::Failed(format!(
                "Could not find Petribox.exe: {}",
                scrub(&e.to_string())
            ));
        }
    };
    let petri = match petri_near(&exe) {
        Ok(path) => path,
        Err(e) => return InstallOutcome::Failed(scrub(&e.to_string())),
    };
    let mut cmd = Command::new(&petri);
    cmd.args(UPDATE_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return InstallOutcome::Failed(format!(
                "Could not run petri update: {}",
                scrub(&e.to_string())
            ));
        }
    };
    // Read both pipes on their own threads so a full pipe never stalls petri.
    let read = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let out = read(child.stdout.take().map(|p| Box::new(p) as _));
    let err = read(child.stderr.take().map(|p| Box::new(p) as _));
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < INSTALL_DEADLINE => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    match status {
        Some(status) => parse_install_output(&stdout, &stderr, status.success()),
        None => InstallOutcome::Failed(
            "The update took more than 15 minutes, so it was stopped. Check the network and try again."
                .into(),
        ),
    }
}

/// Asks GitHub on a worker thread; the answer is a newer release or nothing.
pub fn start(ctx: egui::Context) -> Receiver<Option<Release>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let found = petribox_core::fetch::fetch_text_as(LATEST_URL, CLIENT)
            .ok()
            .and_then(|json| parse_latest(&json))
            .filter(|(tag, _)| newer(env!("CARGO_PKG_VERSION"), tag))
            .map(|(tag, url)| Release { tag, url });
        let _ = tx.send(found);
        ctx.request_repaint();
    });
    rx
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_late_check_does_not_offer_the_update_just_installed() {
        let found = Some(Release {
            tag: "v0.2.0".into(),
            url: "u".into(),
        });
        assert_eq!(still_new(found.clone(), Some("v0.2.0")), None);
        assert_eq!(still_new(found.clone(), Some("v0.1.9")), found);
        assert_eq!(still_new(found.clone(), None), found);
    }

    use super::*;

    fn reply(tag: &str, url: &str) -> String {
        serde_json::json!({ "tag_name": tag, "html_url": url, "draft": false, "prerelease": false })
            .to_string()
    }

    #[test]
    fn a_newer_tag_is_noticed() {
        assert!(newer("0.1.0", "v0.2.0"));
        assert!(newer("0.1.9", "v0.1.10"), "numbers, not text");
        assert!(newer("0.9.3", "1.0.0"), "the v is optional");
        assert!(newer("1.2.3", "v1.2.4"));
    }

    #[test]
    fn the_same_or_older_tag_is_not() {
        assert!(!newer("0.2.0", "v0.2.0"));
        assert!(!newer("0.2.0", "v0.1.99"));
        assert!(!newer("1.0.0", "v0.9.9"));
        assert!(!newer("0.1.0", "v0.2.0-rc1"), "a pre-release tag");
        assert!(!newer("0.1.0", "v0.2"), "not x.y.z");
        assert!(!newer("0.1.0", "latest"));
        assert!(!newer("0.1.0", ""));
    }

    #[test]
    fn checks_happen_at_most_once_a_day() {
        let now = 1_797_000_000;
        assert!(due(None, now));
        assert!(!due(Some(now - DAY_S + 1), now));
        assert!(due(Some(now - DAY_S), now));
        assert!(
            due(Some(now + 3 * DAY_S), now),
            "a clock set back does not stop checks"
        );
    }

    #[test]
    fn release_url_is_always_built_from_the_tag() {
        let expected = "https://github.com/KuchiSofts/petribox/releases/tag/v0.2.0";
        for supplied in [
            expected,
            "https://github.com/someone/petribox/releases/tag/v0.2.0",
            "http://evil.example/petribox",
            "https://github.com/KuchiSofts/petribox/releases/../../../evil",
            "https://github.com/KuchiSofts/petribox/releases/tag/v0.2.0 calc.exe",
        ] {
            assert_eq!(
                parse_latest(&reply("v0.2.0", supplied)),
                Some(("v0.2.0".into(), expected.into())),
                "must ignore supplied html_url {supplied}"
            );
        }
        // Missing html_url still works because only the validated tag is trusted.
        assert_eq!(
            parse_latest(r#"{"tag_name":"v0.2.0","draft":false,"prerelease":false}"#),
            Some(("v0.2.0".into(), expected.into()))
        );
    }

    #[test]
    fn a_garbage_reply_is_ignored() {
        let good = "https://github.com/KuchiSofts/petribox/releases/tag/v0.2.0";
        for bad in [
            String::new(),
            "{".into(),
            "[]".into(),
            r#"{"message":"API rate limit exceeded"}"#.into(),
            serde_json::json!({ "tag_name": 2, "html_url": good }).to_string(),
            reply(&"9".repeat(100), good),
            reply("v0.2.0\u{202e}", good),
            serde_json::json!({ "tag_name": "v0.2.0", "html_url": good, "draft": true })
                .to_string(),
            serde_json::json!({ "tag_name": "v0.2.0", "html_url": good, "prerelease": true })
                .to_string(),
        ] {
            assert_eq!(parse_latest(&bad), None, "{bad}");
        }
    }

    #[test]
    fn the_check_is_off_when_settings_say_so() {
        let now = 1_797_000_000;
        assert!(should_check(&Settings::default(), now));
        let off = Settings {
            check_updates: false,
            ..Settings::default()
        };
        assert!(!should_check(&off, now));
        let recent = Settings {
            last_update_check: Some(now - 60),
            ..Settings::default()
        };
        assert!(!should_check(&recent, now));
    }

    #[test]
    fn update_command_passes_yes_and_json() {
        assert_eq!(UPDATE_ARGS, ["update", "--yes", "--json"]);
    }

    #[test]
    fn parse_install_output_handles_updated_up_to_date_and_errors() {
        let updated =
            r#"{"current":"0.1.0","latest":"v0.2.0","updated":true,"attestation":"verified"}"#;
        let outcome = parse_install_output(updated, "", true);
        assert_eq!(
            outcome,
            InstallOutcome::Updated {
                latest: "v0.2.0".into(),
            }
        );
        let (clear, msg) = install_notice(&outcome);
        assert!(clear);
        assert!(msg.contains("v0.2.0"), "{msg}");
        assert!(msg.contains("Close and reopen"), "{msg}");

        let same = r#"{"current":"0.1.0","latest":"v0.1.0","updated":false,"attestation":null}"#;
        let outcome = parse_install_output(same, "", true);
        assert_eq!(
            outcome,
            InstallOutcome::UpToDate {
                current: "0.1.0".into(),
            }
        );
        let (clear, msg) = install_notice(&outcome);
        assert!(clear);
        assert!(msg.contains("up to date"), "{msg}");

        let no_gh = "the GitHub CLI (gh) is needed to check that Petribox v0.2.0 was built by its release workflow. Install it from https://cli.github.com/ and try again, or add --no-attestation to install with only the checksum check";
        let err_json = serde_json::json!({
            "error": { "code": "engine", "message": no_gh }
        })
        .to_string();
        let outcome = parse_install_output(&err_json, "", false);
        assert_eq!(outcome, InstallOutcome::Failed(no_gh.into()));
        let (clear, msg) = install_notice(&outcome);
        assert!(!clear, "keep banner visible when update fails");
        assert_eq!(msg, no_gh, "missing gh message must be shown as-is");

        let noisy = parse_install_output("", "\x1bnetwork\u{202e} error\n", false);
        assert_eq!(noisy, InstallOutcome::Failed("network error".into()));
    }
}
