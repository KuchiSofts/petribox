//! TCP from the guest. The guest's connections end in a smoltcp interface;
//! each one is relayed to a host connection made by a `Connector`, which
//! only ever sees addresses the policy allows. This file holds the parts
//! around one connection; `serve` runs them.
use crate::udp::Waker;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{Socket, State};
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddrV4, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::time::{Duration, Instant};

/// At most this many guest connections, open or connecting, at once.
pub const MAX_SOCKETS: usize = 256;
/// The send and the receive buffer of each guest connection.
pub const BUFFER: usize = 256 * 1024;
/// A connection with no data either way for this long is closed.
pub const IDLE: Duration = Duration::from_secs(300);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Data moves between the threads in chunks of at most this size...
const CHUNK: usize = 16 * 1024;
/// ...and at most this many chunks wait in each direction.
const CHUNKS: usize = 16;
pub(crate) const THREAD_STACK: usize = 64 * 1024;
/// How often a blocked host reader looks whether its connection is gone.
const READER_CHECK: Duration = Duration::from_secs(1);
/// A host that takes no data for this long loses the connection.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// Opens host connections for the guest.
pub trait Connector: Send + Sync {
    fn connect(&self, to: SocketAddrV4, timeout: Duration) -> io::Result<TcpStream>;
}

pub struct SystemConnector;

impl Connector for SystemConnector {
    fn connect(&self, to: SocketAddrV4, timeout: Duration) -> io::Result<TcpStream> {
        TcpStream::connect_timeout(&to.into(), timeout)
    }
}

/// One guest connection: the guest's end and the address it asked for.
pub type Key = (SocketAddrV4, SocketAddrV4);

/// Ethernet frames into and out of a smoltcp interface.
#[derive(Default)]
pub(crate) struct Queue {
    pub rx: VecDeque<Vec<u8>>,
    pub tx: Vec<Vec<u8>>,
}

impl Device for Queue {
    type RxToken<'a>
        = Rx
    where
        Self: 'a;
    type TxToken<'a>
        = Tx<'a>
    where
        Self: 'a;

    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(Rx, Tx<'_>)> {
        let frame = self.rx.pop_front()?;
        Some((Rx(frame), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = crate::MTU + 14;
        caps
    }
}

pub(crate) struct Rx(Vec<u8>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

pub(crate) struct Tx<'a>(&'a mut Vec<Vec<u8>>);

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let result = f(&mut frame);
        self.0.push(frame);
        result
    }
}

pub(crate) fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(THREAD_STACK)
        .spawn(body)
        .map(drop)
}

/// The host end of one relayed connection, with a reader and a writer
/// thread. Bounded channels between them and the stack give backpressure
/// both ways: a slow host shrinks the guest's window, a slow guest stops
/// the host reader.
pub(crate) struct Relay {
    stream: TcpStream,
    closed: Arc<AtomicBool>,
    to_host: Option<SyncSender<Vec<u8>>>,
    from_host: Receiver<Vec<u8>>,
    /// Guest data waiting for room toward the host.
    outgoing: Option<Vec<u8>>,
    /// Host data, and how much of it the guest has taken.
    incoming: Option<(Vec<u8>, usize)>,
    host_done: bool,
    pub last: Instant,
}

impl Relay {
    pub fn start(stream: TcpStream, wake: Waker, now: Instant) -> io::Result<Relay> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(READER_CHECK))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let closed = Arc::new(AtomicBool::new(false));
        let (to_host, chunks_out) = sync_channel::<Vec<u8>>(CHUNKS);
        let (chunks_in, from_host) = sync_channel::<Vec<u8>>(CHUNKS);

        let mut writer = stream.try_clone()?;
        let wake_writer = wake.clone();
        spawn("petribox-tcp-out", move || {
            for chunk in chunks_out {
                if writer.write_all(&chunk).is_err() {
                    break;
                }
                // Room in the channel again: the stack may pass on more.
                wake_writer();
            }
            let _ = writer.shutdown(Shutdown::Write);
        })?;

        let mut reader = stream.try_clone()?;
        let done = closed.clone();
        spawn("petribox-tcp-in", move || {
            let mut buf = vec![0u8; CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if chunks_in.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                        wake();
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                        ) =>
                    {
                        if done.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            drop(chunks_in);
            wake();
        })?;

        Ok(Relay {
            stream,
            closed,
            to_host: Some(to_host),
            from_host,
            outgoing: None,
            incoming: None,
            host_done: false,
            last: now,
        })
    }

    /// Moves what can move between the guest socket and the host.
    pub fn pump(&mut self, socket: &mut Socket, now: Instant) {
        // Guest to host.
        loop {
            if self.outgoing.is_none() {
                if !socket.can_recv() {
                    break;
                }
                let chunk = socket
                    .recv(|data| {
                        let n = data.len().min(CHUNK);
                        (n, data[..n].to_vec())
                    })
                    .unwrap_or_default();
                if chunk.is_empty() {
                    break;
                }
                self.outgoing = Some(chunk);
                self.last = now;
            }
            let (Some(to_host), Some(chunk)) = (&self.to_host, self.outgoing.take()) else {
                break;
            };
            match to_host.try_send(chunk) {
                Ok(()) => {}
                Err(TrySendError::Full(chunk)) => {
                    self.outgoing = Some(chunk);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    // The host stopped taking data.
                    socket.abort();
                    return;
                }
            }
        }
        // The guest has finished sending and all of it is passed on: the
        // writer closes the host's side once it has written everything.
        let guest_done = matches!(
            socket.state(),
            State::CloseWait | State::LastAck | State::Closing | State::TimeWait | State::Closed
        );
        if guest_done && self.outgoing.is_none() && !socket.can_recv() {
            self.to_host = None;
        }
        // Host to guest.
        while socket.can_send() {
            if self.incoming.is_none() {
                match self.from_host.try_recv() {
                    Ok(chunk) => self.incoming = Some((chunk, 0)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if !self.host_done {
                            self.host_done = true;
                            socket.close();
                        }
                        break;
                    }
                }
            }
            let Some((chunk, at)) = self.incoming.as_mut() else {
                break;
            };
            let sent = socket.send_slice(&chunk[*at..]).unwrap_or(0);
            *at += sent;
            self.last = now;
            if *at == chunk.len() {
                self.incoming = None;
            }
            if sent == 0 {
                break;
            }
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        // The reader thread ends within READER_CHECK; the writer ends once
        // its channel is gone and its last chunk is written.
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Read);
    }
}
