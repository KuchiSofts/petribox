//! The RFB protocol (version 3.8, no password), as QEMU speaks it.

use super::framebuffer::{Framebuffer, check_size};
use super::{Error, Rect, Result};
use std::io::{BufReader, Read, Write};

/// What one server message changed.
#[derive(Debug, PartialEq)]
pub enum Update {
    /// These parts of the screen were drawn.
    Rects(Vec<Rect>),
    /// The screen has a new size; all of it was drawn again.
    Resized,
    Bell,
    /// Nothing that shows.
    Other,
}

pub const ENCODINGS: [i32; 5] = [
    RAW,
    COPY_RECT,
    DESKTOP_SIZE,
    QEMU_EXTENDED_KEY,
    QEMU_POINTER_TYPE,
];
const RAW: i32 = 0;
const COPY_RECT: i32 = 1;
const DESKTOP_SIZE: i32 = -223;
const QEMU_POINTER_TYPE: i32 = -257;
const QEMU_EXTENDED_KEY: i32 = -258;
/// The longest server name or reason text read.
const MAX_TEXT: u32 = 4096;
/// The longest clipboard text skipped over.
const MAX_CUT_TEXT: u32 = 1 << 20;

pub struct Client<S> {
    stream: BufReader<S>,
    pub width: u16,
    pub height: u16,
    #[cfg(test)]
    pub name: String,
    /// The server takes QEMU's extended key events, with scan codes.
    ext_keys: bool,
}

const VERSION: &[u8; 12] = b"RFB 003.008\n";
const SECURITY_NONE: u8 = 1;
/// 32 bits per pixel, depth 24, little-endian true colour with red, green
/// and blue at bits 16, 8 and 0: in memory each pixel is B, G, R, unused.
const PIXEL_FORMAT: [u8; 16] = [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0];

impl<S: Read + Write> Client<S> {
    pub fn handshake(stream: S) -> Result<Client<S>> {
        let mut stream = BufReader::new(stream);
        let mut version = [0u8; 12];
        stream.read_exact(&mut version)?;
        if &version != VERSION {
            return Err(Error::Protocol("an RFB version other than 3.8".into()));
        }
        stream.get_mut().write_all(VERSION)?;
        let count = read_u8(&mut stream)?;
        if count == 0 {
            let reason = read_text(&mut stream)?;
            return Err(Error::Protocol(format!("a refusal: {reason}")));
        }
        let mut types = vec![0u8; usize::from(count)];
        stream.read_exact(&mut types)?;
        if !types.contains(&SECURITY_NONE) {
            return Err(Error::Protocol("a request for a password".into()));
        }
        // Security None, then a shared session, so a second window may watch.
        stream.get_mut().write_all(&[SECURITY_NONE, 1])?;
        if read_u32(&mut stream)? != 0 {
            let reason = read_text(&mut stream).unwrap_or_default();
            return Err(Error::Protocol(format!("a refusal: {reason}")));
        }
        let width = read_u16(&mut stream)?;
        let height = read_u16(&mut stream)?;
        check_size(width, height)?;
        let mut server_format = [0u8; 16];
        stream.read_exact(&mut server_format)?;
        let _name = read_text(&mut stream)?;
        let mut set_format = vec![0, 0, 0, 0];
        set_format.extend_from_slice(&PIXEL_FORMAT);
        stream.get_mut().write_all(&set_format)?;
        Ok(Client {
            stream,
            width,
            height,
            #[cfg(test)]
            name: _name,
            ext_keys: false,
        })
    }

    pub fn set_encodings(&mut self) -> Result<()> {
        let mut m = vec![2, 0];
        m.extend_from_slice(&(ENCODINGS.len() as u16).to_be_bytes());
        for e in ENCODINGS {
            m.extend_from_slice(&e.to_be_bytes());
        }
        self.send(&m)
    }

    #[cfg(test)]
    pub fn request_update(&mut self, incremental: bool) -> Result<()> {
        self.send(&update_request(incremental, self.width, self.height))
    }

    /// The server takes QEMU's extended key events, with scan codes.
    pub fn ext_keys(&self) -> bool {
        self.ext_keys
    }

    #[cfg(test)]
    pub fn read_message(&mut self, fb: &mut Framebuffer) -> Result<Update> {
        self.read_message_with(fb, &mut || Ok(()))
    }

    /// As `read_message`, and runs `on_update` as soon as a screen update
    /// begins, before its pixels are read.
    pub fn read_message_with(
        &mut self,
        fb: &mut Framebuffer,
        on_update: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Update> {
        match read_u8(&mut self.stream)? {
            0 => {
                on_update()?;
                self.read_update(fb)
            }
            1 => {
                // Colour map entries, unused with true colour.
                let mut head = [0u8; 5];
                self.stream.read_exact(&mut head)?;
                let count = u16::from_be_bytes([head[3], head[4]]);
                self.skip(u64::from(count) * 6)?;
                Ok(Update::Other)
            }
            2 => Ok(Update::Bell),
            3 => {
                let mut padding = [0u8; 3];
                self.stream.read_exact(&mut padding)?;
                let len = read_u32(&mut self.stream)?;
                if len > MAX_CUT_TEXT {
                    return Err(Error::Protocol("clipboard text over 1 MiB".into()));
                }
                self.skip(u64::from(len))?;
                Ok(Update::Other)
            }
            kind => Err(Error::Protocol(format!("message type {kind}"))),
        }
    }

    fn read_update(&mut self, fb: &mut Framebuffer) -> Result<Update> {
        let _padding = read_u8(&mut self.stream)?;
        let count = read_u16(&mut self.stream)?;
        let mut rects = Vec::new();
        let mut resized = false;
        let mut row = Vec::new();
        for _ in 0..count {
            let rect = Rect {
                x: read_u16(&mut self.stream)?,
                y: read_u16(&mut self.stream)?,
                w: read_u16(&mut self.stream)?,
                h: read_u16(&mut self.stream)?,
            };
            match read_u32(&mut self.stream)? as i32 {
                RAW => {
                    fb.check(rect)?;
                    row.resize(usize::from(rect.w) * 4, 0);
                    for line in 0..rect.h {
                        self.stream.read_exact(&mut row)?;
                        fb.put_row(rect.x, rect.y + line, &row);
                    }
                    fb.mark(rect);
                    rects.push(rect);
                }
                COPY_RECT => {
                    let (src_x, src_y) = (read_u16(&mut self.stream)?, read_u16(&mut self.stream)?);
                    fb.copy_rect(rect, src_x, src_y)?;
                    rects.push(rect);
                }
                DESKTOP_SIZE => {
                    fb.resize(rect.w, rect.h)?;
                    (self.width, self.height) = (rect.w, rect.h);
                    resized = true;
                }
                QEMU_EXTENDED_KEY => self.ext_keys = true,
                QEMU_POINTER_TYPE => {}
                other => return Err(Error::Protocol(format!("encoding {other}"))),
            }
        }
        Ok(if resized {
            Update::Resized
        } else {
            Update::Rects(rects)
        })
    }

    #[cfg(test)]
    pub fn key(&mut self, down: bool, keysym: u32, scancode: u32) -> Result<()> {
        self.send(&key_event(self.ext_keys, down, keysym, scancode))
    }

    #[cfg(test)]
    pub fn pointer(&mut self, buttons: u8, x: u16, y: u16) -> Result<()> {
        self.send(&pointer_event(buttons, x, y))
    }

    fn send(&mut self, message: &[u8]) -> Result<()> {
        let stream = self.stream.get_mut();
        stream.write_all(message)?;
        stream.flush()?;
        Ok(())
    }

    fn skip(&mut self, n: u64) -> Result<()> {
        let copied = std::io::copy(&mut (&mut self.stream).take(n), &mut std::io::sink())?;
        if copied < n {
            return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        Ok(())
    }
}

/// A request for what changed (`incremental`) or all of a `width` x `height`
/// screen.
pub fn update_request(incremental: bool, width: u16, height: u16) -> Vec<u8> {
    let mut m = vec![3, u8::from(incremental)];
    for v in [0, 0, width, height] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m
}

/// A key going down or up: with its scan code when the server takes
/// QEMU's extended key events (`ext_keys`), else with its keysym only.
pub fn key_event(ext_keys: bool, down: bool, keysym: u32, scancode: u32) -> Vec<u8> {
    let mut m;
    if ext_keys {
        m = vec![255, 0];
        m.extend_from_slice(&u16::from(down).to_be_bytes());
        m.extend_from_slice(&keysym.to_be_bytes());
        m.extend_from_slice(&scancode.to_be_bytes());
    } else {
        m = vec![4, u8::from(down), 0, 0];
        m.extend_from_slice(&keysym.to_be_bytes());
    }
    m
}

/// The pointer at (`x`, `y`) with `buttons` held: bit 0 left, 1 middle,
/// 2 right, 3 wheel up, 4 wheel down.
pub fn pointer_event(buttons: u8, x: u16, y: u16) -> Vec<u8> {
    let mut m = vec![5, buttons];
    m.extend_from_slice(&x.to_be_bytes());
    m.extend_from_slice(&y.to_be_bytes());
    m
}

fn read_u8(r: &mut impl Read) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u16(r: &mut impl Read) -> Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

/// A length-prefixed text, such as the server's name, as plain printable text.
fn read_text(r: &mut impl Read) -> Result<String> {
    let len = read_u32(r)?;
    if len > MAX_TEXT {
        return Err(Error::Protocol("a text over 4 KiB".into()));
    }
    let mut bytes = vec![0u8; len as usize];
    r.read_exact(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes)
        .chars()
        .filter(|c| !c.is_control())
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{self, Cursor};

    /// A stream that gives `input` and keeps what is written.
    pub struct Duplex {
        pub input: Cursor<Vec<u8>>,
        pub output: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What QEMU 10 sent the Task 5 probe for a 1920x1080 sandbox: version
    /// 3.8, security type None, and its default pixel format.
    pub fn qemu_greeting(width: u16, height: u16, name: &str) -> Vec<u8> {
        let mut b = b"RFB 003.008\n".to_vec();
        b.extend_from_slice(&[1, 1]);
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
        b.extend_from_slice(&(name.len() as u32).to_be_bytes());
        b.extend_from_slice(name.as_bytes());
        b
    }

    fn connect(after: &[u8]) -> (Client<Duplex>, Framebuffer) {
        let mut input = qemu_greeting(8, 6, "QEMU (petribox ubuntu ab12cd34)");
        input.extend_from_slice(after);
        let client = Client::handshake(Duplex {
            input: Cursor::new(input),
            output: Vec::new(),
        })
        .unwrap();
        let fb = Framebuffer::new(client.width, client.height).unwrap();
        (client, fb)
    }

    fn update(rects: &[(Rect, i32, Vec<u8>)]) -> Vec<u8> {
        let mut b = vec![0, 0];
        b.extend_from_slice(&(rects.len() as u16).to_be_bytes());
        for (r, encoding, data) in rects {
            for v in [r.x, r.y, r.w, r.h] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b.extend_from_slice(&encoding.to_be_bytes());
            b.extend_from_slice(data);
        }
        b
    }

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    /// BGRX bytes for `n` pixels whose red, green and blue are `seed`,
    /// `seed + 1` and `seed + 2`, counting up per pixel.
    fn bgrx(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .flat_map(|i| {
                let v = seed.wrapping_add(i as u8 * 3);
                [v.wrapping_add(2), v.wrapping_add(1), v, 0]
            })
            .collect()
    }

    fn pixel(fb: &Framebuffer, x: usize, y: usize) -> [u8; 4] {
        let at = (y * usize::from(fb.width) + x) * 4;
        fb.pixels[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn handshake_with_qemu_recording() {
        let input = qemu_greeting(1920, 1080, "QEMU (petribox ubuntu d2f610d8)");
        let client = Client::handshake(Duplex {
            input: Cursor::new(input),
            output: Vec::new(),
        })
        .unwrap();
        assert_eq!((client.width, client.height), (1920, 1080));
        assert_eq!(client.name, "QEMU (petribox ubuntu d2f610d8)");
        let out = &client.stream.get_ref().output;
        assert_eq!(&out[..12], b"RFB 003.008\n");
        assert_eq!(
            &out[12..14],
            &[1, 1],
            "security None, then a shared session"
        );
        let set_pixel_format = [
            0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ];
        assert_eq!(&out[14..34], &set_pixel_format);
    }

    #[test]
    fn a_server_asking_for_a_password_is_refused() {
        let mut vnc_auth = b"RFB 003.008\n".to_vec();
        vnc_auth.extend_from_slice(&[1, 2]);
        let mut old = b"RFB 003.003\n".to_vec();
        old.extend_from_slice(&1u32.to_be_bytes());
        for input in [vnc_auth, old] {
            let result = Client::handshake(Duplex {
                input: Cursor::new(input),
                output: Vec::new(),
            });
            assert!(
                matches!(result, Err(Error::Protocol(_))),
                "{:?}",
                result.err()
            );
        }
    }

    #[test]
    fn a_huge_screen_is_refused() {
        let result = Client::handshake(Duplex {
            input: Cursor::new(qemu_greeting(7681, 1080, "big")),
            output: Vec::new(),
        });
        assert!(matches!(result, Err(Error::Protocol(_))));
    }

    #[test]
    fn encodings_are_asked_for_in_order() {
        let (mut client, _) = connect(&[]);
        client.stream.get_mut().output.clear();
        client.set_encodings().unwrap();
        let out = &client.stream.get_ref().output;
        let mut want = vec![2, 0, 0, 5];
        for e in [0i32, 1, -223, -258, -257] {
            want.extend_from_slice(&e.to_be_bytes());
        }
        assert_eq!(out, &want);
    }

    #[test]
    fn raw_rect_lands_in_the_framebuffer() {
        let (mut client, mut fb) = connect(&update(&[(rect(1, 1, 2, 1), RAW, bgrx(2, 10))]));
        let got = client.read_message(&mut fb).unwrap();
        assert_eq!(got, Update::Rects(vec![rect(1, 1, 2, 1)]));
        assert_eq!(pixel(&fb, 1, 1), [10, 11, 12, 255]);
        assert_eq!(pixel(&fb, 2, 1), [13, 14, 15, 255]);
        assert_eq!(pixel(&fb, 0, 0), [0, 0, 0, 0], "the rest is untouched");
        assert_eq!(fb.take_dirty(), Some(rect(1, 1, 2, 1)));
        assert_eq!(fb.dirty(), None);
    }

    #[test]
    fn copyrect_copies_overlapping_areas() {
        let mut src = Vec::new();
        src.extend_from_slice(&0u16.to_be_bytes());
        src.extend_from_slice(&0u16.to_be_bytes());
        let (mut client, mut fb) = connect(&update(&[
            (rect(0, 0, 8, 6), RAW, bgrx(48, 0)),
            (rect(1, 1, 3, 3), COPY_RECT, src),
        ]));
        let before: Vec<[u8; 4]> = (0..3)
            .flat_map(|y| (0..3).map(move |x| (x, y)))
            .map(|(x, y)| pixel(&fb, x, y))
            .collect();
        assert!(before.iter().all(|p| *p == [0, 0, 0, 0]));
        let mut whole = Framebuffer::new(8, 6).unwrap();
        whole.put_bgrx(rect(0, 0, 8, 6), &bgrx(48, 0)).unwrap();
        client.read_message(&mut fb).unwrap();
        for y in 0..3 {
            for x in 0..3 {
                assert_eq!(
                    pixel(&fb, x + 1, y + 1),
                    pixel(&whole, x, y),
                    "({x}, {y}) moved down and right"
                );
            }
        }
        assert_eq!(
            pixel(&fb, 0, 0),
            pixel(&whole, 0, 0),
            "outside the target stays"
        );
    }

    #[test]
    fn desktop_size_resizes_and_marks_everything_dirty() {
        let (mut client, mut fb) =
            connect(&update(&[(rect(0, 0, 1280, 720), DESKTOP_SIZE, vec![])]));
        assert_eq!(client.read_message(&mut fb).unwrap(), Update::Resized);
        assert_eq!(
            (fb.width, fb.height, fb.pixels.len()),
            (1280, 720, 1280 * 720 * 4)
        );
        assert_eq!((client.width, client.height), (1280, 720));
        assert_eq!(fb.dirty(), Some(rect(0, 0, 1280, 720)));
    }

    #[test]
    fn a_rect_outside_the_screen_is_refused() {
        for (r, encoding, data) in [
            (rect(7, 5, 2, 1), RAW, bgrx(2, 0)),
            (rect(0, 0, 9, 1), RAW, bgrx(9, 0)),
            (
                rect(0, 0, 2, 2),
                COPY_RECT,
                [7u16.to_be_bytes(), 5u16.to_be_bytes()].concat(),
            ),
            (rect(0, 0, 8000, 10), DESKTOP_SIZE, vec![]),
        ] {
            let (mut client, mut fb) = connect(&update(&[(r, encoding, data)]));
            let got = client.read_message(&mut fb);
            assert!(
                matches!(got, Err(Error::Protocol(_))),
                "{r:?} {encoding}: {got:?}"
            );
        }
    }

    #[test]
    fn bell_and_clipboard_are_read_past() {
        let mut after = vec![2];
        after.extend_from_slice(&[3, 0, 0, 0]);
        after.extend_from_slice(&5u32.to_be_bytes());
        after.extend_from_slice(b"hello");
        after.extend_from_slice(&update(&[(rect(0, 0, 1, 1), RAW, bgrx(1, 1))]));
        let (mut client, mut fb) = connect(&after);
        assert_eq!(client.read_message(&mut fb).unwrap(), Update::Bell);
        assert_eq!(client.read_message(&mut fb).unwrap(), Update::Other);
        assert_eq!(
            client.read_message(&mut fb).unwrap(),
            Update::Rects(vec![rect(0, 0, 1, 1)])
        );
    }

    #[test]
    fn keys_use_scan_codes_once_the_server_takes_them() {
        let (mut client, mut fb) =
            connect(&update(&[(rect(0, 0, 0, 0), QEMU_EXTENDED_KEY, vec![])]));
        client.stream.get_mut().output.clear();
        client.key(true, 0x61, 0x1E).unwrap();
        assert_eq!(
            client.stream.get_ref().output,
            [4, 1, 0, 0, 0, 0, 0, 0x61],
            "plain key event before"
        );
        client.read_message(&mut fb).unwrap();
        client.stream.get_mut().output.clear();
        client.key(false, 0x61, 0x1E).unwrap();
        assert_eq!(
            client.stream.get_ref().output,
            [255, 0, 0, 0, 0, 0, 0, 0x61, 0, 0, 0, 0x1E]
        );
    }

    #[test]
    fn an_update_request_covers_the_whole_screen() {
        let (mut client, _) = connect(&[]);
        client.stream.get_mut().output.clear();
        client.request_update(true).unwrap();
        assert_eq!(
            client.stream.get_ref().output,
            [3, 1, 0, 0, 0, 0, 0, 8, 0, 6]
        );
    }

    #[test]
    fn pointer_events_carry_buttons_and_position() {
        let (mut client, _) = connect(&[]);
        client.stream.get_mut().output.clear();
        client.pointer(1, 300, 2).unwrap();
        assert_eq!(client.stream.get_ref().output, [5, 1, 1, 44, 0, 2]);
    }

    /// Run with `cargo test --release -p petribox-gui full_hd -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing, meaningful in a release build only"]
    fn a_full_hd_frame_decodes_and_converts_fast() {
        let mut input = qemu_greeting(1920, 1080, "speed");
        let frame = update(&[(rect(0, 0, 1920, 1080), RAW, bgrx(1920 * 1080, 7))]);
        for _ in 0..10 {
            input.extend_from_slice(&frame);
        }
        let mut client = Client::handshake(Duplex {
            input: Cursor::new(input),
            output: Vec::new(),
        })
        .unwrap();
        let mut fb = Framebuffer::new(1920, 1080).unwrap();
        let mut slowest = std::time::Duration::ZERO;
        for _ in 0..10 {
            let began = std::time::Instant::now();
            client.read_message(&mut fb).unwrap();
            let image = eframe::egui::ColorImage::from_rgba_unmultiplied([1920, 1080], &fb.pixels);
            std::hint::black_box(&image);
            slowest = slowest.max(began.elapsed());
        }
        eprintln!("slowest full 1920x1080 frame, decode and image: {slowest:?}");
        assert!(
            slowest < std::time::Duration::from_millis(15),
            "{slowest:?}"
        );
    }

    #[test]
    fn random_server_bytes_never_panic() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let real = update(&[
            (rect(0, 0, 2, 2), RAW, bgrx(4, 0)),
            (rect(1, 1, 1, 1), COPY_RECT, vec![0; 4]),
        ]);
        for n in 0..20_000 {
            let mut bytes: Vec<u8> = if n % 2 == 0 {
                (0..next() % 300).map(|_| next() as u8).collect()
            } else {
                let mut b = real.clone();
                for _ in 0..3 {
                    let at = next() as usize % b.len();
                    b[at] = next() as u8;
                }
                b
            };
            if n % 7 == 0 {
                // A damaged greeting, too.
                let mut g = qemu_greeting(8, 6, "x");
                let at = next() as usize % g.len();
                g[at] = next() as u8;
                let _ = Client::handshake(Duplex {
                    input: Cursor::new(g),
                    output: Vec::new(),
                });
            }
            bytes.truncate(next() as usize % (bytes.len() + 1));
            let (mut client, mut fb) = connect(&bytes);
            while client.read_message(&mut fb).is_ok() {}
        }
    }

    /// Connects to a running sandbox's screen and reports whether QEMU takes
    /// extended key events. Start one first: `petri run ubuntu -d`.
    #[test]
    #[ignore = "needs a running sandbox"]
    fn real_qemu_takes_extended_keys() {
        use petribox_core::paths::DataPaths;
        use std::time::Duration;
        let paths = DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap();
        let running = petribox_core::control::running(&paths, Duration::from_secs(2)).unwrap();
        let socket = running[0].display.clone().expect("a screen");
        let stream = petribox_core::os::connect_retry(&socket, Duration::from_secs(2)).unwrap();
        let mut client = Client::handshake(stream).unwrap();
        client.set_encodings().unwrap();
        let mut fb = Framebuffer::new(client.width, client.height).unwrap();
        client.request_update(false).unwrap();
        for n in 0..3 {
            let update = client.read_message(&mut fb).unwrap();
            eprintln!("message {n}: {update:?}, ext_keys {}", client.ext_keys());
        }
        assert!(client.ext_keys());
        // How many changed frames QEMU sends a second, read as fast as they
        // come, with the next one asked for as each begins.
        let writer = std::sync::Mutex::new(client.stream.get_ref().try_clone().unwrap());
        let (w, h) = (client.width, client.height);
        client.request_update(true).unwrap();
        let (mut frames, mut rects, began) = (0u32, 0usize, std::time::Instant::now());
        while began.elapsed() < Duration::from_secs(5) {
            let mut ask = || {
                writer
                    .lock()
                    .unwrap()
                    .write_all(&update_request(true, w, h))?;
                Ok(())
            };
            if let Update::Rects(r) = client.read_message_with(&mut fb, &mut ask).unwrap()
                && !r.is_empty()
            {
                frames += 1;
                rects += r.len();
            }
        }
        let secs = began.elapsed().as_secs_f64();
        eprintln!(
            "raw: {:.1} frames a second, {:.1} rects a frame",
            f64::from(frames) / secs,
            rects as f64 / f64::from(frames.max(1))
        );
    }
}
