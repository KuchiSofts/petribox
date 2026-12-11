//! The parts of the guest agent that do not need Linux, so they can be
//! tested on any host.
// Unsafe code is allowed only in `win`, the Windows calls a Windows guest
// needs; every call there says why it is sound.
#![deny(unsafe_code)]

pub mod facts;
pub mod receive;
pub mod run;
pub mod send;
pub mod serve;
pub mod stats;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod win;
