//! Frames: a 4-byte big-endian length, then a kind byte and the payload.
use crate::MAX_FRAME;
use std::io::{self, Read, Write};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A JSON message.
    Msg(Vec<u8>),
    /// File data.
    Chunk(Vec<u8>),
}

#[derive(Debug)]
pub enum ProtoError {
    TooLong(usize),
    Truncated,
    UnknownKind(u8),
    Empty,
    BadMessage(String),
    Io(io::Error),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::TooLong(n) => write!(f, "a frame of {n} bytes is over the limit"),
            ProtoError::Truncated => write!(f, "the stream ended inside a frame"),
            ProtoError::UnknownKind(k) => write!(f, "unknown frame kind {k}"),
            ProtoError::Empty => write!(f, "an empty frame"),
            ProtoError::BadMessage(why) => write!(f, "a message that makes no sense: {why}"),
            ProtoError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ProtoError {}

const KIND_MSG: u8 = 0;
const KIND_CHUNK: u8 = 1;

/// Writes one frame. A frame over `MAX_FRAME` is refused and nothing is
/// written.
pub fn write_frame(w: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let (kind, payload) = match frame {
        Frame::Msg(bytes) => (KIND_MSG, bytes),
        Frame::Chunk(bytes) => (KIND_CHUNK, bytes),
    };
    let len = payload.len() + 1;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame over the limit",
        ));
    }
    let mut head = [0u8; 5];
    head[..4].copy_from_slice(&(len as u32).to_be_bytes());
    head[4] = kind;
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

pub struct FrameReader<R: Read> {
    inner: R,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        FrameReader { inner }
    }

    pub fn into_inner(self) -> R {
        self.inner
    }

    /// The next frame, or `None` at a clean end of the stream.
    pub fn read_frame(&mut self) -> Result<Option<Frame>, ProtoError> {
        let mut len = [0u8; 4];
        match read_full(&mut self.inner, &mut len)? {
            0 => return Ok(None),
            4 => {}
            _ => return Err(ProtoError::Truncated),
        }
        let len = u32::from_be_bytes(len) as usize;
        if len > MAX_FRAME {
            return Err(ProtoError::TooLong(len));
        }
        if len == 0 {
            return Err(ProtoError::Empty);
        }
        let mut body = vec![0u8; len];
        if read_full(&mut self.inner, &mut body)? != len {
            return Err(ProtoError::Truncated);
        }
        let payload = body.split_off(1);
        match body[0] {
            KIND_MSG => Ok(Some(Frame::Msg(payload))),
            KIND_CHUNK => Ok(Some(Frame::Chunk(payload))),
            other => Err(ProtoError::UnknownKind(other)),
        }
    }
}

/// Takes one whole frame off the front of `buf`, if one is there. For
/// readers that collect bytes themselves, such as a port with a read
/// timeout.
pub fn take_frame(buf: &mut Vec<u8>) -> Result<Option<Frame>, ProtoError> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_FRAME {
        return Err(ProtoError::TooLong(len));
    }
    if len == 0 {
        return Err(ProtoError::Empty);
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let kind = buf[4];
    let payload = buf[5..4 + len].to_vec();
    buf.drain(..4 + len);
    match kind {
        KIND_MSG => Ok(Some(Frame::Msg(payload))),
        KIND_CHUNK => Ok(Some(Frame::Chunk(payload))),
        other => Err(ProtoError::UnknownKind(other)),
    }
}

/// Reads until `buf` is full or the stream ends; returns the bytes read.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize, ProtoError> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ProtoError::Io(e)),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrand::XorShift;
    use crate::{GuestMsg, decode};

    fn round(frame: Frame) -> Frame {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &frame).unwrap();
        let mut reader = FrameReader::new(&bytes[..]);
        let back = reader.read_frame().unwrap().unwrap();
        assert!(reader.read_frame().unwrap().is_none());
        back
    }

    #[test]
    fn a_frame_round_trips() {
        for frame in [
            Frame::Msg(b"{\"Ok\":null}".to_vec()),
            Frame::Chunk(vec![7; 70_000]),
            Frame::Chunk(vec![]),
        ] {
            assert_eq!(round(frame.clone()), frame);
        }
    }

    #[test]
    fn a_frame_over_the_limit_is_refused() {
        let mut bytes = ((MAX_FRAME + 1) as u32).to_be_bytes().to_vec();
        bytes.push(1);
        match FrameReader::new(&bytes[..]).read_frame() {
            Err(ProtoError::TooLong(n)) => assert_eq!(n, MAX_FRAME + 1),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_frame_writer_refuses_an_oversized_frame() {
        let mut out = Vec::new();
        assert!(write_frame(&mut out, &Frame::Chunk(vec![0; MAX_FRAME])).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn a_stream_cut_mid_frame_is_an_error() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &Frame::Chunk(vec![1; 100])).unwrap();
        for cut in [1, 3, 4, 5, 50] {
            match FrameReader::new(&bytes[..cut]).read_frame() {
                Err(ProtoError::Truncated) => {}
                other => panic!("cut {cut}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_unknown_kind_byte_is_refused() {
        let bytes = [0, 0, 0, 2, 9, 0];
        assert!(matches!(
            FrameReader::new(&bytes[..]).read_frame(),
            Err(ProtoError::UnknownKind(9))
        ));
        let empty = [0, 0, 0, 0];
        assert!(matches!(
            FrameReader::new(&empty[..]).read_frame(),
            Err(ProtoError::Empty)
        ));
    }

    #[test]
    fn take_frame_waits_for_a_whole_frame() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &Frame::Chunk(vec![5; 10])).unwrap();
        write_frame(&mut bytes, &Frame::Msg(b"{}".to_vec())).unwrap();
        let mut buf = Vec::new();
        for (i, b) in bytes.iter().enumerate() {
            buf.push(*b);
            let got = take_frame(&mut buf).unwrap();
            match i {
                14 => assert_eq!(got, Some(Frame::Chunk(vec![5; 10]))),
                21 => assert_eq!(got, Some(Frame::Msg(b"{}".to_vec()))),
                _ => assert_eq!(got, None, "byte {i}"),
            }
        }
        assert!(buf.is_empty());
        let mut huge = ((MAX_FRAME + 1) as u32).to_be_bytes().to_vec();
        assert!(matches!(take_frame(&mut huge), Err(ProtoError::TooLong(_))));
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut rng = XorShift(0x5eed_1234_abcd_0001);
        for _ in 0..100_000 {
            let bytes = rng.bytes(64);
            let mut reader = FrameReader::new(&bytes[..]);
            while let Ok(Some(frame)) = reader.read_frame() {
                if let Frame::Msg(m) = frame {
                    let _ = decode::<GuestMsg>(&m);
                }
            }
            let _ = decode::<GuestMsg>(&bytes);
            let mut buf = bytes.clone();
            while let Ok(Some(_)) = take_frame(&mut buf) {}
        }
    }
}
