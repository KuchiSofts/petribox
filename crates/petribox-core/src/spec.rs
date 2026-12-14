//! What a sandbox is made of, after config and flags have been merged.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GuestOs {
    Ubuntu,
    Windows11,
    WindowsXp,
    Android,
    /// The user's own system, installed by hand from their own ISO.
    Custom,
}

impl GuestOs {
    pub const ALL: [GuestOs; 5] = [
        GuestOs::Ubuntu,
        GuestOs::Windows11,
        GuestOs::WindowsXp,
        GuestOs::Android,
        GuestOs::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            GuestOs::Ubuntu => "ubuntu",
            GuestOs::Windows11 => "windows11",
            GuestOs::WindowsXp => "windowsxp",
            GuestOs::Android => "android",
            GuestOs::Custom => "custom",
        }
    }
}

impl fmt::Display for GuestOs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GuestOs {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        GuestOs::ALL
            .into_iter()
            .find(|os| os.as_str() == s)
            .ok_or(())
    }
}

/// What kind of system an image holds, where Petribox cannot tell by
/// itself. Under WHPX a Windows guest needs a CPU without VMX and XSAVE,
/// and other systems lose AVX without XSAVE.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SystemKind {
    Windows,
    /// Windows XP or older, which has drivers only for an old PC: an IDE
    /// disk, an RTL8139 network card and a Cirrus display.
    #[serde(rename = "windows-xp")]
    WindowsXp,
    /// Windows 7, which has no driver for virtio or xHCI USB, and does not
    /// start reliably from this machine's UEFI.
    #[serde(rename = "windows-7")]
    Windows7,
    #[default]
    Other,
}

impl SystemKind {
    pub fn is_windows(self) -> bool {
        matches!(
            self,
            SystemKind::Windows | SystemKind::WindowsXp | SystemKind::Windows7
        )
    }

    /// The system needs an old PC's hardware, started from BIOS.
    pub fn old_pc(self) -> bool {
        matches!(self, SystemKind::WindowsXp | SystemKind::Windows7)
    }
}

impl FromStr for SystemKind {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "windows" => Ok(SystemKind::Windows),
            "windows-xp" => Ok(SystemKind::WindowsXp),
            "windows-7" => Ok(SystemKind::Windows7),
            "other" => Ok(SystemKind::Other),
            _ => Err(()),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    /// The internet only: never the host, its local network, or any private
    /// address. Petribox's own network does this.
    #[serde(alias = "nat")]
    Internet,
    None,
    /// QEMU's own user network, which also reaches the host's loopback and
    /// local network. Only when asked for by name.
    Host,
}

impl NetworkMode {
    pub const ALL: [NetworkMode; 3] = [NetworkMode::Internet, NetworkMode::None, NetworkMode::Host];

    pub fn as_str(self) -> &'static str {
        match self {
            NetworkMode::Internet => "internet",
            NetworkMode::None => "none",
            NetworkMode::Host => "host",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hardware {
    pub cpus: u32,
    pub memory_mib: u64,
    /// The CPU brand string the guest reads, when the user asked for one.
    pub cpu_name: Option<String>,
    /// Width and height in pixels.
    pub display: (u32, u32),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct VmSpec {
    pub os: GuestOs,
    /// The sandbox name when its disk is kept between runs.
    pub persist: Option<String>,
    pub hardware: Hardware,
    pub network: NetworkMode,
    pub headless: bool,
    /// The process that owns the sandbox, such as the Petribox app. When it
    /// ends, the sandbox closes: a throwaway one at once, a kept one cleanly.
    #[serde(default)]
    pub owner_pid: Option<u32>,
    /// Checks the guest runs at start, for real-VM tests only. Never read from
    /// a file or the command line.
    #[serde(skip)]
    pub selftest: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_round_trips_as_text() {
        assert_eq!(GuestOs::Custom.to_string(), "custom");
        assert_eq!("custom".parse(), Ok(GuestOs::Custom));
        assert!(GuestOs::ALL.contains(&GuestOs::Custom));
    }

    #[test]
    fn a_system_kind_is_windows_or_other() {
        assert_eq!("windows".parse(), Ok(SystemKind::Windows));
        assert_eq!("other".parse(), Ok(SystemKind::Other));
        assert_eq!("Windows".parse::<SystemKind>(), Err(()));
        assert_eq!(SystemKind::default(), SystemKind::Other);
    }

    #[test]
    fn windows_xp_is_windows_on_an_old_pc() {
        assert_eq!("windows-xp".parse(), Ok(SystemKind::WindowsXp));
        let json = serde_json::to_string(&SystemKind::WindowsXp).unwrap();
        assert_eq!(json, "\"windows-xp\"");
        assert!(SystemKind::WindowsXp.is_windows() && SystemKind::WindowsXp.old_pc());
        assert!(SystemKind::Windows.is_windows() && !SystemKind::Windows.old_pc());
        assert!(!SystemKind::Other.is_windows() && !SystemKind::Other.old_pc());
    }

    #[test]
    fn windows_7_is_windows_on_an_old_pc() {
        assert_eq!("windows-7".parse(), Ok(SystemKind::Windows7));
        let json = serde_json::to_string(&SystemKind::Windows7).unwrap();
        assert_eq!(json, "\"windows-7\"");
        assert!(SystemKind::Windows7.is_windows() && SystemKind::Windows7.old_pc());
    }
}
