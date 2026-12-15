//! Updates from GitHub releases. Only the Petribox repository is asked, only
//! a newer plain `vX.Y.Z` release is taken, and every file is checked against
//! the release's `SHA256SUMS` before it is used. Nothing is unpacked: the
//! release has each program as its own file.

use crate::fetch::{self, Digest};
use crate::{Error, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub const REPO: &str = "KuchiSofts/petribox";
/// The latest published release. Drafts and pre-releases are never here.
pub const LATEST_URL: &str = "https://api.github.com/repos/KuchiSofts/petribox/releases/latest";
/// The workflow that builds and attests releases.
pub const SIGNER_WORKFLOW: &str = "KuchiSofts/petribox/.github/workflows/release.yml";
const DOWNLOADS: &str = "https://github.com/KuchiSofts/petribox/releases/download/";
/// The programs an update replaces, all next to `petri.exe`.
pub const FILES: [&str; 4] = [
    "Petribox.exe",
    "petri.exe",
    "petribox-agent",
    "petribox-agent.exe",
];
const OLD: &str = ".old";
/// The lock file `petri update` keeps in its download folder.
const LOCK: &str = "lock";

/// `x.y.z`, with an optional leading `v`; nothing else.
pub fn version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.strip_prefix('v').unwrap_or(text);
    let mut parts = text.split('.').map(|p| {
        (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse::<u64>().ok())
            .flatten()
    });
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

/// `latest_tag` (with or without a leading `v`) is a newer version than
/// `current`. A tag that is not plain `x.y.z` never is.
pub fn newer(current: &str, latest_tag: &str) -> bool {
    match (version(current), version(latest_tag)) {
        (Some(now), Some(latest)) => latest > now,
        _ => false,
    }
}

/// The tag of GitHub's answer for the latest release, or `None` for a draft,
/// a pre-release or anything unexpected.
pub fn parse_latest_tag(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let flag = |key: &str| value.get(key).and_then(serde_json::Value::as_bool);
    if flag("draft") == Some(true) || flag("prerelease") == Some(true) {
        return None;
    }
    let tag = value.get("tag_name")?.as_str()?;
    version(tag)?;
    Some(tag.to_string())
}

/// Where a release file is downloaded from. `None` unless `tag` is a plain
/// version and `name` is one of [`FILES`] or `SHA256SUMS`.
pub fn asset_url(tag: &str, name: &str) -> Option<String> {
    version(tag)?;
    (name == "SHA256SUMS" || FILES.contains(&name)).then(|| format!("{DOWNLOADS}{tag}/{name}"))
}

/// The SHA-256 of every program in [`FILES`], from a release's `SHA256SUMS`.
/// A missing program or a checksum that is not 64 hex digits is an error.
pub fn release_sums(text: &str) -> Result<Vec<(&'static str, String)>> {
    FILES
        .iter()
        .map(|&name| {
            fetch::parse_sums(text, name)
                .filter(|hex| hex.len() == 64)
                .map(|hex| (name, hex))
                .ok_or_else(|| {
                    Error::Engine(format!(
                        "the release's checksum list has no valid entry for {name}"
                    ))
                })
        })
        .collect()
}

/// A program built by cargo, somewhere under a `target` folder. It never
/// replaces itself with a release.
pub fn is_dev_build(exe: &Path) -> bool {
    exe.ancestors()
        .skip(1)
        .any(|dir| dir.file_name().is_some_and(|name| name == "target"))
}

fn old_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{OLD}"))
}

/// Removes the programs the last update set aside. One that is still running
/// stays until the next time.
pub fn clean_old(dir: &Path) {
    for name in FILES {
        let _ = fs::remove_file(old_path(dir, name));
    }
}

/// The GitHub CLI program on `path` (the value of `PATH`). Only absolute
/// folders count: a relative one points into whatever folder petri was
/// started from, where anyone could have left a `gh.exe`.
pub fn find_gh(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let program = if cfg!(windows) { "gh.exe" } else { "gh" };
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// The folder an update downloads into, next to the programs.
pub fn staging_dir(install: &Path, tag: &str) -> PathBuf {
    install.join(format!(".update-{tag}"))
}

/// Removes the folders that updates to other versions left behind. The one
/// for `tag` stays: the programs that finished downloading there are not
/// downloaded again. Only a real folder with an update's lock file in it is
/// removed, and not while another update holds that lock.
pub fn clean_stale_staging(install: &Path, tag: &str) {
    let keep = staging_dir(install, tag);
    let Ok(entries) = fs::read_dir(install) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_update = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(".update-"))
            .is_some_and(|tag| version(tag).is_some());
        // file_type does not follow a link or junction out of the folder.
        let real_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_update || !real_dir || path == keep || !path.join(LOCK).is_file() {
            continue;
        }
        if let Ok(lock) = crate::supervisor::lock_sandbox(&path, "an update") {
            drop(lock);
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// The programs of the release that differ from those installed in
/// `install`, or are missing there. Only these are downloaded and replaced.
pub fn changed(install: &Path, sums: &[(&'static str, String)]) -> Vec<(&'static str, String)> {
    sums.iter()
        .filter(|(name, hex)| {
            fetch::sha256_file(&install.join(name))
                .map_or(true, |have| !have.eq_ignore_ascii_case(hex))
        })
        .cloned()
        .collect()
}

/// Downloads the programs in `sums` into `staging`, all at once, each checked
/// against its sum before it is kept. One already there and checked is not
/// downloaded again.
pub fn stage(
    tag: &str,
    sums: &[(&'static str, String)],
    staging: &Path,
    progress: &(dyn Fn(&str, u64, Option<u64>) + Sync),
    cancel: &AtomicBool,
) -> Result<()> {
    fs::create_dir_all(staging).map_err(|e| Error::io("making the update folder", e))?;
    let one = |name: &str, hex: &str| -> Result<()> {
        let url = asset_url(tag, name)
            .ok_or_else(|| Error::Engine(format!("{tag} is not a release version")))?;
        fetch::download_verified_until(
            &url,
            &Digest::Sha256(hex.to_string()),
            &staging.join(name),
            &mut |done, total| progress(name, done, total),
            cancel,
        )
    };
    std::thread::scope(|scope| {
        let jobs: Vec<_> = sums
            .iter()
            .map(|(name, hex)| scope.spawn(move || one(name, hex)))
            .collect();
        let mut first = Ok(());
        for job in jobs {
            let result = job
                .join()
                .unwrap_or_else(|_| Err(Error::Engine("a download stopped unexpectedly".into())));
            if first.is_ok() {
                first = result;
            }
        }
        first
    })
}

/// Puts the programs `names` from `staging` in place of those in `install`.
/// Each current program is renamed to `<name>.old` first, which Windows
/// allows while it runs. If any step fails, every file moved so far goes back.
pub fn swap(staging: &Path, install: &Path, names: &[&str]) -> Result<()> {
    clean_old(install);
    if let Some(name) = names.iter().find(|name| old_path(install, name).exists()) {
        return Err(Error::Engine(format!(
            "{name}{OLD} from the last update is still in use. Close the Petribox app and the sandboxes started before that update, then try again"
        )));
    }
    let mut done: Vec<(&str, bool)> = Vec::new();
    for &name in names {
        let target = install.join(name);
        let had_old = target.exists();
        let step = (|| {
            if had_old {
                fs::rename(&target, old_path(install, name))?;
            }
            fs::rename(staging.join(name), &target).inspect_err(|_| {
                if had_old {
                    let _ = fs::rename(old_path(install, name), &target);
                }
            })
        })();
        if let Err(e) = step {
            roll_back(staging, install, &done);
            return Err(Error::io(format!("putting the new {name} in place"), e));
        }
        done.push((name, had_old));
    }
    Ok(())
}

fn roll_back(staging: &Path, install: &Path, done: &[(&str, bool)]) {
    for &(name, had_old) in done.iter().rev() {
        let target = install.join(name);
        let _ = fs::rename(&target, staging.join(name));
        if had_old {
            let _ = fs::rename(old_path(install, name), &target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sums_text() -> String {
        FILES
            .iter()
            .enumerate()
            .map(|(i, name)| format!("{}  {name}\n", format!("{i:x}").repeat(64)))
            .collect()
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("0.1.9", "v0.1.10"));
        assert!(newer("0.9.3", "1.0.0"));
        assert!(!newer("0.2.0", "v0.2.0"));
        assert!(!newer("1.0.0", "v0.9.9"));
        assert!(!newer("0.1.0", "v0.2.0-rc1"));
        assert!(!newer("0.1.0", "v0.2"));
        assert!(!newer("0.1.0", &"9".repeat(12)));
    }

    #[test]
    fn only_a_published_plain_tag_is_taken() {
        let reply = |tag: &str, draft: bool, pre: bool| {
            serde_json::json!({ "tag_name": tag, "draft": draft, "prerelease": pre }).to_string()
        };
        assert_eq!(
            parse_latest_tag(&reply("v0.2.0", false, false)),
            Some("v0.2.0".into())
        );
        assert_eq!(parse_latest_tag(&reply("v0.2.0", true, false)), None);
        assert_eq!(parse_latest_tag(&reply("v0.2.0", false, true)), None);
        assert_eq!(parse_latest_tag(&reply("v0.2.0/../x", false, false)), None);
        assert_eq!(parse_latest_tag("{"), None);
    }

    #[test]
    fn downloads_come_only_from_the_petribox_releases() {
        assert_eq!(
            asset_url("v0.2.0", "petri.exe").as_deref(),
            Some("https://github.com/KuchiSofts/petribox/releases/download/v0.2.0/petri.exe")
        );
        assert!(asset_url("v0.2.0", "SHA256SUMS").is_some());
        assert_eq!(asset_url("v0.2.0/../../evil", "petri.exe"), None);
        assert_eq!(asset_url("v0.2.0", "evil.exe"), None);
        assert_eq!(asset_url("v0.2.0", "../petri.exe"), None);
    }

    #[test]
    fn every_program_needs_a_checksum() {
        let sums = release_sums(&sums_text()).unwrap();
        assert_eq!(sums.len(), FILES.len());
        assert_eq!(sums[1], ("petri.exe", "1".repeat(64)));

        let missing: String = sums_text()
            .lines()
            .filter(|line| !line.ends_with(" petri.exe"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(release_sums(&missing).is_err());
        let windows = format!(
            "{}  petribox-v0.2.0-windows-x64.zip\r\n{}",
            "f".repeat(64),
            sums_text().replace('\n', "\r\n")
        );
        assert_eq!(release_sums(&windows).unwrap(), sums, "the release list");
        let short = sums_text().replace(&"1".repeat(64), "11");
        assert!(release_sums(&short).is_err(), "not a SHA-256");
    }

    #[test]
    fn gh_is_found_only_in_absolute_folders() {
        let root = tempfile::tempdir().unwrap();
        let program = if cfg!(windows) { "gh.exe" } else { "gh" };
        let real = root.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join(program), "").unwrap();
        let path = std::env::join_paths([PathBuf::from("."), real.clone()]).unwrap();
        assert_eq!(find_gh(Some(&path)), Some(real.join(program)));

        let planted = std::env::join_paths([PathBuf::from("."), PathBuf::from("bin")]).unwrap();
        assert_eq!(
            find_gh(Some(&planted)),
            None,
            "relative folders are skipped"
        );
        assert_eq!(find_gh(None), None);
    }

    #[test]
    fn a_cargo_build_never_updates_itself() {
        assert!(is_dev_build(Path::new(
            r"J:\src\petribox\target\release\petri.exe"
        )));
        assert!(is_dev_build(Path::new(
            r"J:\src\petribox\target\debug\deps\petri.exe"
        )));
        assert!(!is_dev_build(Path::new(r"D:\Tools\Petribox\petri.exe")));
        assert!(!is_dev_build(Path::new(r"D:\target-practice\petri.exe")));
    }

    fn write_all(dir: &Path, text: &str) {
        fs::create_dir_all(dir).unwrap();
        for name in FILES {
            fs::write(dir.join(name), format!("{text} {name}")).unwrap();
        }
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_swap_puts_the_new_programs_in_place_and_keeps_the_old_aside() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        let staging = staging_dir(&install, "v0.2.0");
        write_all(&install, "old");
        write_all(&staging, "new");

        swap(&staging, &install, &FILES).unwrap();

        for name in FILES {
            assert_eq!(read(&install.join(name)), format!("new {name}"));
            assert_eq!(read(&old_path(&install, name)), format!("old {name}"));
        }
        clean_old(&install);
        assert!(FILES.iter().all(|name| !old_path(&install, name).exists()));
    }

    #[test]
    fn a_failed_swap_leaves_the_old_programs_working() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        let staging = staging_dir(&install, "v0.2.0");
        write_all(&install, "old");
        write_all(&staging, "new");
        // The third program never arrived.
        fs::remove_file(staging.join(FILES[2])).unwrap();

        assert!(swap(&staging, &install, &FILES).is_err());

        for name in FILES {
            assert_eq!(read(&install.join(name)), format!("old {name}"), "{name}");
            assert!(!old_path(&install, name).exists(), "{name}");
        }
        assert_eq!(read(&staging.join(FILES[0])), format!("new {}", FILES[0]));
    }

    #[test]
    fn a_program_still_running_from_the_last_update_stops_the_swap_first() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        let staging = staging_dir(&install, "v0.2.0");
        write_all(&install, "old");
        write_all(&staging, "new");
        // Something that cannot be removed, as a program that still runs.
        fs::create_dir_all(old_path(&install, "petri.exe").join("busy")).unwrap();

        let error = swap(&staging, &install, &FILES).unwrap_err().to_string();

        assert!(error.contains("petri.exe.old"), "{error}");
        for name in FILES {
            assert_eq!(read(&install.join(name)), format!("old {name}"), "{name}");
            assert_eq!(read(&staging.join(name)), format!("new {name}"), "{name}");
        }
    }

    #[test]
    fn a_program_that_was_not_installed_yet_is_added() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        let staging = staging_dir(&install, "v0.2.0");
        write_all(&install, "old");
        fs::remove_file(install.join("petribox-agent")).unwrap();
        write_all(&staging, "new");

        swap(&staging, &install, &FILES).unwrap();

        assert_eq!(read(&install.join("petribox-agent")), "new petribox-agent");
        assert!(!old_path(&install, "petribox-agent").exists());
    }

    fn sum_of(path: &Path) -> String {
        fetch::sha256_file(path).unwrap()
    }

    #[test]
    fn only_programs_that_differ_from_the_release_are_downloaded() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        write_all(&install, "old");
        fs::remove_file(install.join("petribox-agent")).unwrap();
        // The release has the same petri.exe as the one installed.
        let sums: Vec<(&'static str, String)> = FILES
            .iter()
            .map(|&name| match name {
                "petri.exe" => (name, sum_of(&install.join(name))),
                _ => (name, "a".repeat(64)),
            })
            .collect();

        let names: Vec<&str> = changed(&install, &sums).iter().map(|(n, _)| *n).collect();

        assert_eq!(
            names,
            ["Petribox.exe", "petribox-agent", "petribox-agent.exe"]
        );
    }

    #[test]
    fn a_swap_leaves_unchanged_programs_alone() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        let staging = staging_dir(&install, "v0.2.0");
        write_all(&install, "old");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("petri.exe"), "new petri.exe").unwrap();

        swap(&staging, &install, &["petri.exe"]).unwrap();

        assert_eq!(read(&install.join("petri.exe")), "new petri.exe");
        assert_eq!(read(&old_path(&install, "petri.exe")), "old petri.exe");
        for name in FILES.iter().filter(|n| **n != "petri.exe") {
            assert_eq!(read(&install.join(name)), format!("old {name}"));
            assert!(!old_path(&install, name).exists(), "{name}");
        }
    }

    #[test]
    fn programs_already_downloaded_are_not_downloaded_again() {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join(".update-v0.2.0");
        write_all(&staging, "new");
        let sums: Vec<(&'static str, String)> = FILES
            .iter()
            .map(|&name| (name, sum_of(&staging.join(name))))
            .collect();
        let asked = std::sync::Mutex::new(Vec::new());

        // No network here: every file is already in place and checked.
        stage(
            "v0.2.0",
            &sums,
            &staging,
            &|name, _, _| asked.lock().unwrap().push(name.to_string()),
            &AtomicBool::new(false),
        )
        .unwrap();

        assert!(asked.lock().unwrap().is_empty());
    }

    #[test]
    fn folders_of_other_updates_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("app");
        write_all(&install, "old");
        let older = staging_dir(&install, "v0.1.9");
        let current = staging_dir(&install, "v0.2.0");
        write_all(&older, "half");
        write_all(&current, "half");
        let other = install.join(".updates-notes");
        fs::create_dir_all(&other).unwrap();
        // Not left by an update: there is no lock file in it.
        let foreign = install.join(".update-v0.1.0");
        fs::create_dir_all(&foreign).unwrap();
        fs::File::create(older.join("lock")).unwrap();
        // Another update is still using this one.
        let busy = staging_dir(&install, "v0.1.8");
        fs::create_dir_all(&busy).unwrap();
        let held = crate::supervisor::lock_sandbox(&busy, "test").unwrap();
        assert!(busy.join(LOCK).is_file(), "the name of the lock file");

        clean_stale_staging(&install, "v0.2.0");

        assert!(!older.exists());
        assert!(foreign.exists(), "no lock file, not ours");
        assert!(busy.exists(), "in use by another update");
        drop(held);
        assert!(current.join("petri.exe").exists(), "kept to go on from");
        assert!(other.exists(), "not an update folder");
        assert!(install.join("petri.exe").exists());
    }
}
