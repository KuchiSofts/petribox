//! The parts of the guest agent that do not need Linux, so they can be
//! tested on any host.
// Unsafe code is allowed only in `win`, the Windows calls a Windows guest
// needs; every call there says why it is sound.
#![deny(unsafe_code)]

/// How long the Windows agent waits before it starts again after `stops`
/// stops in a row. The sandbox is ready only once the agent says hello, so
/// the first tries come quickly; a lasting fault slows to one try in 5 s,
/// as each try writes a line to the host's serial log.
pub fn restart_pause(stops: u32) -> std::time::Duration {
    std::time::Duration::from_millis(if stops < 20 { 500 } else { 5000 })
}

#[cfg(test)]
mod restart_tests {
    #[test]
    fn quick_tries_first_then_slow_ones() {
        use std::time::Duration;
        assert_eq!(super::restart_pause(0), Duration::from_millis(500));
        assert_eq!(super::restart_pause(19), Duration::from_millis(500));
        assert_eq!(super::restart_pause(20), Duration::from_secs(5));
        assert_eq!(super::restart_pause(u32::MAX), Duration::from_secs(5));
    }
}

pub mod facts;
pub mod receive;
pub mod run;
pub mod send;
pub mod serve;
pub mod stats;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod win;
