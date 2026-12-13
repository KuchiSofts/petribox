//! The sandbox screen as a texture. A reader thread talks VNC with QEMU and
//! hands each changed rectangle to the UI through a channel, then asks for a
//! repaint; the UI uploads only that rectangle. Keys and the pointer go back
//! over the same socket, behind one lock, so messages never interleave.

use crate::screen::KeyEvent;
use crate::vnc::framebuffer::Framebuffer;
use crate::vnc::rfb::{self, Client, Update};
use crate::vnc::{self, Rect};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};

/// Changed rectangles waiting for the UI. A full reader waits, which slows
/// the guest's updates to what the window can show.
const QUEUE: usize = 4;
const INITIAL_CONNECT: std::time::Duration = std::time::Duration::from_secs(45);
/// When QEMU restarts in the same run folder (for example during a Windows
/// ISO install), keep trying to reconnect to `vnc.sock` for this long.
const RECONNECT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
const RETRY_SLEEP: std::time::Duration = std::time::Duration::from_millis(50);

/// Pointer buttons as VNC numbers them.
pub const LEFT: u8 = 1;
pub const MIDDLE: u8 = 2;
pub const RIGHT: u8 = 4;
const WHEEL_UP: u8 = 8;
const WHEEL_DOWN: u8 = 16;

/// One changed part of the screen, as RGBA rows.
struct Frame {
    screen: (u16, u16),
    rect: Rect,
    rgba: Vec<u8>,
}

type Writer = Arc<Mutex<Option<Box<dyn Write + Send>>>>;
type Closer = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

pub struct Display {
    frames: Receiver<Frame>,
    writer: Writer,
    /// Set once the handshake is over; input sent before it is dropped.
    ready: Arc<AtomicBool>,
    ext_keys: Arc<AtomicBool>,
    /// Set on drop so a background connect loop stops right away.
    stop: Arc<AtomicBool>,
    /// Why the connection ended, once it has.
    ended: Arc<Mutex<Option<String>>>,
    shutdown: Closer,
    texture: Option<TextureHandle>,
    size: Option<(u16, u16)>,
    buttons: u8,
    pointer: Option<(u16, u16)>,
}

impl Display {
    /// Connects to QEMU's VNC socket at `path` on a background thread, so
    /// opening a sandbox window never stalls the UI.
    pub fn connect(path: &std::path::Path, ctx: egui::Context) -> Display {
        let (tx, frames) = sync_channel(QUEUE);
        let writer: Writer = Arc::new(Mutex::new(None));
        let shutdown: Closer = Arc::new(Mutex::new(None));
        let ready = Arc::new(AtomicBool::new(false));
        let ext_keys = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(Mutex::new(None));
        let path = path.to_path_buf();
        let thread = Reader {
            tx,
            writer: writer.clone(),
            ready: ready.clone(),
            ext_keys: ext_keys.clone(),
            ctx: ctx.clone(),
        };
        let (why, closer, cancel) = (ended.clone(), shutdown.clone(), stop.clone());
        let _ = std::thread::Builder::new()
            .name("petribox-vnc".into())
            .spawn(move || {
                let mut deadline = std::time::Instant::now() + INITIAL_CONNECT;
                let mut connected_once = false;
                let mut last_error: Option<String> = None;
                loop {
                    let stream = loop {
                        if cancel.load(Ordering::SeqCst) {
                            return;
                        }
                        if connected_once && !path.parent().is_some_and(std::path::Path::is_dir) {
                            *why.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(last_error.unwrap_or_else(|| "The screen closed.".into()));
                            ctx.request_repaint();
                            return;
                        }
                        match petribox_core::os::UnixStream::connect(&path) {
                            Ok(stream) => break stream,
                            Err(_) if std::time::Instant::now() < deadline => {
                                std::thread::sleep(RETRY_SLEEP);
                            }
                            Err(e) => {
                                let msg = last_error.unwrap_or_else(|| {
                                    format!("The screen could not be opened: {e}")
                                });
                                *why.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                                ctx.request_repaint();
                                return;
                            }
                        }
                    };
                    let (out, shut) = match (stream.try_clone(), stream.try_clone()) {
                        (Ok(out), Ok(shut)) => (out, shut),
                        (Err(e), _) | (_, Err(e)) => {
                            *why.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(format!("The screen could not be opened: {e}"));
                            ctx.request_repaint();
                            return;
                        }
                    };
                    *thread.writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(out));
                    *closer.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
                        let _ = shut.shutdown(std::net::Shutdown::Both);
                    }));
                    if cancel.load(Ordering::SeqCst) {
                        if let Some(f) = closer.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            f();
                        }
                        return;
                    }
                    let error = thread.run(stream);
                    let was_ready = thread.ready.swap(false, Ordering::AcqRel);
                    thread.ext_keys.store(false, Ordering::Relaxed);
                    *thread.writer.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    *closer.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    last_error = Some(error.to_string());
                    if was_ready {
                        connected_once = true;
                        deadline = std::time::Instant::now() + RECONNECT_LIMIT;
                    }
                    if !path.parent().is_some_and(std::path::Path::is_dir)
                        || std::time::Instant::now() >= deadline
                    {
                        *why.lock().unwrap_or_else(|e| e.into_inner()) = last_error;
                        ctx.request_repaint();
                        return;
                    }
                    std::thread::sleep(RETRY_SLEEP);
                }
            });
        Display {
            frames,
            writer,
            ready,
            ext_keys,
            stop,
            ended,
            shutdown,
            texture: None,
            size: None,
            buttons: 0,
            pointer: None,
        }
    }

    /// Starts the reader thread on `stream`; `writer` is the same socket.
    /// `shutdown` ends a read that is waiting, so the thread stops.
    #[cfg(test)]
    pub fn start<S: Read + Write + Send + 'static>(
        stream: S,
        writer: Box<dyn Write + Send>,
        ctx: egui::Context,
        shutdown: impl Fn() + Send + 'static,
    ) -> Display {
        let (tx, frames) = sync_channel(QUEUE);
        let writer: Writer = Arc::new(Mutex::new(Some(writer)));
        let shutdown: Closer = Arc::new(Mutex::new(Some(Box::new(shutdown))));
        let ready = Arc::new(AtomicBool::new(false));
        let ext_keys = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(Mutex::new(None));
        let thread = Reader {
            tx,
            writer: writer.clone(),
            ready: ready.clone(),
            ext_keys: ext_keys.clone(),
            ctx,
        };
        let why = ended.clone();
        let ctx = thread.ctx.clone();
        std::thread::spawn(move || {
            let error = thread.run(stream);
            *why.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.to_string());
            ctx.request_repaint();
        });
        Display {
            frames,
            writer,
            ready,
            ext_keys,
            stop,
            ended,
            shutdown,
            texture: None,
            size: None,
            buttons: 0,
            pointer: None,
        }
    }

    /// Uploads what changed since the last frame. True when anything did.
    pub fn update(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        loop {
            let frame = match self.frames.try_recv() {
                Ok(frame) => frame,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return changed,
            };
            changed = true;
            let (w, h) = frame.screen;
            let image = ColorImage::from_rgba_premultiplied(
                [usize::from(frame.rect.w), usize::from(frame.rect.h)],
                &frame.rgba,
            );
            let options = TextureOptions::LINEAR;
            if self.size != Some(frame.screen) || self.texture.is_none() {
                let full = frame.rect == (Rect { x: 0, y: 0, w, h });
                let base = if full {
                    image.clone()
                } else {
                    ColorImage::filled([usize::from(w), usize::from(h)], egui::Color32::BLACK)
                };
                self.texture = Some(ctx.load_texture("sandbox screen", base, options));
                self.size = Some(frame.screen);
                if full {
                    continue;
                }
            }
            if let Some(texture) = &mut self.texture {
                let at = [usize::from(frame.rect.x), usize::from(frame.rect.y)];
                texture.set_partial(at, image, options);
            }
        }
    }

    pub fn texture(&self) -> Option<&TextureHandle> {
        self.texture.as_ref()
    }

    /// The guest's screen size, once the first frame is in.
    pub fn size(&self) -> Option<(u16, u16)> {
        self.size
    }

    /// Why the screen connection ended, once it has.
    pub fn ended(&self) -> Option<String> {
        self.ended.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn keys(&self, events: &[KeyEvent]) {
        let ext = self.ext_keys.load(Ordering::Relaxed);
        let mut bytes = Vec::new();
        for (down, key) in events {
            bytes.extend(rfb::key_event(ext, *down, key.keysym, key.scancode));
        }
        self.send(&bytes);
    }

    /// The pointer at guest pixel `at` with `buttons` held. Sends nothing
    /// when neither changed.
    pub fn pointer(&mut self, at: (u16, u16), buttons: u8) {
        if self.pointer == Some(at) && self.buttons == buttons {
            return;
        }
        self.pointer = Some(at);
        self.buttons = buttons;
        self.send(&rfb::pointer_event(buttons, at.0, at.1));
    }

    /// One notch of the wheel at the last pointer position.
    pub fn wheel(&mut self, up: bool) {
        let Some((x, y)) = self.pointer else {
            return;
        };
        let notch = if up { WHEEL_UP } else { WHEEL_DOWN };
        let mut bytes = rfb::pointer_event(self.buttons | notch, x, y);
        bytes.extend(rfb::pointer_event(self.buttons, x, y));
        self.send(&bytes);
    }

    fn send(&self, bytes: &[u8]) {
        if bytes.is_empty() || !self.ready.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(writer) = guard.as_mut() {
            // A failed write shows up as the reader's error.
            let _ = writer.write_all(bytes).and_then(|()| writer.flush());
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(f) = self
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f();
        }
    }
}

struct Reader {
    tx: SyncSender<Frame>,
    writer: Writer,
    ready: Arc<AtomicBool>,
    ext_keys: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl Reader {
    /// Runs until the connection ends; returns why.
    fn run<S: Read + Write>(&self, stream: S) -> vnc::Error {
        let mut client = match Client::handshake(stream) {
            Ok(client) => client,
            Err(e) => return e,
        };
        if let Err(e) = client.set_encodings() {
            return e;
        }
        let mut fb = match Framebuffer::new(client.width, client.height) {
            Ok(fb) => fb,
            Err(e) => return e,
        };
        self.ready.store(true, Ordering::Release);
        if let Err(e) = self.write(&rfb::update_request(false, fb.width, fb.height)) {
            return e;
        }
        loop {
            // The next request goes out as this frame starts to arrive, so
            // one is always waiting at QEMU's next refresh.
            let (w, h) = (fb.width, fb.height);
            let mut ask_next = || self.write(&rfb::update_request(true, w, h));
            let update = match client.read_message_with(&mut fb, &mut ask_next) {
                Ok(update) => update,
                Err(e) => return e,
            };
            self.ext_keys.store(client.ext_keys(), Ordering::Relaxed);
            if !matches!(update, Update::Rects(_) | Update::Resized) {
                continue;
            }
            if let Some(rect) = fb.take_dirty() {
                let frame = Frame {
                    screen: (fb.width, fb.height),
                    rect,
                    rgba: rows(&fb, rect),
                };
                if self.tx.send(frame).is_err() {
                    return vnc::Error::Protocol("nothing after the window closed".into());
                }
                self.ctx.request_repaint();
            }
            if matches!(update, Update::Resized)
                && let Err(e) = self.write(&rfb::update_request(true, fb.width, fb.height))
            {
                // The request sent at the start named the old size.
                return e;
            }
        }
    }

    fn write(&self, bytes: &[u8]) -> vnc::Result<()> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = guard.as_mut() else {
            return Err(vnc::Error::Io(std::io::ErrorKind::NotConnected.into()));
        };
        writer.write_all(bytes)?;
        writer.flush()?;
        Ok(())
    }
}

/// The RGBA rows of `rect`.
fn rows(fb: &Framebuffer, rect: Rect) -> Vec<u8> {
    let stride = usize::from(fb.width) * 4;
    let (x, w) = (usize::from(rect.x) * 4, usize::from(rect.w) * 4);
    let mut out = Vec::with_capacity(w * usize::from(rect.h));
    for y in usize::from(rect.y)..usize::from(rect.y) + usize::from(rect.h) {
        let start = y * stride + x;
        out.extend_from_slice(&fb.pixels[start..start + w]);
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::screen::{CTRL, combo};
    use crate::vnc::rfb::tests::qemu_greeting;
    use std::io;
    use std::sync::mpsc::{Sender, channel};
    use std::time::{Duration, Instant};

    /// A fake QEMU: serves `script`, then waits for more until it is dropped.
    pub struct FakeServer {
        script: io::Cursor<Vec<u8>>,
        more: Receiver<Vec<u8>>,
    }

    impl Read for FakeServer {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            loop {
                let n = self.script.read(buf)?;
                if n > 0 {
                    return Ok(n);
                }
                match self.more.recv() {
                    Ok(bytes) => self.script = io::Cursor::new(bytes),
                    Err(_) => return Ok(0),
                }
            }
        }
    }

    impl Write for FakeServer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What the client wrote after its handshake.
    #[derive(Clone, Default)]
    pub struct Sent(pub Arc<Mutex<Vec<u8>>>);

    impl Write for Sent {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// An 8 x 6 screen, all of it sent once, then nothing changes.
    pub fn still_screen(ctx: &egui::Context) -> (Display, Sender<Vec<u8>>, Sent) {
        let mut script = qemu_greeting(8, 6, "QEMU (petribox ubuntu ab12cd34)");
        script.extend(full_update(8, 6, 0x40));
        let (more_tx, more) = channel();
        let sent = Sent::default();
        let server = FakeServer {
            script: io::Cursor::new(script),
            more,
        };
        let display = Display::start(server, Box::new(sent.clone()), ctx.clone(), || {});
        (display, more_tx, sent)
    }

    fn full_update(w: u16, h: u16, value: u8) -> Vec<u8> {
        let mut b = vec![0, 0, 0, 1];
        for v in [0, 0, w, h] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&0i32.to_be_bytes());
        b.extend(
            std::iter::repeat_n([value, value, value, 0], usize::from(w) * usize::from(h))
                .flatten(),
        );
        b
    }

    pub fn wait_for_screen(display: &mut Display, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !display.update(ctx) {
            assert!(Instant::now() < deadline, "no frame: {:?}", display.ended());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_first_frame_becomes_the_texture() {
        let ctx = egui::Context::default();
        let (mut display, _more, _) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        assert_eq!(display.size(), Some((8, 6)));
        assert_eq!(display.texture().unwrap().resolution(), [8usize, 6]);
        assert!(!display.update(&ctx), "nothing new");
    }

    #[test]
    fn only_the_changed_rect_is_sent_to_the_ui() {
        let ctx = egui::Context::default();
        let (mut display, more, _) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        let mut b = vec![0, 0, 0, 1];
        for v in [2u16, 1, 3, 2] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&0i32.to_be_bytes());
        b.extend([0u8; 6 * 4]);
        more.send(b).unwrap();
        let frame = display.frames.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            frame.rect,
            Rect {
                x: 2,
                y: 1,
                w: 3,
                h: 2
            }
        );
        assert_eq!(frame.rgba.len(), 3 * 2 * 4);
    }

    /// QEMU sends a frame only when a request is waiting at its refresh
    /// tick, and slows its ticks when none is. So the next frame is asked
    /// for as soon as one begins to arrive, before its pixels are read.
    #[test]
    fn the_next_frame_is_asked_for_before_this_one_is_read() {
        let ctx = egui::Context::default();
        let (mut display, more, sent) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        let asks = |sent: &Sent| {
            let next = rfb::update_request(true, 8, 6);
            let bytes = sent.0.lock().unwrap().clone();
            bytes
                .windows(next.len())
                .filter(|w| *w == next.as_slice())
                .count()
        };
        let before = asks(&sent);
        // A frame's header, with its pixels still on the way.
        let mut head = vec![0, 0, 0, 1];
        for v in [0u16, 0, 1, 1] {
            head.extend_from_slice(&v.to_be_bytes());
        }
        head.extend_from_slice(&0i32.to_be_bytes());
        more.send(head).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while asks(&sent) == before {
            assert!(
                Instant::now() < deadline,
                "no request before the pixels came"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        more.send(vec![0u8; 4]).unwrap();
        let frame = display.frames.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            frame.rect,
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1
            }
        );
    }

    #[test]
    fn input_waits_for_the_handshake_and_is_never_split() {
        let ctx = egui::Context::default();
        let (mut display, _more, sent) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        let before = sent.0.lock().unwrap().len();
        display.keys(&combo(&[CTRL]));
        display.pointer((3, 4), LEFT);
        display.pointer((3, 4), LEFT);
        let bytes = sent.0.lock().unwrap()[before..].to_vec();
        // Two keys of 8 bytes (no extended keys yet), one pointer of 6, and
        // perhaps update requests of 10 between them, never inside them.
        let mut rest = bytes.as_slice();
        let mut kinds = Vec::new();
        while let Some(&kind) = rest.first() {
            let len = match kind {
                4 => 8,
                5 => 6,
                3 => 10,
                other => panic!("message type {other} in {bytes:?}"),
            };
            kinds.push(kind);
            rest = &rest[len..];
        }
        kinds.retain(|k| *k != 3);
        assert_eq!(kinds, [4, 4, 5], "the same pointer twice is sent once");
    }

    #[test]
    fn a_closed_connection_says_why() {
        let ctx = egui::Context::default();
        let (mut display, more, _) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        drop(more);
        let deadline = Instant::now() + Duration::from_secs(5);
        while display.ended().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(display.ended().unwrap().contains("screen connection"));
    }

    #[test]
    fn connect_returns_immediately_and_stops_cleanly_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-vnc.sock");
        let ctx = egui::Context::default();
        let began = Instant::now();
        let display = Display::connect(&missing, ctx);
        assert!(
            began.elapsed() < Duration::from_millis(500),
            "connect must not block the UI thread"
        );
        assert!(display.texture().is_none());
        assert!(display.ended().is_none());
        drop(display);
    }

    #[test]
    fn reconnects_when_the_server_restarts_in_the_same_run_folder() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("vnc.sock");
        let sock_server = sock.clone();
        let (phase1_done_tx, phase1_done_rx) = channel();

        let server = std::thread::spawn(move || {
            // First QEMU instance serves an 8x6 frame, then exits for a guest restart.
            let listener = petribox_core::os::UnixListener::bind(&sock_server).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            let mut greeting = qemu_greeting(8, 6, "QEMU (install 1)");
            greeting.extend(full_update(8, 6, 0x20));
            stream.write_all(&greeting).unwrap();
            stream.flush().unwrap();
            phase1_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(stream);
            drop(listener);
            let _ = std::fs::remove_file(&sock_server);
            // Brief gap while the supervisor starts the next QEMU process.
            std::thread::sleep(Duration::from_millis(120));

            // Second QEMU instance binds the same vnc.sock and serves a 10x8 frame.
            let listener = petribox_core::os::UnixListener::bind(&sock_server).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            let mut greeting = qemu_greeting(10, 8, "QEMU (install 2)");
            greeting.extend(full_update(10, 8, 0x90));
            stream.write_all(&greeting).unwrap();
            stream.flush().unwrap();
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf);
            std::thread::sleep(Duration::from_millis(300));
        });

        let ctx = egui::Context::default();
        let mut display = Display::connect(&sock, ctx.clone());
        wait_for_screen(&mut display, &ctx);
        assert_eq!(display.size(), Some((8, 6)));

        phase1_done_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while display.size() != Some((10, 8)) {
            assert!(
                Instant::now() < deadline,
                "display never reconnected: ended={:?}",
                display.ended()
            );
            display.update(&ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(display.ended().is_none());
        drop(display);
        server.join().unwrap();
    }

    #[test]
    fn stops_reconnecting_when_the_run_folder_disappears() {
        let parent = tempfile::tempdir().unwrap();
        let run_dir = parent.path().join("run1");
        std::fs::create_dir(&run_dir).unwrap();
        let sock = run_dir.join("vnc.sock");
        let listener = petribox_core::os::UnixListener::bind(&sock).unwrap();

        let ctx = egui::Context::default();
        let mut display = Display::connect(&sock, ctx.clone());
        let (mut stream, _) = listener.accept().unwrap();
        let mut greeting = qemu_greeting(8, 6, "QEMU (ending)");
        greeting.extend(full_update(8, 6, 0x40));
        stream.write_all(&greeting).unwrap();
        stream.flush().unwrap();
        wait_for_screen(&mut display, &ctx);

        drop(stream);
        drop(listener);
        std::fs::remove_dir_all(&run_dir).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while display.ended().is_none() {
            assert!(
                Instant::now() < deadline,
                "display never noticed folder removal"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Frames a second that reach the window while the guest's screen moves.
    /// Start a sandbox, run `yes` in its terminal, then
    /// `cargo test --release -p petribox-gui real_screen_rate -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a running sandbox with something moving on screen"]
    fn real_screen_rate_with_motion() {
        use petribox_core::paths::DataPaths;
        use std::time::{Duration, Instant};
        let paths = DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap();
        let running = petribox_core::control::running(&paths, Duration::from_secs(2)).unwrap();
        let socket = running[0].display.clone().expect("a screen");
        let ctx = egui::Context::default();
        let mut display = Display::connect(&socket, ctx.clone());
        wait_for_screen(&mut display, &ctx);
        let (mut frames, began) = (0u32, Instant::now());
        while began.elapsed() < Duration::from_secs(5) {
            if display.update(&ctx) {
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let fps = f64::from(frames) / began.elapsed().as_secs_f64();
        eprintln!("{fps:.1} frames a second");
        // The software-drawn guest desktop gives about 20 frames a second;
        // the window shows each of them (docs/measurements.md).
        assert!(fps >= 15.0, "{fps:.1}");
    }
}
