//! The QEMU engine. QEMU is a separate program under its own license (GPL
//! version 2); this crate only starts it and talks to it over its sockets.

pub mod args;
pub mod locate;
pub mod qmp;
pub mod ready;
pub mod vm;

pub use vm::QemuEngine;
