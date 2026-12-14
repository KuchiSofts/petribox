//! Engine-neutral core of petribox: config, folders, the supervisor and the
//! interface every VM engine implements.

pub mod config;
pub mod control;
pub mod dropplan;
pub mod engine;
pub mod error;
pub mod fetch;
pub mod images;
pub mod landing;
pub mod launch;
pub mod os;
pub mod paths;
pub mod rundir;
pub mod share;
pub mod spec;
pub mod supervisor;
pub mod text;
pub mod update;

pub use error::{Error, Result};
