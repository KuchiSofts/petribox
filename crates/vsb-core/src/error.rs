//! The one error type shared by every crate. Each message tells the user
//! what to do next where there is something to do.

use crate::spec::GuestOs;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config: {field}: {reason}")]
    Config { field: String, reason: String },
    #[error("{0} is not supported yet")]
    Unsupported(String),
    #[error("QEMU was not found. Run `vsb setup`.")]
    MissingEngine,
    #[error("No {0} image yet. Run `vsb image build {0}`.")]
    MissingImage(GuestOs),
    #[error("{0} is in use")]
    Busy(String),
    #[error("no sandbox with id {0}")]
    NoSuchSandbox(String),
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("checksum mismatch for {0}")]
    Checksum(String),
    #[error(
        "path too long for a control socket ({0} bytes, limit 100). Set VSB_HOME to a shorter folder."
    )]
    PathTooLong(usize),
    #[error("engine: {0}")]
    Engine(String),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    /// A stable machine-readable name, used in `--json` output.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Config { .. } => "config",
            Error::Unsupported(_) => "unsupported",
            Error::MissingEngine => "missing_engine",
            Error::MissingImage(_) => "missing_image",
            Error::Busy(_) => "busy",
            Error::NoSuchSandbox(_) => "no_such_sandbox",
            Error::Timeout(_) => "timeout",
            Error::Checksum(_) => "checksum",
            Error::PathTooLong(_) => "path_too_long",
            Error::Engine(_) => "engine",
            Error::Io { .. } => "io",
        }
    }

    pub fn config(field: &str, reason: impl Into<String>) -> Error {
        Error::Config {
            field: field.to_string(),
            reason: reason.into(),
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
