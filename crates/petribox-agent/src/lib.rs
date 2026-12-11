//! The parts of the guest agent that do not need Linux, so they can be
//! tested on any host.
#![forbid(unsafe_code)]

pub mod facts;
pub mod receive;
pub mod run;
pub mod send;
pub mod serve;
pub mod stats;
