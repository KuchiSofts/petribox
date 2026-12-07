//! A VNC client for the sandbox screen. QEMU serves it over a Unix socket in
//! the run folder, so nothing listens on the network. Everything QEMU sends is
//! checked: sizes are capped, rectangles must lie on the screen, and nothing
//! the server sends can make the client panic.
// The sandbox window (the next tasks) is what uses this module.
#![cfg_attr(not(test), allow(dead_code))]

pub mod framebuffer;
pub mod keys;
pub mod rfb;

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The server sent something this client does not take.
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "the screen connection failed: {e}"),
            Error::Protocol(what) => write!(f, "the screen connection sent {what}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// A rectangle of the screen, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    /// The smallest rectangle that covers both.
    pub fn union(self, other: Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right =
            (u32::from(self.x) + u32::from(self.w)).max(u32::from(other.x) + u32::from(other.w));
        let bottom =
            (u32::from(self.y) + u32::from(self.h)).max(u32::from(other.y) + u32::from(other.h));
        Rect {
            x,
            y,
            w: (right - u32::from(x)) as u16,
            h: (bottom - u32::from(y)) as u16,
        }
    }
}
