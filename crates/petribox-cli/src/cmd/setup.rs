//! `petri setup`: checks that this PC can run sandboxes and installs what is missing.

use crate::output;
use petribox_core::Result;
use petribox_core::paths::DataPaths;
use petribox_engine_qemu::host_check;
use petribox_engine_qemu::locate::{self, QemuInstall, Whpx};
use serde::Serialize;
use std::io::{IsTerminal, Write};

const NEXT_INSTALL: &str = "Run `petri setup --yes` to download QEMU 11.1.0 (197 MB download, about 1.2 GB on disk) and install it.";
const NEXT_FEATURE: &str = "Run `petri setup --yes` to turn on the Windows Hypervisor Platform (a built-in Windows feature QEMU uses to run sandboxes at full speed), then restart Windows.";
const NEXT_RESTART: &str =
    "Restart Windows to finish turning on the Windows Hypervisor Platform feature.";
const ASK_INSTALL: &str =
    "Download QEMU 11.1.0 (197 MB download, about 1.2 GB on disk) and install it?";
const ASK_FEATURE: &str = "Turn on the Windows Hypervisor Platform? This built-in Windows feature lets QEMU run sandboxes at full speed. Windows will ask for administrator permission, and a restart is needed afterward.";

#[derive(clap::Args)]
pub struct Args {
    /// Install what is missing without asking first
    #[arg(long)]
    pub yes: bool,
    /// Print the result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Serialize, Debug, PartialEq)]
struct QemuInfo {
    dir: String,
    version: String,
}

/// What `petri setup` found. `next` lists what the user still has to do.
#[derive(Serialize, Debug, PartialEq)]
struct Report {
    qemu: Option<QemuInfo>,
    whpx: Option<&'static str>,
    ok: bool,
    next: Vec<String>,
}

impl Report {
    /// `feature_turned_on` says this run switched the Windows feature on,
    /// which takes effect after a restart.
    fn new(qemu: Option<&QemuInstall>, whpx: Option<&Whpx>, feature_turned_on: bool) -> Report {
        let mut next = Vec::new();
        if qemu.is_none() {
            next.push(NEXT_INSTALL.to_string());
        }
        let state = whpx.map(|whpx| match whpx {
            Whpx::Ok => "ok",
            Whpx::FeatureOff => {
                let step = if feature_turned_on {
                    NEXT_RESTART
                } else {
                    NEXT_FEATURE
                };
                next.push(step.to_string());
                "feature_off"
            }
            Whpx::Failed(said) => {
                next.push(format!(
                    "QEMU could not use the Windows Hypervisor Platform: {said}. \
                     If the feature was turned on a moment ago, restart Windows first."
                ));
                "failed"
            }
        });
        Report {
            qemu: qemu.map(|q| QemuInfo {
                dir: output::show_path(&q.dir),
                version: format!("{}.{}.{}", q.version.0, q.version.1, q.version.2),
            }),
            whpx: state,
            ok: next.is_empty(),
            next,
        }
    }

    fn text(&self) -> String {
        let mut text = match &self.qemu {
            Some(qemu) => format!("QEMU {}: {}\n", qemu.version, qemu.dir),
            None => "QEMU: not found\n".to_string(),
        };
        match self.whpx {
            Some("ok") => text.push_str("Windows Hypervisor Platform: on\n"),
            Some("feature_off") => text.push_str("Windows Hypervisor Platform: off\n"),
            Some(_) => text.push_str("Windows Hypervisor Platform: not working\n"),
            None => {}
        }
        if self.ok {
            text.push_str("This PC is ready for sandboxes.\n");
        } else {
            text.push_str("Next:\n");
            for step in &self.next {
                text.push_str(&format!("  {step}\n"));
            }
        }
        text
    }
}

pub(crate) fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

pub(crate) fn confirm(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok() && is_yes(&answer)
}

/// Shows the download as a percentage on one line, when someone is watching.
fn progress_printer() -> impl FnMut(u64, Option<u64>) {
    let watching = std::io::stderr().is_terminal();
    let mut shown = None;
    move |done, total| {
        let Some(total) = total.filter(|total| watching && *total > 0) else {
            return;
        };
        let percent = done.saturating_mul(100) / total;
        if shown != Some(percent) {
            shown = Some(percent);
            eprint!("\rDownloading QEMU: {percent}%");
            if done >= total {
                eprintln!();
            }
        }
    }
}

/// Returns whether this PC is ready.
pub fn run(args: &Args) -> Result<bool> {
    let paths = DataPaths::resolve(&|key| std::env::var(key).ok())?;
    paths.create_root()?;
    // With `--json` a program is reading, so nothing may be asked.
    let can_ask = !args.json && std::io::stdin().is_terminal();
    let allowed = |question: &str| args.yes || (can_ask && confirm(question));

    let mut qemu = host_check::find_qemu(&paths)?;
    if qemu.is_none() && allowed(ASK_INSTALL) {
        qemu = Some(locate::install_pinned(&paths, &mut progress_printer())?);
    }
    let whpx = qemu.as_ref().map(locate::check_whpx);
    let mut feature_turned_on = false;
    if whpx == Some(Whpx::FeatureOff) && allowed(ASK_FEATURE) {
        host_check::turn_on_whpx()?;
        feature_turned_on = true;
    }

    let report = Report::new(qemu.as_ref(), whpx.as_ref(), feature_turned_on);
    if args.json {
        output::print_json(&report);
    } else {
        print!("{}", report.text());
    }
    Ok(report.ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_question_names_the_pinned_size() {
        let size = format!("{} MB download", host_check::QEMU_DOWNLOAD_MB);
        assert!(ASK_INSTALL.contains(&size), "{ASK_INSTALL}");
        assert!(ASK_INSTALL.contains("1.2 GB on disk"), "{ASK_INSTALL}");
        assert!(ASK_INSTALL.contains(locate::pin::VERSION));
        assert!(NEXT_INSTALL.contains("1.2 GB on disk"), "{NEXT_INSTALL}");
        assert!(
            NEXT_FEATURE.contains("built-in Windows feature"),
            "{NEXT_FEATURE}"
        );
    }
    use serde_json::json;

    fn q() -> QemuInstall {
        QemuInstall {
            dir: "Q".into(),
            version: (11, 1, 0),
        }
    }

    #[test]
    fn missing_qemu_asks_for_the_install() {
        let r = Report::new(None, None, false);
        assert!(!r.ok && r.qemu.is_none() && r.whpx.is_none());
        assert_eq!(r.next, [NEXT_INSTALL]);
        assert_eq!(
            r.text(),
            format!("QEMU: not found\nNext:\n  {NEXT_INSTALL}\n")
        );
    }

    #[test]
    fn feature_off_asks_for_the_feature() {
        let r = Report::new(Some(&q()), Some(&Whpx::FeatureOff), false);
        assert!(!r.ok);
        assert_eq!(
            (r.whpx, r.next.as_slice()),
            (Some("feature_off"), [NEXT_FEATURE.to_string()].as_slice())
        );
        assert!(
            r.text().contains("Windows Hypervisor Platform: off\n"),
            "{}",
            r.text()
        );
    }

    #[test]
    fn a_feature_that_was_just_turned_on_needs_a_restart() {
        let r = Report::new(Some(&q()), Some(&Whpx::FeatureOff), true);
        assert!(!r.ok);
        assert_eq!(r.next, [NEXT_RESTART]);
    }

    #[test]
    fn a_failed_accelerator_shows_what_qemu_said() {
        let r = Report::new(Some(&q()), Some(&Whpx::Failed("boom".into())), false);
        assert!(!r.ok);
        assert_eq!(r.whpx, Some("failed"));
        assert!(r.next[0].starts_with("QEMU could not use the Windows Hypervisor Platform: boom."));
    }

    #[test]
    fn everything_in_place_is_ok() {
        let r = Report::new(Some(&q()), Some(&Whpx::Ok), false);
        assert!(r.ok && r.next.is_empty());
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"qemu": {"dir": "Q", "version": "11.1.0"}, "whpx": "ok", "ok": true, "next": []})
        );
        assert_eq!(
            r.text(),
            "QEMU 11.1.0: Q\nWindows Hypervisor Platform: on\nThis PC is ready for sandboxes.\n"
        );
    }

    #[test]
    fn only_a_clear_yes_counts() {
        for yes in ["y\n", "Y\r\n", " yes \n", "YES"] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for no in ["", "\n", "n\n", "yep\n", "no\n"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }
}
