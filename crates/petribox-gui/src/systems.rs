//! The systems the picker offers, and the state each one is in.

use crate::setup::Progress;
use petribox_core::images::ImageManifest;
use petribox_core::spec::GuestOs;

/// What "Download and set up" costs for Ubuntu, from the measured builds.
pub const UBUNTU_DOWNLOAD_MB: u64 = 845;
pub const UBUNTU_SETUP_MINUTES: u64 = 7;

#[derive(Clone, Debug, PartialEq)]
pub enum CardState {
    NotSetUp {
        download_mb: u64,
        minutes: u64,
    },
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

/// Every system, with Ubuntu's state taken from the images that are built.
pub fn catalog(images: &[ImageManifest]) -> Vec<SystemCard> {
    let ubuntu = match images.iter().find(|m| m.os == GuestOs::Ubuntu) {
        Some(image) => CardState::Ready {
            disk_gb: image.disk_bytes as f64 / (1u64 << 30) as f64,
            idle_mb: image.idle_used_kb / 1024,
        },
        None => CardState::NotSetUp {
            download_mb: UBUNTU_DOWNLOAD_MB,
            minutes: UBUNTU_SETUP_MINUTES,
        },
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
        soon("windows11", "Windows 11", None, 4),
        soon("windowsxp", "Windows XP", Some("Your own media"), 5),
        soon("android", "Android", None, 7),
        soon("own", "Your own image", None, 6),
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

    #[test]
    fn ubuntu_is_live_and_the_others_link_their_issue() {
        let cards = catalog(&[]);
        let keys: Vec<_> = cards.iter().map(|c| (c.key, c.issue)).collect();
        assert_eq!(
            keys,
            [
                ("ubuntu", None),
                ("windows11", Some(4)),
                ("windowsxp", Some(5)),
                ("android", Some(7)),
                ("own", Some(6))
            ]
        );
        assert_eq!(
            cards[0].state,
            CardState::NotSetUp {
                download_mb: 845,
                minutes: 7
            }
        );
        assert!(cards[1..].iter().all(|c| c.state == CardState::ComingSoon));
        assert_eq!(cards[2].note, Some("Your own media"));
    }

    #[test]
    fn a_built_image_makes_its_card_ready() {
        let cards = catalog(&[ubuntu_image()]);
        let CardState::Ready { disk_gb, idle_mb } = cards[0].state else {
            panic!("{:?}", cards[0].state)
        };
        assert_eq!(format!("{disk_gb:.1}"), "2.1");
        assert_eq!(idle_mb, 694);
    }

    #[test]
    fn issue_links_go_to_the_project() {
        assert_eq!(
            issue_url(4),
            "https://github.com/KuchiSofts/petribox/issues/4"
        );
    }
}
