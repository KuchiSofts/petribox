//! The messages Petribox and the agent inside a guest send each other over
//! the virtio serial port. Everything a guest sends is untrusted: frames
//! are length-checked before anything is allocated, messages are parsed
//! strictly, and paths are checked before the agent touches the disk.
#![forbid(unsafe_code)]

pub mod frame;
pub mod msg;
pub mod path;

pub use frame::{Frame, FrameReader, ProtoError, take_frame, write_frame};
pub use msg::{AgentFacts, ErrorCode, GuestMsg, GuestStats, HostMsg, ProcSample, decode, encode};
pub use path::{MAX_NAME, PathError, check_relative, unique_name};

/// The agent writes this line, and a line end, before its first frame.
/// Images from step 1 send `READY ...` lines instead.
pub const MAGIC_LINE: &str = "PETRIBOX-AGENT 1";
/// The protocol version in `Hello`. Version 2 runs commands and reads
/// process stats; version 3 sends files to the host.
pub const VERSION: u32 = 3;
/// The first version that runs commands.
pub const RUN_VERSION: u32 = 2;
/// The first version that sends files to the host.
pub const FETCH_VERSION: u32 = 3;
const _: () = assert!(VERSION >= RUN_VERSION, "this agent must run commands");
const _: () = assert!(VERSION >= FETCH_VERSION, "this agent must send files");
/// The largest frame payload, kind byte included.
pub const MAX_FRAME: usize = 1_048_576;
/// The longest string a message may carry.
pub const MAX_TEXT: usize = 65_536;

#[cfg(test)]
pub(crate) mod testrand {
    /// A small fixed-seed generator, so random-input tests repeat exactly.
    pub struct XorShift(pub u64);
    impl XorShift {
        pub fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        pub fn bytes(&mut self, max: usize) -> Vec<u8> {
            let n = (self.next() as usize) % (max + 1);
            (0..n).map(|_| self.next() as u8).collect()
        }
    }
}
