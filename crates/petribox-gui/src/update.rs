//! The notice that a newer Petribox is out. Once a day at most, and only when
//! the settings allow it, the app asks GitHub for the latest release. The
//! request carries no data about the user or this PC.

use crate::settings::Settings;
use eframe::egui;
use std::sync::mpsc::{Receiver, channel};

/// The latest published release. Drafts and pre-releases are never here.
pub const LATEST_URL: &str = "https://api.github.com/repos/KuchiSofts/petribox/releases/latest";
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

/// `latest_tag` (with or without a leading `v`) is a newer version than
/// `current`. A tag that is not plain `x.y.z` never is.
pub fn newer(current: &str, latest_tag: &str) -> bool {
    match (version(current), version(latest_tag)) {
        (Some(now), Some(latest)) => latest > now,
        _ => false,
    }
}

/// `x.y.z`, with an optional leading `v`; nothing else.
fn version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.strip_prefix('v').unwrap_or(text);
    let mut parts = text.split('.').map(|p| {
        (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse::<u64>().ok())
            .flatten()
    });
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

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
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let flag = |key: &str| value.get(key).and_then(serde_json::Value::as_bool);
    if flag("draft") == Some(true) || flag("prerelease") == Some(true) {
        return None;
    }
    let tag = value.get("tag_name")?.as_str()?;
    // The tag is shown as text and used in the URL: plain `v?x.y.z`, nothing more.
    version(tag)?;
    let url = format!("{RELEASES}tag/{tag}");
    Some((tag.to_string(), url))
}

/// The settings allow a check and one is due.
pub fn should_check(settings: &Settings, now: u64) -> bool {
    settings.check_updates && due(settings.last_update_check, now)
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
}
