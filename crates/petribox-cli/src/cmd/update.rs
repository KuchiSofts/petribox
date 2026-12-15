//! `petri update`: installs a newer Petribox release after the user agrees.

use crate::cmd::setup::confirm;
use crate::output;
use petribox_core::paths::scrub;
use petribox_core::supervisor::lock_sandbox;
use petribox_core::text::for_terminal;
use petribox_core::update::{self, FILES, SIGNER_WORKFLOW};
use petribox_core::{Error, Result, fetch};
use serde_json::json;
use std::io::IsTerminal;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// The only thing the requests say about who asks.
const CLIENT: &str = concat!("petri/", env!("CARGO_PKG_VERSION"));

#[derive(clap::Args)]
pub struct Args {
    /// Only say whether a newer release is out
    #[arg(long)]
    check: bool,
    /// Install it without asking
    #[arg(long)]
    yes: bool,
    /// Do not check the build attestation with the GitHub CLI
    #[arg(long)]
    no_attestation: bool,
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

/// How the build attestation of the downloaded programs was checked.
#[derive(Debug, PartialEq, Eq)]
pub enum Attestation {
    Verified,
    /// The user asked to skip it.
    Skipped,
    /// The GitHub CLI is not installed, so only the checksums were checked.
    Unavailable,
}

/// Whether the attestation is checked or why not.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Check,
    Without(Attestation),
}

/// Most PCs have no GitHub CLI. The update still goes ahead there: every
/// file must match the release's SHA256SUMS, downloaded over HTTPS from the
/// Petribox release, and the result says the attestation was not checked.
fn attestation_plan(skip_asked: bool, have_gh: bool) -> Plan {
    match (skip_asked, have_gh) {
        (true, _) => Plan::Without(Attestation::Skipped),
        (false, true) => Plan::Check,
        (false, false) => Plan::Without(Attestation::Unavailable),
    }
}

impl Attestation {
    fn code(&self) -> &'static str {
        match self {
            Attestation::Verified => "verified",
            Attestation::Skipped => "skipped",
            Attestation::Unavailable => "unavailable",
        }
    }
}

pub fn run(args: &Args) -> Result<bool> {
    let reply = fetch::fetch_text_as(update::LATEST_URL, CLIENT).map_err(|e| {
        Error::Engine(format!(
            "could not read the latest release from GitHub ({e}). A 404 means no release is published yet"
        ))
    })?;
    let latest = update::parse_latest_tag(&reply).ok_or_else(|| {
        Error::Engine(
            "GitHub's answer about the latest release was not a plain vX.Y.Z release".into(),
        )
    })?;
    if !update::newer(CURRENT, &latest) {
        report(
            args.json,
            &latest,
            false,
            None,
            &format!("Petribox {CURRENT} is the newest version.\n"),
        );
        return Ok(true);
    }
    if args.check {
        let text = format!(
            "Petribox {latest} is out (you have {CURRENT}). Run `petri update` to install it.\n"
        );
        report(args.json, &latest, false, None, &text);
        return Ok(true);
    }

    let exe = std::env::current_exe().map_err(|e| Error::io("finding petri.exe", e))?;
    if update::is_dev_build(&exe) {
        return Err(Error::Engine(
            "this petri.exe was built from source; update it with git and cargo".into(),
        ));
    }
    let install = exe
        .parent()
        .ok_or_else(|| Error::Engine("petri.exe has no folder".into()))?;
    update::clean_old(install);
    if !args.yes {
        if args.json || !std::io::stdin().is_terminal() {
            return Err(Error::Engine(format!(
                "Petribox {latest} is out; add --yes to install it"
            )));
        }
        if !confirm(&format!(
            "Install Petribox {latest} in place of {CURRENT}? The programs in {} will be replaced.",
            output::show_path(install)
        )) {
            output::say("Nothing was changed.\n");
            return Ok(false);
        }
    }

    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::Engine(format!("could not watch for Ctrl+C: {e}")))?;

    let staging = update::staging_dir(install, &latest);
    std::fs::create_dir_all(&staging).map_err(|e| Error::io("making the update folder", e))?;
    // One update at a time. Only the update that holds the lock may remove
    // the folder.
    let lock = lock_sandbox(&staging, "Petribox (another `petri update` is running)")?;
    update::clean_stale_staging(install, &latest);
    let result = download_and_swap(args, &latest, install, &staging, &stop);
    drop(lock);
    // On a failure the folder stays: the programs that finished
    // downloading are not downloaded again next time.
    let (attestation, downloaded) = result?;
    let _ = std::fs::remove_dir_all(&staging);
    let mut text =
        format!("Updated Petribox to {latest}. Close and reopen the Petribox app if it is open.\n");
    if downloaded < FILES.len() {
        text.push_str(&format!(
            "{downloaded} of {} programs were downloaded; the others had not changed.\n",
            FILES.len()
        ));
    }
    match attestation {
        Attestation::Verified => {}
        Attestation::Skipped => {
            text.push_str("The build attestation was not checked, as asked.\n");
        }
        Attestation::Unavailable => text.push_str(
            "Every file matched the release checksums. The build attestation was not checked: install the GitHub CLI (https://cli.github.com/) to have it checked too.\n",
        ),
    }
    report(args.json, &latest, true, Some(&attestation), &text);
    Ok(true)
}

fn download_and_swap(
    args: &Args,
    tag: &str,
    install: &Path,
    staging: &Path,
    stop: &AtomicBool,
) -> Result<(Attestation, usize)> {
    let sums_url = update::asset_url(tag, "SHA256SUMS")
        .ok_or_else(|| Error::Engine(format!("{tag} is not a release version")))?;
    let sums = update::release_sums(&fetch::fetch_text_as(&sums_url, CLIENT)?)?;
    let todo = update::changed(install, &sums);
    let names: Vec<&str> = todo.iter().map(|(name, _)| *name).collect();
    let staged = update::stage(tag, &todo, staging, &progress_printer(todo.len()), stop);
    if std::io::stderr().is_terminal() && !todo.is_empty() {
        eprintln!();
    }
    staged?;
    let attestation = match attestation_plan(args.no_attestation, gh_signed_in()) {
        Plan::Check => {
            check_attestation(&attestation_targets(staging, install, &names), tag, stop)?
        }
        Plan::Without(why) => why,
    };
    if stop.load(Ordering::SeqCst) {
        return Err(Error::Cancelled);
    }
    update::swap(staging, install, &names)?;
    Ok((attestation, names.len()))
}

/// Where each program is attested: every one of them, the new ones where
/// they were downloaded and the unchanged ones where they are installed.
fn attestation_targets(
    staging: &Path,
    install: &Path,
    changed: &[&str],
) -> Vec<std::path::PathBuf> {
    FILES
        .iter()
        .map(|name| {
            let folder = if changed.contains(name) {
                staging
            } else {
                install
            };
            folder.join(name)
        })
        .collect()
}

fn gh() -> Option<std::path::PathBuf> {
    update::find_gh(std::env::var_os("PATH").as_deref())
}

/// `gh attestation verify` needs a signed-in GitHub CLI. One that is
/// installed but signed out counts as missing, so the update still goes
/// ahead with the checksums instead of failing every time.
fn gh_signed_in() -> bool {
    gh().is_some_and(|gh| {
        Command::new(gh)
            .args(["auth", "status"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// Asks the GitHub CLI to check that each program was built by the Petribox
/// release workflow from the tag being installed.
fn check_attestation(
    files: &[std::path::PathBuf],
    tag: &str,
    stop: &AtomicBool,
) -> Result<Attestation> {
    let gh = gh().ok_or_else(|| Error::Engine("the GitHub CLI (gh) is not on PATH".into()))?;
    // One at a time: `gh` runs side by side fail on their shared trust
    // cache ("public good verifier is not available").
    for file in files {
        let output = Command::new(&gh)
            .args(attestation_args(file, tag))
            .stdin(std::process::Stdio::null())
            .output();
        if stop.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let output = output.map_err(|e| Error::io("running the GitHub CLI", e))?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr);
            let said = said
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("");
            return Err(Error::Engine(format!(
                "`gh attestation verify` failed for {name}, so nothing was changed: {}. If gh is not signed in, run `gh auth login` and try again.",
                for_terminal(&scrub(said.trim()))
            )));
        }
    }
    Ok(Attestation::Verified)
}

fn attestation_args(file: &Path, tag: &str) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["attestation".into(), "verify".into()];
    args.push(file.into());
    let source_ref = format!("refs/tags/{tag}");
    for arg in [
        "--repo",
        update::REPO,
        "--signer-workflow",
        SIGNER_WORKFLOW,
        "--source-ref",
        &source_ref,
        "--deny-self-hosted-runners",
    ] {
        args.push(arg.into());
    }
    args
}

fn report(json: bool, latest: &str, updated: bool, attestation: Option<&Attestation>, text: &str) {
    if json {
        output::print_json(&json!({
            "current": CURRENT,
            "latest": latest,
            "updated": updated,
            "attestation": attestation.map(Attestation::code),
        }));
    } else {
        output::say(text);
    }
}

/// Shows the downloads, which run side by side, as one percentage on one
/// line, when someone is watching.
fn progress_printer(jobs: usize) -> impl Fn(&str, u64, Option<u64>) + Sync {
    let watching = std::io::stderr().is_terminal();
    let state = std::sync::Mutex::new((
        std::collections::BTreeMap::<String, (u64, u64)>::new(),
        None::<u64>,
    ));
    move |name, done, total| {
        let Some(total) = total.filter(|total| watching && *total > 0) else {
            return;
        };
        let Ok(mut state) = state.lock() else {
            return;
        };
        let (files, shown) = &mut *state;
        files.insert(name.to_string(), (done, total));
        // Until every download has its size, the sum would jump around.
        if files.len() < jobs {
            return;
        }
        let (done, total) = files
            .values()
            .fold((0u64, 0u64), |(d, t), (done, total)| (d + done, t + total));
        let percent = combined_percent(done, total);
        if *shown != Some(percent) {
            *shown = Some(percent);
            eprint!("\rDownloading the update: {percent}%   ");
        }
    }
}

fn combined_percent(done: u64, total: u64) -> u64 {
    (done.saturating_mul(100) / total.max(1)).min(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Most PCs have no GitHub CLI; the update must still work there, with
    /// the checksums, and say that the attestation was not checked.
    #[test]
    fn without_the_github_cli_the_update_still_goes_ahead() {
        assert_eq!(attestation_plan(false, true), Plan::Check);
        assert_eq!(
            attestation_plan(false, false),
            Plan::Without(Attestation::Unavailable)
        );
        assert_eq!(
            attestation_plan(true, true),
            Plan::Without(Attestation::Skipped)
        );
        assert_eq!(Attestation::Unavailable.code(), "unavailable");
    }

    #[test]
    fn every_program_is_attested_where_it_will_be_used() {
        let staging = Path::new("S");
        let install = Path::new("I");
        let files = attestation_targets(staging, install, &["petri.exe", "petribox-agent"]);
        assert_eq!(
            files,
            [
                install.join("Petribox.exe"),
                staging.join("petri.exe"),
                staging.join("petribox-agent"),
                install.join("petribox-agent.exe"),
            ]
        );
    }

    #[test]
    fn downloads_side_by_side_show_one_percentage() {
        assert_eq!(combined_percent(0, 0), 0);
        assert_eq!(combined_percent(50, 200), 25);
        assert_eq!(combined_percent(200, 200), 100);
        assert_eq!(combined_percent(250, 200), 100, "never past 100");
    }

    #[test]
    fn the_attestation_must_come_from_the_release_workflow() {
        let args = attestation_args(
            Path::new(r"D:\Tools\Petribox\.update-v0.2.0\petri.exe"),
            "v0.2.0",
        );
        let args: Vec<_> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "attestation",
                "verify",
                r"D:\Tools\Petribox\.update-v0.2.0\petri.exe",
                "--repo",
                "KuchiSofts/petribox",
                "--signer-workflow",
                "KuchiSofts/petribox/.github/workflows/release.yml",
                "--source-ref",
                "refs/tags/v0.2.0",
                "--deny-self-hosted-runners",
            ]
        );
    }
}
