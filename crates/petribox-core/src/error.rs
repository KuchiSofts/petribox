//! The one error type shared by every crate. Each message tells the user
//! what to do next where there is something to do.

use crate::spec::GuestOs;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config: {field}: {reason}")]
    Config { field: String, reason: String },
    #[error("{0} is not supported yet")]
    Unsupported(String),
    #[error("{0} guests are not ready yet. Ubuntu is: run `petri run ubuntu`.")]
    UnsupportedOs(GuestOs),
    #[error("{0} images are not ready yet. Ubuntu is: run `petri image build ubuntu`.")]
    UnsupportedImage(GuestOs),
    #[error("QEMU was not found. Run `petri setup`.")]
    MissingEngine,
    #[error("No {0} image yet. Run `petri image build {0}`.")]
    MissingImage(GuestOs),
    #[error("The {0} image is already built. Run `petri image remove {0}` first.")]
    ImageExists(GuestOs),
    #[error("{0} is in use")]
    Busy(String),
    #[error("no sandbox with id {0}. Run `petri list` to see running sandboxes.")]
    NoSuchSandbox(String),
    #[error(
        "{0} is a saved sandbox, not an id. Run `petri list` and use its ID; if it is not listed, it is not running."
    )]
    SavedNotRunning(String),
    #[error("no saved sandbox named '{0}'.")]
    NoSuchSavedSandbox(String),
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("checksum mismatch for {0}")]
    Checksum(String),
    #[error(
        "path too long for a control socket ({0} bytes, limit 100). Set PETRIBOX_HOME to a shorter folder."
    )]
    PathTooLong(usize),
    #[error("engine: {0}")]
    Engine(String),
    /// The guest could not start a program it was asked to run.
    #[error("{0}")]
    CannotStart(String),
    /// A copy out of the guest failed; nothing of it was kept.
    #[error("{0}")]
    CopyOut(String),
    #[error("not enough free space in the sandbox: {0}")]
    NoSpace(String),
    #[error("cancelled")]
    Cancelled,
    #[error(
        "this sandbox's guest agent is not connected, so its image may have none. Rebuild the image: find its name with `petri image list`, then run `petri image remove <name>` and `petri image build <name>`."
    )]
    AgentMissing,
    #[error(
        "This image was built by an older Petribox that cannot do this. Rebuild it: find its \
         name with `petri image list`, then run `petri image remove <name>` and \
         `petri image build <name>`."
    )]
    OldAgent,
    /// The sandbox runs a system without the Petribox agent, such as one
    /// installed by hand from the user's own ISO.
    #[error("This system has no Petribox agent, so it cannot {0}.")]
    NoAgent(String),
    /// The person did not accept the license terms of the system to build.
    #[error(
        "The license terms of {0} were not accepted, so nothing was downloaded. Run \
         `petri image build {0}` in a terminal to read and accept them, or pass --accept-license."
    )]
    LicenseNotAccepted(String),
    /// A shared sandbox file that is damaged, not a Petribox file, or holds
    /// something Petribox will not open.
    #[error("{0}")]
    BadShare(String),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    /// An error whose code and text were made elsewhere: what another `petri`
    /// process answered over the control channel, or another error of this
    /// type with a hint added to its text.
    #[error("{message}")]
    Remote { code: &'static str, message: String },
}

/// Every value `Error::code` can give.
const CODES: [&str; 21] = [
    "config",
    "unsupported",
    "missing_engine",
    "missing_image",
    "image_exists",
    "busy",
    "no_such_sandbox",
    "timeout",
    "checksum",
    "path_too_long",
    "engine",
    "io",
    "no_space",
    "cancelled",
    "agent_missing",
    "old_agent",
    "cannot_start",
    "copy_out",
    "license_not_accepted",
    "no_agent",
    "bad_share",
];

impl Error {
    /// A stable machine-readable name, used in `--json` output.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Config { .. } => "config",
            Error::Unsupported(_) | Error::UnsupportedOs(_) | Error::UnsupportedImage(_) => {
                "unsupported"
            }
            Error::MissingEngine => "missing_engine",
            Error::MissingImage(_) => "missing_image",
            Error::ImageExists(_) => "image_exists",
            Error::Busy(_) => "busy",
            Error::NoSuchSandbox(_) | Error::SavedNotRunning(_) | Error::NoSuchSavedSandbox(_) => {
                "no_such_sandbox"
            }
            Error::Timeout(_) => "timeout",
            Error::Checksum(_) => "checksum",
            Error::PathTooLong(_) => "path_too_long",
            Error::Engine(_) => "engine",
            Error::NoSpace(_) => "no_space",
            Error::Cancelled => "cancelled",
            Error::AgentMissing => "agent_missing",
            Error::OldAgent => "old_agent",
            Error::NoAgent(_) => "no_agent",
            Error::CannotStart(_) => "cannot_start",
            Error::CopyOut(_) => "copy_out",
            Error::LicenseNotAccepted(_) => "license_not_accepted",
            Error::BadShare(_) => "bad_share",
            Error::Io { .. } => "io",
            Error::Remote { code, .. } => code,
        }
    }

    pub fn config(field: &str, reason: impl Into<String>) -> Error {
        Error::Config {
            field: field.to_string(),
            reason: reason.into(),
        }
    }

    /// Rebuilds an error that another `petri` process reported, from its code
    /// and its text. A code this version does not know counts as `engine`.
    pub fn remote(code: &str, message: String) -> Error {
        let known = CODES.iter().find(|known| **known == code);
        Error::Remote {
            code: known.copied().unwrap_or("engine"),
            message,
        }
    }

    pub fn io(context: impl Into<String>, source: std::io::Error) -> Error {
        Error::Io {
            context: context.into(),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod remote_tests {
    use super::*;

    /// Windows sandboxes have an agent too; the advice must fit every system.
    #[test]
    fn rebuild_advice_names_no_one_system() {
        for error in [Error::AgentMissing, Error::OldAgent] {
            let text = error.to_string();
            assert!(!text.to_lowercase().contains("ubuntu"), "{text}");
            assert!(text.contains("petri image list"), "{text}");
        }
    }

    #[test]
    fn a_remote_error_keeps_code_and_text() {
        for error in [
            Error::Busy("box-1".into()),
            Error::MissingEngine,
            Error::Timeout("waiting".into()),
            Error::PathTooLong(120),
            Error::io("reading", std::io::Error::other("denied")),
            Error::OldAgent,
            Error::AgentMissing,
            Error::NoSpace("needs 2 GB".into()),
            Error::CannotStart("no program named x".into()),
            Error::CopyOut("nothing was kept".into()),
            Error::LicenseNotAccepted("windows11".into()),
            Error::NoAgent("petri exec".into()),
        ] {
            let back = Error::remote(error.code(), error.to_string());
            assert_eq!(
                (back.code(), back.to_string()),
                (error.code(), error.to_string())
            );
        }
    }

    #[test]
    fn an_unknown_remote_code_is_an_engine_error() {
        let back = Error::remote("something new", "text".into());
        assert_eq!(
            (back.code(), back.to_string()),
            ("engine", "text".to_string())
        );
    }
}
