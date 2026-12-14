//! The QEMU engine. QEMU is a separate program under its own license (GPL
//! version 2); this crate only starts it and talks to it over its sockets.

pub mod agent;
pub mod apps;
pub mod args;
pub mod host_check;
pub mod image_custom;
pub mod image_ubuntu;
pub mod image_windows;
pub mod locate;
pub mod qmp;
pub mod ready;
pub mod seed;
pub mod share;
pub mod vm;

pub use vm::QemuEngine;
