//! The lines the guest sends to the host over its `petribox.agent` port.
//!
//! ```text
//! READY cpus=4 mem_kb=4005432 used_kb=612344 nics=1 cpu=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz
//! IDLE used_kb=700000
//! ```
//!
//! `cpu=` comes last and takes the rest of the line.

use petribox_core::config::MAX_CPU_NAME;
use petribox_core::engine::GuestFacts;
use petribox_core::{Error, Result};
use petribox_proto::{Frame, GuestMsg, MAGIC_LINE, decode, take_frame};
use std::io::{self, Read};
use std::thread::sleep;
use std::time::Duration;

/// A line longer than this is not one of ours. It is dropped.
const MAX_LINE: usize = 64 * 1024;
const READ_CHUNK: usize = 4096;
/// A closed port answers at once, so the caller is slowed down here instead.
const CLOSED_PORT_WAIT: Duration = Duration::from_millis(100);

/// Reads the line a guest sends when it is up.
pub fn parse_ready(line: &str) -> Option<GuestFacts> {
    let (numbers, cpu_name) = line
        .trim_end()
        .strip_prefix("READY ")?
        .split_once(" cpu=")?;
    let number = |key: &str| -> Option<u64> {
        numbers
            .split(' ')
            .find_map(|field| field.strip_prefix(key)?.strip_prefix('='))?
            .parse()
            .ok()
    };
    Some(GuestFacts {
        cpus: number("cpus")?.try_into().ok()?,
        mem_total_kb: number("mem_kb")?,
        mem_used_kb: number("used_kb")?,
        nics: number("nics")?.try_into().ok()?,
        cpu_name: plain_ascii(cpu_name, MAX_CPU_NAME),
    })
}

/// Printable ASCII only, at most `limit` characters. Text from the guest is
/// shown in the host's terminal, so escape codes and other control
/// characters must not get through.
fn plain_ascii(text: &str, limit: usize) -> String {
    let printable = text.chars().filter(|c| matches!(c, ' '..='~'));
    printable.take(limit).collect::<String>().trim().to_string()
}

/// Reads the memory in use, in KiB, from the line a guest sends once it has settled.
pub fn parse_idle(line: &str) -> Option<u64> {
    line.trim_end().strip_prefix("IDLE used_kb=")?.parse().ok()
}

/// The host end of the guest port. Give the stream a short read timeout:
/// each call then returns within about that time.
pub struct GuestPort<S: Read> {
    stream: S,
    buffer: Vec<u8>,
    /// Set once the agent's magic line has arrived; from then on the port
    /// carries frames, not lines.
    framed: bool,
    agent: Option<u32>,
}

impl<S: Read> GuestPort<S> {
    pub fn new(stream: S) -> Self {
        GuestPort {
            stream,
            buffer: Vec::new(),
            framed: false,
            agent: None,
        }
    }

    fn take_line(&mut self) -> Option<String> {
        let end = self.buffer.iter().position(|byte| *byte == b'\n')?;
        let line: Vec<u8> = self.buffer.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line).trim_end().to_string())
    }

    /// The next whole line the guest sent, if one is there. Reads from the
    /// stream at most once.
    pub fn next_line(&mut self) -> Result<Option<String>> {
        if let Some(line) = self.take_line() {
            return Ok(Some(line));
        }
        self.read_once()?;
        let line = self.take_line();
        if line.is_none() && self.buffer.len() > MAX_LINE {
            self.buffer.clear();
        }
        Ok(line)
    }

    /// Reads what the stream has, at most once.
    fn read_once(&mut self) -> Result<()> {
        let mut chunk = [0u8; READ_CHUNK];
        match self.stream.read(&mut chunk) {
            Ok(0) => sleep(CLOSED_PORT_WAIT),
            Ok(read) => self.buffer.extend_from_slice(&chunk[..read]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::io("reading from the guest", e)),
        }
        Ok(())
    }

    /// The agent's protocol version, once its hello has arrived.
    pub fn agent_version(&self) -> Option<u32> {
        self.agent
    }

    pub fn stream(&self) -> &S {
        &self.stream
    }

    /// The bytes read past the hello, which belong to the agent link.
    pub fn take_buffer(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buffer)
    }

    /// The guest's ready report, if it has arrived: a `READY` line from an
    /// image without the agent, or the agent's `Hello`. Reads from the
    /// stream at most once.
    pub fn poll_ready(&mut self) -> Result<Option<GuestFacts>> {
        let mut read = false;
        loop {
            if !self.framed {
                let line = match self.take_line() {
                    Some(line) => line,
                    None if read => return Ok(None),
                    None => match self.next_line()? {
                        Some(line) => {
                            read = true;
                            line
                        }
                        None => return Ok(None),
                    },
                };
                if line == MAGIC_LINE {
                    self.framed = true;
                } else if let Some(facts) = parse_ready(&line) {
                    return Ok(Some(facts));
                }
                continue;
            }
            let bad = |e: String| Error::Engine(format!("the guest agent sent {e}"));
            match take_frame(&mut self.buffer).map_err(|e| bad(e.to_string()))? {
                Some(Frame::Msg(bytes)) => {
                    if let GuestMsg::Hello { version, facts } =
                        decode::<GuestMsg>(&bytes).map_err(|e| bad(e.to_string()))?
                    {
                        self.agent = Some(version);
                        return Ok(Some(GuestFacts {
                            cpus: facts.cpus,
                            mem_total_kb: facts.mem_kb,
                            mem_used_kb: facts.used_kb,
                            nics: facts.nics,
                            cpu_name: plain_ascii(&facts.cpu_name, MAX_CPU_NAME),
                        }));
                    }
                }
                Some(Frame::Chunk(_)) => {}
                None if read => return Ok(None),
                None => {
                    self.read_once()?;
                    read = true;
                }
            }
        }
    }

    #[cfg(test)]
    fn buffered(&self) -> usize {
        self.buffer.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::ErrorKind;
    use std::time::Instant;

    fn hello_bytes(cpu_name: &str) -> Vec<u8> {
        use petribox_proto::{AgentFacts, Frame, GuestMsg, encode, write_frame};
        let hello = GuestMsg::Hello {
            version: 1,
            facts: AgentFacts {
                cpus: 4,
                mem_kb: 4005432,
                used_kb: 612344,
                nics: 1,
                cpu_name: cpu_name.into(),
            },
        };
        let mut bytes = b"PETRIBOX-AGENT 1\n".to_vec();
        write_frame(&mut bytes, &Frame::Msg(encode(&hello))).unwrap();
        bytes
    }

    fn ready_from(bytes: Vec<u8>) -> (Option<GuestFacts>, Option<u32>) {
        let mut port = GuestPort::new(Chunked(bytes.chunks(7).map(<[u8]>::to_vec).collect()));
        for _ in 0..200 {
            if let Some(facts) = port.poll_ready().unwrap() {
                return (Some(facts), port.agent_version());
            }
        }
        (None, port.agent_version())
    }

    /// Hands out its chunks one read at a time, then reports a timeout.
    struct Chunked(VecDeque<Vec<u8>>);
    impl Read for Chunked {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                Some(chunk) => {
                    buf[..chunk.len()].copy_from_slice(&chunk);
                    Ok(chunk.len())
                }
                None => Err(io::Error::new(ErrorKind::TimedOut, "nothing yet")),
            }
        }
    }

    #[test]
    fn a_hello_frame_gives_the_same_facts_as_a_ready_line() {
        let name = "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz";
        let line = format!("READY cpus=4 mem_kb=4005432 used_kb=612344 nics=1 cpu={name}\n");
        let (from_line, no_agent) = ready_from(line.into_bytes());
        let (from_hello, agent) = ready_from(hello_bytes(name));
        assert_eq!(from_hello, from_line);
        assert!(from_hello.is_some());
        assert_eq!((no_agent, agent), (None, Some(1)));
    }

    #[test]
    fn a_step_one_ready_line_still_works() {
        let bytes = b"booting\nREADY cpus=2 mem_kb=10 used_kb=5 nics=0 cpu=X\n".to_vec();
        let (facts, agent) = ready_from(bytes);
        assert_eq!(facts.unwrap().cpus, 2);
        assert_eq!(agent, None);
    }

    #[test]
    fn a_hello_with_a_dirty_cpu_name_is_cleaned() {
        let (facts, _) = ready_from(hello_bytes("Evil\x1b]52;c;aGk=\x07 CPU\u{202e}"));
        assert_eq!(facts.unwrap().cpu_name, "Evil]52;c;aGk= CPU");
        let (facts, _) = ready_from(hello_bytes(&"x".repeat(500)));
        assert_eq!(facts.unwrap().cpu_name.len(), MAX_CPU_NAME);
    }

    #[test]
    fn a_broken_frame_after_the_magic_line_is_an_error() {
        let mut bytes = b"PETRIBOX-AGENT 1\n".to_vec();
        bytes.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        let mut port = GuestPort::new(Chunked(VecDeque::from([bytes])));
        let mut outcome = Ok(None);
        for _ in 0..5 {
            outcome = port.poll_ready();
            if outcome.is_err() {
                break;
            }
        }
        assert!(outcome.is_err());
    }

    /// Any program in the guest can write to the port. `petri run` prints the
    /// CPU name in the host's terminal, where escape codes could set the
    /// clipboard or redraw the screen.
    #[test]
    fn the_cpu_name_from_the_guest_is_plain_text() {
        let line = "READY cpus=4 mem_kb=1 used_kb=1 nics=1 \
                    cpu=Evil\x1b]52;c;aGk=\x07 CPU\u{202e} @ 1.00GHz\x1b[2J";
        let facts = parse_ready(line).unwrap();
        assert_eq!(facts.cpu_name, "Evil]52;c;aGk= CPU @ 1.00GHz[2J");
        let long = format!(
            "READY cpus=4 mem_kb=1 used_kb=1 nics=1 cpu={}",
            "x".repeat(500)
        );
        assert_eq!(parse_ready(&long).unwrap().cpu_name.len(), MAX_CPU_NAME);
    }

    const READY: &str = "READY cpus=1 mem_kb=2 used_kb=1 nics=0 cpu=x";

    /// Gives one prepared result per `read` call, then "nothing yet".
    struct Pieces(VecDeque<std::io::Result<&'static [u8]>>);

    fn pieces<const N: usize>(list: [std::io::Result<&'static [u8]>; N]) -> GuestPort<Pieces> {
        GuestPort::new(Pieces(VecDeque::from(list)))
    }

    impl Read for Pieces {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.pop_front() {
                Some(Ok(bytes)) => {
                    buf[..bytes.len()].copy_from_slice(bytes);
                    Ok(bytes.len())
                }
                Some(Err(e)) => Err(e),
                None => Err(ErrorKind::WouldBlock.into()),
            }
        }
    }

    #[test]
    fn parses_ready() {
        let f = parse_ready(
            "READY cpus=4 mem_kb=4005432 used_kb=612344 nics=1 cpu=Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz",
        )
        .unwrap();
        assert_eq!(
            (f.cpus, f.mem_total_kb, f.mem_used_kb, f.nics),
            (4, 4005432, 612344, 1)
        );
        assert_eq!(f.cpu_name, "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz");
    }

    #[test]
    fn cpu_name_may_contain_equals_and_spaces() {
        let f = parse_ready("READY cpus=1 mem_kb=1 used_kb=1 nics=0 cpu=a = b\r").unwrap();
        assert_eq!(f.cpu_name, "a = b");
    }

    #[test]
    fn rejects_other_lines() {
        for l in [
            "",
            "hello",
            "READY cpus=x",
            "READY cpus=1",
            "READY cpus=1 mem_kb=1 used_kb=1 nics=0",
            "READY cpus=-1 mem_kb=1 used_kb=1 nics=0 cpu=x",
            "NOT READY cpus=1 mem_kb=1 used_kb=1 nics=0 cpu=x",
        ] {
            assert!(parse_ready(l).is_none(), "{l}");
        }
    }

    #[test]
    fn parses_idle() {
        assert_eq!(parse_idle("IDLE used_kb=700000"), Some(700000));
        assert_eq!(parse_idle("IDLE used_kb=700000\r"), Some(700000));
        assert_eq!(parse_idle("READY"), None);
        assert_eq!(parse_idle("IDLE used_kb=lots"), None);
    }

    #[test]
    fn lines_arrive_in_pieces() {
        let mut port = pieces([
            Ok(b"REA"),
            Err(ErrorKind::TimedOut.into()),
            Ok(b"DY cpus=1 mem_kb=2 used_kb=1 nics=0 cpu=x\r\nIDLE us"),
            Ok(b"ed_kb=5\n"),
        ]);
        assert_eq!(port.next_line().unwrap(), None, "half a line");
        assert_eq!(port.next_line().unwrap(), None, "nothing arrived in time");
        assert_eq!(port.next_line().unwrap().as_deref(), Some(READY));
        assert_eq!(port.next_line().unwrap().as_deref(), Some("IDLE used_kb=5"));
        assert_eq!(port.next_line().unwrap(), None);
    }

    #[test]
    fn poll_ready_passes_over_other_lines() {
        let mut port = pieces([Ok(
            b"booting\nIDLE used_kb=5\nREADY cpus=1 mem_kb=2 used_kb=1 nics=0 cpu=x\n",
        )]);
        assert_eq!(port.poll_ready().unwrap().unwrap().cpu_name, "x");
        assert_eq!(port.poll_ready().unwrap(), None);
    }

    #[test]
    fn a_runaway_line_is_dropped() {
        static NOISE: [u8; 4096] = [b'z'; 4096];
        let mut list: VecDeque<std::io::Result<&'static [u8]>> =
            (0..40).map(|_| Ok(&NOISE[..])).collect();
        list.push_back(Ok(b"\nREADY cpus=1 mem_kb=2 used_kb=1 nics=0 cpu=x\n"));
        let mut port = GuestPort::new(Pieces(list));
        let mut found = None;
        for _ in 0..50 {
            found = found.or(port.poll_ready().unwrap());
            assert!(port.buffered() <= MAX_LINE, "the buffer stays bounded");
        }
        assert_eq!(found.unwrap().cpu_name, "x");
    }

    #[test]
    fn a_closed_port_gives_nothing_and_waits_a_little() {
        let mut port = pieces([Ok(b"")]);
        let started = Instant::now();
        assert_eq!(port.next_line().unwrap(), None);
        assert!(started.elapsed() >= CLOSED_PORT_WAIT / 2, "must not spin");
    }

    #[test]
    fn a_broken_port_is_an_error() {
        let mut port = pieces([Err(ErrorKind::PermissionDenied.into())]);
        assert!(port.next_line().is_err());
    }
}
