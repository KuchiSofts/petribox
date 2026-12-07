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
}

impl GuestOs {
    pub const ALL: [GuestOs; 4] = [
        GuestOs::Ubuntu,
        GuestOs::Windows11,
        GuestOs::WindowsXp,
        GuestOs::Android,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            GuestOs::Ubuntu => "ubuntu",
            GuestOs::Windows11 => "windows11",
            GuestOs::WindowsXp => "windowsxp",
            GuestOs::Android => "android",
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
