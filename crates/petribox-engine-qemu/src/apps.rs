//! Programs that new images get besides the system itself.
//!
//! Each one is pinned like QEMU: one version, one file, one SHA-256. The
//! checksum was copied from the release's `SHA256SUMS.txt` after checking
//! that list against the project's release key, so a download that does not
//! match is refused. A new version is taken on purpose, never by itself.

/// VLC Media Player Redesign, from KuchiSofts/vlc-redesign.
pub mod vlc {
    pub const NAME: &str = "VLC Redesign";
    pub const VERSION: &str = "0.9.8";

    /// The Windows installer (Inno Setup).
    pub const WINDOWS_URL: &str = "https://github.com/KuchiSofts/vlc-redesign/releases/download/v0.9.8/vlc-redesign-0.9.8-win64-setup.exe";
    pub const WINDOWS_SHA256: &str =
        "919d0cc78d6f09ba16fcc690eab2e6829be7fe22e211da33ca928780797fcb67";
    pub const WINDOWS_BYTES: u64 = 74_297_946;
    /// The name it has on the setup stick, which the first-logon script
    /// looks for.
    pub const WINDOWS_FILE: &str = "vlc-setup.exe";
    /// The file it is kept under in the image's download folder.
    pub const WINDOWS_DOWNLOAD: &str = "vlc-redesign-0.9.8-win64-setup.exe";

    /// The Ubuntu package. The guest downloads it while the image is built
    /// (the build has the network then) and checks it against this sum
    /// before apt sees it.
    pub const DEB_URL: &str = "https://github.com/KuchiSofts/vlc-redesign/releases/download/v0.9.8/vlc-redesign_0.9.8_amd64.deb";
    pub const DEB_SHA256: &str = "a0c8fadeb37ff57dce52395497eedc40a1339fc5b6d479eac162d55e75d4f886";
}

#[cfg(test)]
mod tests {
    use super::vlc;

    fn is_sha256(text: &str) -> bool {
        text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }

    #[test]
    fn the_pins_are_https_and_full_checksums() {
        for url in [vlc::WINDOWS_URL, vlc::DEB_URL] {
            assert!(
                url.starts_with("https://github.com/KuchiSofts/vlc-redesign/releases/download/"),
                "{url}"
            );
        }
        assert!(is_sha256(vlc::WINDOWS_SHA256));
        assert!(is_sha256(vlc::DEB_SHA256));
    }

    #[test]
    fn every_pin_names_one_version() {
        let tag = format!("/v{}/", vlc::VERSION);
        for url in [vlc::WINDOWS_URL, vlc::DEB_URL] {
            assert!(url.contains(&tag), "{url}");
            assert!(url.contains(vlc::VERSION), "{url}");
        }
        assert!(vlc::WINDOWS_URL.ends_with(vlc::WINDOWS_DOWNLOAD));
    }
}
