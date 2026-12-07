//! What a copy into a sandbox will send: the files and folders under the
//! paths the user dropped, parents first. Links are never followed, so a
//! drop cannot reach outside what the user picked.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Dir,
    File(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropItem {
    pub host: PathBuf,
    /// The path in the guest: '/'-separated, starting with the top name.
    pub guest: String,
    pub kind: ItemKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// A symbolic link, junction or other reparse point. Never followed.
    Link,
    NameTooLong,
    /// A name the guest cannot hold, such as one that is not valid Unicode.
    BadName,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Skipped {
    pub host: PathBuf,
    pub why: SkipReason,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DropPlan {
    pub items: Vec<DropItem>,
    pub skipped: Vec<Skipped>,
    pub total_bytes: u64,
}

/// The result of a copy.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CopyReport {
    /// The names the guest picked on its Desktop, one per dropped path.
    pub names: Vec<String>,
    pub bytes: u64,
    pub skipped: Vec<Skipped>,
}

impl DropPlan {
    /// Refuses a copy that would not fit in `free_kb` of guest disk space.
    pub fn check_space(&self, free_kb: u64) -> Result<()> {
        let free = free_kb.saturating_mul(1024);
        if self.total_bytes <= free {
            return Ok(());
        }
        let mb = |bytes: u64| bytes.div_ceil(1024 * 1024);
        Err(Error::NoSpace(format!(
            "the copy needs {} MB and the sandbox has {} MB free",
            mb(self.total_bytes),
            mb(free)
        )))
    }
}

/// Plans a copy of `paths`. A path that does not exist is an error; links,
/// names the guest cannot hold and folders that cannot be read are skipped
/// and listed.
pub fn plan(paths: &[PathBuf]) -> Result<DropPlan> {
    let mut plan = DropPlan::default();
    for path in paths {
        std::fs::symlink_metadata(path).map_err(|e| Error::io("reading a dropped item", e))?;
        visit(path, None, &mut plan);
    }
    Ok(plan)
}

fn visit(host: &Path, parent: Option<&str>, plan: &mut DropPlan) {
    let skip = |plan: &mut DropPlan, why| {
        plan.skipped.push(Skipped {
            host: host.to_path_buf(),
            why,
        });
    };
    let Ok(meta) = std::fs::symlink_metadata(host) else {
        return skip(plan, SkipReason::Unreadable);
    };
    if is_link(&meta) {
        return skip(plan, SkipReason::Link);
    }
    let Some(name) = host.file_name().and_then(|n| n.to_str()) else {
        return skip(plan, SkipReason::BadName);
    };
    if name.len() > petribox_proto::path::MAX_NAME {
        return skip(plan, SkipReason::NameTooLong);
    }
    if petribox_proto::check_relative(name).map(|parts| parts.len()) != Ok(1) {
        return skip(plan, SkipReason::BadName);
    }
    let guest = match parent {
        Some(parent) => format!("{parent}/{name}"),
        None => name.to_string(),
    };
    if meta.is_dir() {
        let Ok(entries) = std::fs::read_dir(host) else {
            return skip(plan, SkipReason::Unreadable);
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        plan.items.push(DropItem {
            host: host.to_path_buf(),
            guest: guest.clone(),
            kind: ItemKind::Dir,
        });
        for child in children {
            visit(&child, Some(&guest), plan);
        }
    } else if meta.is_file() {
        plan.total_bytes += meta.len();
        plan.items.push(DropItem {
            host: host.to_path_buf(),
            guest,
            kind: ItemKind::File(meta.len()),
        });
    } else {
        skip(plan, SkipReason::Unreadable);
    }
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn guests(plan: &DropPlan) -> Vec<(&str, ItemKind)> {
        plan.items
            .iter()
            .map(|i| (i.guest.as_str(), i.kind))
            .collect()
    }

    #[test]
    fn a_folder_is_planned_parents_first() {
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("app");
        fs::create_dir_all(app.join("bin")).unwrap();
        fs::write(app.join("bin/run.sh"), "echo\n").unwrap();
        fs::write(app.join("readme.txt"), "hello").unwrap();
        fs::write(d.path().join("notes.txt"), "abc").unwrap();
        let p = plan(&[app.clone(), d.path().join("notes.txt")]).unwrap();
        assert_eq!(
            guests(&p),
            [
                ("app", ItemKind::Dir),
                ("app/bin", ItemKind::Dir),
                ("app/bin/run.sh", ItemKind::File(5)),
                ("app/readme.txt", ItemKind::File(5)),
                ("notes.txt", ItemKind::File(3)),
            ]
        );
        assert_eq!(p.total_bytes, 13);
        assert!(p.skipped.is_empty());
        assert_eq!(p.items[2].host, app.join("bin").join("run.sh"));
    }

    #[cfg(windows)]
    #[test]
    fn a_symlink_and_a_junction_are_skipped_and_listed() {
        let d = tempfile::tempdir().unwrap();
        let secret = d.path().join("secret");
        fs::create_dir(&secret).unwrap();
        fs::write(secret.join("key.txt"), "private").unwrap();
        let drop = d.path().join("drop");
        fs::create_dir(&drop).unwrap();
        fs::write(drop.join("ok.txt"), "ok").unwrap();
        let junction = drop.join("junction");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&secret)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        // A file symlink needs developer mode or admin rights; test it when
        // this PC allows it.
        let link = drop.join("link.txt");
        let have_link = std::os::windows::fs::symlink_file(secret.join("key.txt"), &link).is_ok();
        let p = plan(std::slice::from_ref(&drop)).unwrap();
        assert_eq!(
            guests(&p),
            [("drop", ItemKind::Dir), ("drop/ok.txt", ItemKind::File(2))]
        );
        let mut skipped: Vec<_> = p.skipped.iter().map(|s| (s.host.clone(), s.why)).collect();
        skipped.sort();
        let mut want = vec![(junction, SkipReason::Link)];
        if have_link {
            want.push((link, SkipReason::Link));
        }
        want.sort();
        assert_eq!(skipped, want);
        // A dropped link itself is skipped too.
        let p = plan(&[drop.join("junction")]).unwrap();
        assert!(p.items.is_empty());
        assert_eq!(p.skipped.len(), 1);
    }

    #[test]
    fn unicode_names_survive_the_trip() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("דוח 2026.txt");
        fs::write(&f, "x").unwrap();
        let p = plan(&[f]).unwrap();
        assert_eq!(guests(&p), [("דוח 2026.txt", ItemKind::File(1))]);
    }

    #[test]
    fn an_overlong_name_is_skipped_and_listed() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("d");
        fs::create_dir(&dir).unwrap();
        // 130 Hebrew letters: 130 UTF-16 units, which Windows allows, but
        // 260 UTF-8 bytes, which Linux does not.
        let long = dir.join("א".repeat(130));
        fs::write(&long, "x").unwrap();
        let p = plan(&[dir]).unwrap();
        assert_eq!(guests(&p), [("d", ItemKind::Dir)]);
        assert_eq!(
            p.skipped,
            [Skipped {
                host: long,
                why: SkipReason::NameTooLong
            }]
        );
    }

    #[test]
    fn a_drop_larger_than_free_space_is_refused() {
        let plan = DropPlan {
            total_bytes: 20 * 1024,
            ..Default::default()
        };
        let error = plan.check_space(10).unwrap_err();
        assert_eq!(error.code(), "no_space");
        assert!(error.to_string().contains("1 MB free"), "{error}");
        assert!(plan.check_space(20).is_ok());
    }

    #[test]
    fn a_missing_path_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let error = plan(&[d.path().join("gone")]).unwrap_err();
        assert_eq!(error.code(), "io");
        assert!(plan(&[]).unwrap().items.is_empty());
    }
}
