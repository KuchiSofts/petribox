//! The systems the picker offers, and the state each one is in.

use crate::setup::Progress;
use petribox_core::images::ImageManifest;
use petribox_core::spec::GuestOs;

/// What "Download and set up" costs for Ubuntu, from the measured builds.
pub const UBUNTU_DOWNLOAD_MB: u64 = 845;
pub const UBUNTU_SETUP_MINUTES: u64 = 7;

/// What "Download and set up" costs for Windows 11 (8.2 GB ISO + 837 MB drivers).
pub const WINDOWS11_DOWNLOAD_MB: u64 = 9_000;
pub const WINDOWS11_SETUP_MINUTES: u64 = 60;

#[derive(Clone, Debug, PartialEq)]
pub enum CardState {
    NotSetUp {
        download_mb: u64,
        minutes: u64,
    },
    /// Installs from the user's own `.iso` file rather than downloading.
    NeedsIso,
    SettingUp(Progress),
    Ready {
        disk_gb: f64,
        idle_mb: u64,
    },
    /// The last setup failed: why, and the last lines of its log.
    Failed {
        message: String,
        log_tail: Vec<String>,
    },
    ComingSoon,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SystemCard {
    /// The name `petri run` takes, such as "ubuntu".
    pub key: &'static str,
    pub title: &'static str,
    /// A short line under the title, such as "Your own media".
    pub note: Option<&'static str>,
    pub state: CardState,
    /// The GitHub issue that tracks a system that is not there yet.
    pub issue: Option<u32>,
}

fn state_for(images: &[ImageManifest], os: GuestOs, download_mb: u64, minutes: u64) -> CardState {
    match images.iter().find(|m| m.os == os) {
        Some(image) => CardState::Ready {
            disk_gb: image.disk_bytes as f64 / (1u64 << 30) as f64,
            idle_mb: image.idle_used_kb / 1024,
        },
        None => CardState::NotSetUp {
            download_mb,
            minutes,
        },
    }
}

/// Every system, with live systems' states taken from the images that are built.
pub fn catalog(images: &[ImageManifest]) -> Vec<SystemCard> {
    let ubuntu = state_for(
        images,
        GuestOs::Ubuntu,
        UBUNTU_DOWNLOAD_MB,
        UBUNTU_SETUP_MINUTES,
    );
    let windows11 = state_for(
        images,
        GuestOs::Windows11,
        WINDOWS11_DOWNLOAD_MB,
        WINDOWS11_SETUP_MINUTES,
    );
    let custom = match images.iter().find(|m| m.os == GuestOs::Custom) {
        Some(image) => CardState::Ready {
            disk_gb: image.disk_bytes as f64 / (1u64 << 30) as f64,
            idle_mb: image.idle_used_kb / 1024,
        },
        None => CardState::NeedsIso,
    };
    let soon = |key, title, note, issue| SystemCard {
        key,
        title,
        note,
        state: CardState::ComingSoon,
        issue: Some(issue),
    };
    vec![
        SystemCard {
            key: "ubuntu",
            title: "Ubuntu 26.04",
            note: None,
            state: ubuntu,
            issue: None,
        },
        SystemCard {
            key: "windows11",
            title: "Windows 11",
            note: None,
            state: windows11,
            issue: None,
        },
        SystemCard {
            key: "custom",
            title: "Your own system",
            note: None,
            state: custom,
            issue: None,
        },
        soon("windowsxp", "Windows XP", Some("Your own media"), 5),
        soon("android", "Android", None, 7),
    ]
}

/// The name a system is shown by, such as "Ubuntu 26.04" for "ubuntu".
pub fn title_of(key: &str) -> String {
    catalog(&[])
        .into_iter()
        .find(|card| card.key == key)
        .map_or_else(|| key.to_string(), |card| card.title.to_string())
}

/// The GitHub page of an issue.
pub fn issue_url(issue: u32) -> String {
    format!("https://github.com/KuchiSofts/petribox/issues/{issue}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ubuntu_image() -> ImageManifest {
        serde_json::from_value(serde_json::json!({
            "os": "ubuntu",
            "release": "26.04",
            "source_url": "https://cloud-images.ubuntu.com/x.img",
            "source_sha256": "0",
            "built_utc": "2026-12-07T00:00:00Z",
            "firmware": "uefi",
            "disk_bytes": 2_254_857_830u64,
            "idle_used_kb": 710_656u64
        }))
        .unwrap()
    }

    fn windows11_image() -> ImageManifest {
        serde_json::from_value(serde_json::json!({
            "os": "windows11",
            "release": "11 Enterprise Evaluation 26H2",
            "source_url": "https://go.microsoft.com/fwlink/?LinkId=2382600",
            "source_sha256": "0",
            "built_utc": "2026-12-12T00:00:00Z",
            "firmware": "uefi",
            "disk_bytes": 10_737_418_240u64,
            "idle_used_kb": 2_764_800u64
        }))
        .unwrap()
    }

    fn custom_image() -> ImageManifest {
        serde_json::from_value(serde_json::json!({
            "os": "custom",
            "release": "alpine-3.21.iso",
            "source_url": "file:alpine-3.21.iso",
            "source_sha256": "0",
            "built_utc": "2026-12-13T00:00:00Z",
            "firmware": "uefi",
            "disk_bytes": 4_294_967_296u64,
            "idle_used_kb": 0u64,
            "kind": "other"
        }))
        .unwrap()
    }

    #[test]
    fn ubuntu_windows11_and_custom_are_live_and_the_others_link_their_issue() {
        let cards = catalog(&[]);
        let keys: Vec<_> = cards.iter().map(|c| (c.key, c.issue)).collect();
        assert_eq!(
            keys,
            [
                ("ubuntu", None),
                ("windows11", None),
                ("custom", None),
                ("windowsxp", Some(5)),
                ("android", Some(7)),
            ]
        );
        assert_eq!(
            cards[0].state,
            CardState::NotSetUp {
                download_mb: 845,
                minutes: 7
            }
        );
        assert_eq!(
            cards[1].state,
            CardState::NotSetUp {
                download_mb: 9_000,
                minutes: 60
            }
        );
        assert_eq!(cards[2].state, CardState::NeedsIso);
        assert!(cards[3..].iter().all(|c| c.state == CardState::ComingSoon));
        assert_eq!(cards[3].note, Some("Your own media"));
    }

    #[test]
    fn a_built_image_makes_its_card_ready() {
        let cards = catalog(&[ubuntu_image(), windows11_image(), custom_image()]);
        let CardState::Ready { disk_gb, idle_mb } = cards[0].state else {
            panic!("{:?}", cards[0].state)
        };
        assert_eq!(format!("{disk_gb:.1}"), "2.1");
        assert_eq!(idle_mb, 694);
        let CardState::Ready { disk_gb, idle_mb } = cards[1].state else {
            panic!("{:?}", cards[1].state)
        };
        assert_eq!(format!("{disk_gb:.1}"), "10.0");
        assert_eq!(idle_mb, 2700);
        let CardState::Ready { disk_gb, idle_mb } = cards[2].state else {
            panic!("{:?}", cards[2].state)
        };
        assert_eq!(format!("{disk_gb:.1}"), "4.0");
        assert_eq!(idle_mb, 0);
    }

    #[test]
    fn issue_links_go_to_the_project() {
        assert_eq!(
            issue_url(4),
            "https://github.com/KuchiSofts/petribox/issues/4"
        );
    }
}
