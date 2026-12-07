//! Engine-neutral core of vmsandbox: config, folders, the supervisor and the
//! interface every VM engine implements.

pub mod config;
pub mod engine;
pub mod error;
pub mod fetch;
pub mod os;
pub mod paths;
pub mod rundir;
pub mod spec;

pub use error::{Error, Result};
