//! The network loop: frames from the guest come in over QEMU's stream link,
//! and answers, UDP replies and TCP traffic go back. One thread owns all
//! the state and sleeps until a frame, a host reply or a timer is due.
use crate::policy::Policy;
use crate::tcp::{self, BUFFER, CONNECT_TIMEOUT, Connector, IDLE, Key, MAX_SOCKETS, Queue, Relay};
use crate::udp::{Nat, Resolver, SystemClock, Waker};
use crate::{GATEWAY, GATEWAY_MAC, GUEST, arp, dhcp, link};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp::{Socket, SocketBuffer, State};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{
    ArpOperation, ArpPacket, ArpRepr, EthernetAddress, EthernetFrame, EthernetProtocol, IpAddress,
    IpCidr, IpListenEndpoint, IpProtocol, Ipv4Packet, TcpPacket, UdpPacket,
};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddrV4, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

/// What one run of the network did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NetStats {
    pub tcp_opened: u64,
    pub refused: u64,
}

/// Runs the guest network until `stop` is set or the link closes.
pub fn serve(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
    policy: Policy,
    connect: Arc<dyn Connector>,
    stop: Arc<AtomicBool>,
) -> io::Result<NetStats> {
    run(
        reader,
        writer,
        Setup {
            policy,
            connect,
            resolve: crate::udp::system_resolver(),
            stop,
            turns: None,
        },
    )
}

pub(crate) struct Setup {
    pub policy: Policy,
    pub connect: Arc<dyn Connector>,
    pub resolve: Resolver,
    pub stop: Arc<AtomicBool>,
    /// Counts loop turns, for the test that an idle network sleeps.
    pub turns: Option<Arc<AtomicUsize>>,
}

/// The longest the loop sleeps, so that `stop` and idle timeouts are seen.
const MAX_WAIT: Duration = Duration::from_secs(1);
/// Events waiting for the loop; frames from the guest wait when it is full.
const EVENTS: usize = 1024;
/// At most this many events are handled before the loop moves data again.
const BATCH: usize = 256;

pub(crate) enum Event {
    Frame(Vec<u8>),
    Connected(Key, io::Result<TcpStream>),
    Wake,
    LinkClosed,
}

pub(crate) fn run(
    mut reader: impl Read + Send + 'static,
    mut writer: impl Write + Send + 'static,
    setup: Setup,
) -> io::Result<NetStats> {
    let (events, inbox) = sync_channel::<Event>(EVENTS);
    let link_events = events.clone();
    tcp::spawn("petribox-link", move || {
        while let Ok(Some(frame)) = link::read_frame(&mut reader) {
            if link_events.send(Event::Frame(frame)).is_err() {
                return;
            }
        }
        let _ = link_events.send(Event::LinkClosed);
    })?;
    let waker_events = events.clone();
    let wake: Waker = Arc::new(move || {
        // A full queue wakes the loop anyway.
        let _ = waker_events.try_send(Event::Wake);
    });
    let mut stack = Stack::new(&setup, events, wake);
    let mut open = true;
    while open && !setup.stop.load(Ordering::SeqCst) {
        let wait = stack.delay().min(MAX_WAIT);
        match inbox.recv_timeout(wait) {
            Ok(event) => open = stack.handle(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => open = false,
        }
        for _ in 0..BATCH {
            if !open {
                break;
            }
            match inbox.try_recv() {
                Ok(event) => open = stack.handle(event),
                Err(_) => break,
            }
        }
        if let Some(turns) = &setup.turns {
            turns.fetch_add(1, Ordering::SeqCst);
        }
        stack.step();
        for frame in stack.device.tx.drain(..) {
            if link::write_frame(&mut writer, &frame).is_err() {
                return Ok(stack.stats);
            }
        }
    }
    Ok(stack.stats)
}

struct Conn {
    key: Key,
    relay: Relay,
}

/// All of the network's state, owned by the loop's thread.
pub(crate) struct Stack {
    iface: Interface,
    device: Queue,
    sockets: SocketSet<'static>,
    conns: HashMap<SocketHandle, Conn>,
    by_key: HashMap<Key, SocketHandle>,
    /// SYNs waiting for their host connection.
    pending: HashMap<Key, Vec<u8>>,
    policy: Arc<Policy>,
    connect: Arc<dyn Connector>,
    events: SyncSender<Event>,
    wake: Waker,
    nat: Nat,
    guest_mac: Option<EthernetAddress>,
    stats: NetStats,
}

impl Stack {
    fn new(setup: &Setup, events: SyncSender<Event>, wake: Waker) -> Stack {
        let mut device = Queue::default();
        let mut config = Config::new(GATEWAY_MAC.into());
        config.random_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        let mut iface = Interface::new(config, &mut device, SmolInstant::now());
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::new(IpAddress::Ipv4(GATEWAY), 24));
        });
        // Every TCP destination ends here; the policy decides before any
        // socket exists, and a SYN with no socket gets a reset.
        iface.set_any_ip(true);
        let policy = Arc::new(setup.policy.clone());
        let nat = Nat::new(
            policy.clone(),
            Box::new(SystemClock),
            setup.resolve.clone(),
            wake.clone(),
        );
        Stack {
            iface,
            device,
            sockets: SocketSet::new(Vec::new()),
            conns: HashMap::new(),
            by_key: HashMap::new(),
            pending: HashMap::new(),
            policy,
            connect: setup.connect.clone(),
            events,
            wake,
            nat,
            guest_mac: None,
            stats: NetStats::default(),
        }
    }

    /// False when the link has closed.
    fn handle(&mut self, event: Event) -> bool {
        match event {
            Event::Frame(frame) => self.frame(frame),
            Event::Connected(key, stream) => self.connected(key, stream),
            Event::Wake => {}
            Event::LinkClosed => return false,
        }
        true
    }

    fn frame(&mut self, frame: Vec<u8>) {
        let Ok(eth) = EthernetFrame::new_checked(&frame[..]) else {
            return;
        };
        match eth.ethertype() {
            EthernetProtocol::Arp => self.arp(frame),
            EthernetProtocol::Ipv4 => {
                if eth.src_addr().is_unicast() {
                    self.guest_mac = Some(eth.src_addr());
                }
                self.ipv4(frame);
            }
            _ => {}
        }
    }

    fn arp(&mut self, frame: Vec<u8>) {
        let eth = EthernetFrame::new_unchecked(&frame[..]);
        let Ok(packet) = ArpPacket::new_checked(eth.payload()) else {
            return;
        };
        let Ok(ArpRepr::EthernetIpv4 {
            operation,
            target_protocol_addr,
            ..
        }) = ArpRepr::parse(&packet)
        else {
            return;
        };
        if target_protocol_addr == GATEWAY {
            // The interface answers for its own address and learns the
            // guest's MAC from requests and replies alike.
            self.device.rx.push_back(frame);
        } else if operation == ArpOperation::Request
            && let Some(reply) = arp::answer(&frame)
        {
            self.device.tx.push(reply);
        }
    }

    fn ipv4(&mut self, frame: Vec<u8>) {
        let eth = EthernetFrame::new_unchecked(&frame[..]);
        let Ok(ip) = Ipv4Packet::new_checked(eth.payload()) else {
            return;
        };
        if !ip.verify_checksum() || ip.more_frags() || ip.frag_offset() != 0 {
            return;
        }
        let (src, dst) = (ip.src_addr(), ip.dst_addr());
        let (src_ip, dst_ip) = (IpAddress::Ipv4(src), IpAddress::Ipv4(dst));
        match ip.next_header() {
            IpProtocol::Udp => {
                if let Some(reply) = dhcp::answer(&frame) {
                    self.device.tx.push(reply);
                    return;
                }
                let Ok(udp) = UdpPacket::new_checked(ip.payload()) else {
                    return;
                };
                if src != GUEST || !udp.verify_checksum(&src_ip, &dst_ip) {
                    return;
                }
                let to = SocketAddrV4::new(dst, udp.dst_port());
                if self
                    .nat
                    .outbound(udp.src_port(), to, udp.payload())
                    .is_err()
                {
                    self.stats.refused += 1;
                }
            }
            IpProtocol::Tcp => {
                let Ok(tcp) = TcpPacket::new_checked(ip.payload()) else {
                    return;
                };
                if !tcp.verify_checksum(&src_ip, &dst_ip) {
                    return;
                }
                let key = (
                    SocketAddrV4::new(src, tcp.src_port()),
                    SocketAddrV4::new(dst, tcp.dst_port()),
                );
                let opening = tcp.syn() && !tcp.ack();
                self.tcp(frame, key, opening);
            }
            _ => {}
        }
    }

    fn tcp(&mut self, frame: Vec<u8>, key: Key, opening: bool) {
        if !opening || self.by_key.contains_key(&key) {
            self.device.rx.push_back(frame);
            return;
        }
        if self.pending.contains_key(&key) {
            // The guest sent its SYN again while the host connects.
            return;
        }
        let (guest, to) = key;
        let full = self.pending.len() + self.conns.len() >= MAX_SOCKETS;
        if *guest.ip() != GUEST || to.port() == 0 || !self.policy.allows(*to.ip()) || full {
            self.stats.refused += 1;
            // No socket takes it, so the interface answers with a reset.
            self.device.rx.push_back(frame);
            return;
        }
        let (connector, events) = (self.connect.clone(), self.events.clone());
        let started = tcp::spawn("petribox-connect", move || {
            let stream = connector.connect(to, CONNECT_TIMEOUT);
            let _ = events.send(Event::Connected(key, stream));
        });
        match started {
            Ok(()) => {
                self.pending.insert(key, frame);
            }
            Err(_) => self.device.rx.push_back(frame),
        }
    }

    fn connected(&mut self, key: Key, stream: io::Result<TcpStream>) {
        let Some(syn) = self.pending.remove(&key) else {
            return;
        };
        // Frames already queued go first, so the new socket sees only its SYN.
        self.poll();
        let now = Instant::now();
        if let Ok(relay) = stream.and_then(|s| Relay::start(s, self.wake.clone(), now)) {
            let mut socket = Socket::new(
                SocketBuffer::new(vec![0; BUFFER]),
                SocketBuffer::new(vec![0; BUFFER]),
            );
            socket.set_nagle_enabled(false);
            let at = IpListenEndpoint {
                addr: Some(IpAddress::Ipv4(*key.1.ip())),
                port: key.1.port(),
            };
            if socket.listen(at).is_ok() {
                let handle = self.sockets.add(socket);
                self.conns.insert(handle, Conn { key, relay });
                self.by_key.insert(key, handle);
                self.stats.tcp_opened += 1;
            }
        }
        // With no socket, as when the host refused, the guest gets a reset.
        self.device.rx.push_back(syn);
        self.poll();
    }

    fn poll(&mut self) {
        self.iface
            .poll(SmolInstant::now(), &mut self.device, &mut self.sockets);
    }

    /// How long the interface may sleep before a timer of its is due.
    fn delay(&mut self) -> Duration {
        match self.iface.poll_delay(SmolInstant::now(), &self.sockets) {
            Some(d) => Duration::from_micros(d.total_micros()),
            None => MAX_WAIT,
        }
    }

    /// Moves data between the guest and the host and closes what is done.
    fn step(&mut self) {
        if let Some(mac) = self.guest_mac {
            let out = &mut self.device.tx;
            self.nat.poll_inbound(&mut |from, port, data| {
                let to = SocketAddrV4::new(GUEST, port);
                out.push(dhcp::udp_frame(mac, from, to, data.len(), |p| {
                    p.copy_from_slice(data)
                }));
            });
        } else {
            self.nat.poll_inbound(&mut |_, _, _| {});
        }
        self.poll();
        let now = Instant::now();
        let Stack { conns, sockets, .. } = self;
        for (&handle, conn) in conns.iter_mut() {
            conn.relay.pump(sockets.get_mut::<Socket>(handle), now);
        }
        let mut dead = Vec::new();
        for (&handle, conn) in conns.iter() {
            let socket = sockets.get_mut::<Socket>(handle);
            let finished = matches!(
                socket.state(),
                State::Closed | State::TimeWait | State::Listen
            );
            if !finished && now.saturating_duration_since(conn.relay.last) >= IDLE {
                socket.abort();
            }
            if finished || now.saturating_duration_since(conn.relay.last) >= IDLE {
                dead.push(handle);
            }
        }
        // The resets and the data just queued go out before sockets go away.
        self.poll();
        for handle in dead {
            if let Some(conn) = self.conns.remove(&handle) {
                self.by_key.remove(&conn.key);
            }
            self.sockets.remove(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arp::tests::GUEST_MAC;
    use crate::dns::tests::{TYPE_A, addresses, query};
    use crate::link::{read_frame, write_frame};
    use crate::tcp::{MAX_SOCKETS, Queue};
    use crate::testkit::XorShift;
    use crate::{DNS, GATEWAY, GUEST};
    use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
    use smoltcp::socket::{tcp, udp};
    use smoltcp::time::Instant as SmolInstant;
    use smoltcp::wire::{IpAddress, IpCidr, IpEndpoint};
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{Receiver, channel};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    const PUBLIC: Ipv4Addr = Ipv4Addr::new(93, 184, 215, 14);

    /// A guest made of a second smoltcp interface on the other end of the link.
    struct Guest {
        iface: Interface,
        device: Queue,
        sockets: SocketSet<'static>,
        link: TcpStream,
        frames: Receiver<Vec<u8>>,
    }

    impl Guest {
        fn new(link: TcpStream) -> Guest {
            let mut device = Queue::default();
            let mut iface = Interface::new(
                Config::new(GUEST_MAC.into()),
                &mut device,
                SmolInstant::now(),
            );
            iface.update_ip_addrs(|a| {
                a.push(IpCidr::new(IpAddress::Ipv4(GUEST), 24)).unwrap();
            });
            iface.routes_mut().add_default_ipv4_route(GATEWAY).unwrap();
            let (tx, frames) = channel();
            let mut reader = link.try_clone().unwrap();
            thread::spawn(move || {
                while let Ok(Some(frame)) = read_frame(&mut reader) {
                    if tx.send(frame).is_err() {
                        break;
                    }
                }
            });
            Guest {
                iface,
                device,
                sockets: SocketSet::new(Vec::new()),
                link,
                frames,
            }
        }

        fn step(&mut self) {
            while let Ok(frame) = self.frames.try_recv() {
                self.device.rx.push_back(frame);
            }
            self.iface
                .poll(SmolInstant::now(), &mut self.device, &mut self.sockets);
            for frame in self.device.tx.drain(..) {
                write_frame(&mut self.link, &frame).unwrap();
            }
        }

        fn until(&mut self, what: &str, mut done: impl FnMut(&mut Guest) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                self.step();
                if done(self) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(2));
            }
        }

        fn tcp(&mut self, to: SocketAddrV4, local_port: u16) -> SocketHandle {
            let mut socket = tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; 4096]),
                tcp::SocketBuffer::new(vec![0; 4096]),
            );
            let remote = IpEndpoint::new(IpAddress::Ipv4(*to.ip()), to.port());
            socket
                .connect(self.iface.context(), remote, local_port)
                .unwrap();
            self.sockets.add(socket)
        }

        fn socket(&mut self, h: SocketHandle) -> &mut tcp::Socket<'static> {
            self.sockets.get_mut::<tcp::Socket>(h)
        }
    }

    /// Connects every guest connection to one local listener, and notes
    /// where the guest wanted to go.
    struct ToLocal {
        at: SocketAddr,
        asked: Mutex<Vec<SocketAddrV4>>,
    }

    impl Connector for ToLocal {
        fn connect(&self, to: SocketAddrV4, _: Duration) -> io::Result<TcpStream> {
            self.asked.lock().unwrap().push(to);
            TcpStream::connect(self.at)
        }
    }

    struct Net {
        guest: Guest,
        stop: Arc<AtomicBool>,
        turns: Arc<AtomicUsize>,
        task: JoinHandle<io::Result<NetStats>>,
    }

    impl Net {
        fn start(host: Vec<Ipv4Addr>, connect: Arc<dyn Connector>, resolve: Resolver) -> Net {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let guest_end = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (our_end, _) = listener.accept().unwrap();
            guest_end.set_nodelay(true).unwrap();
            our_end.set_nodelay(true).unwrap();
            let (stop, turns) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicUsize::new(0)),
            );
            let setup = Setup {
                policy: Policy::new(host),
                connect,
                resolve,
                stop: stop.clone(),
                turns: Some(turns.clone()),
            };
            let reader = our_end.try_clone().unwrap();
            let task = thread::spawn(move || run(reader, our_end, setup));
            Net {
                guest: Guest::new(guest_end),
                stop,
                turns,
                task,
            }
        }

        fn finish(self) -> NetStats {
            self.stop.store(true, Ordering::SeqCst);
            drop(self.guest);
            self.task.join().unwrap().unwrap()
        }
    }

    fn no_names() -> Resolver {
        Arc::new(|_: &str| Vec::new())
    }

    fn to_local(at: SocketAddr) -> Arc<ToLocal> {
        Arc::new(ToLocal {
            at,
            asked: Mutex::new(Vec::new()),
        })
    }

    #[test]
    fn a_tcp_connection_to_a_public_address_is_relayed() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        let echo = thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut got = [0u8; 5];
            s.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"hello");
            s.write_all(b"hello back").unwrap();
        });
        let connect = to_local(at);
        let mut net = Net::start(Vec::new(), connect.clone(), no_names());
        let h = net.guest.tcp(SocketAddrV4::new(PUBLIC, 80), 49_152);
        net.guest
            .until("the connection", |g| g.socket(h).may_send());
        net.guest.socket(h).send_slice(b"hello").unwrap();
        let mut got = Vec::new();
        net.guest.until("the reply and the close", |g| {
            let s = g.socket(h);
            while s.can_recv() {
                s.recv(|d| (d.len(), got.extend_from_slice(d))).unwrap();
            }
            !s.may_recv() && got.len() >= 10
        });
        assert_eq!(got, b"hello back");
        echo.join().unwrap();
        assert_eq!(
            *connect.asked.lock().unwrap(),
            [SocketAddrV4::new(PUBLIC, 80)]
        );
        assert_eq!(net.finish().tcp_opened, 1);
    }

    #[test]
    fn a_tcp_connection_to_a_private_address_gets_a_reset() {
        let host = Ipv4Addr::new(203, 0, 113, 7);
        let connect = to_local("127.0.0.1:9".parse().unwrap());
        let mut net = Net::start(vec![host], connect.clone(), no_names());
        let targets = [
            Ipv4Addr::new(192, 168, 1, 1),
            host,
            GATEWAY,
            Ipv4Addr::LOCALHOST,
        ];
        let handles: Vec<_> = (0..)
            .zip(targets)
            .map(|(i, ip)| net.guest.tcp(SocketAddrV4::new(ip, 80), 49_200 + i))
            .collect();
        net.guest.until("every connection to be reset", |g| {
            handles
                .iter()
                .all(|&h| g.socket(h).state() == tcp::State::Closed)
        });
        assert!(
            connect.asked.lock().unwrap().is_empty(),
            "the host was never asked"
        );
        assert_eq!(net.finish().refused, targets.len() as u64);
    }

    #[test]
    fn a_name_that_resolves_to_a_private_address_is_not_reached() {
        let lan = Ipv4Addr::new(192, 168, 1, 10);
        let resolve: Resolver = Arc::new(move |name: &str| match name {
            "intranet.example" => vec![lan],
            _ => Vec::new(),
        });
        let connect = to_local("127.0.0.1:9".parse().unwrap());
        let mut net = Net::start(Vec::new(), connect.clone(), resolve);
        let socket = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 2048]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 2048]),
        );
        let u = net.guest.sockets.add(socket);
        net.guest
            .sockets
            .get_mut::<udp::Socket>(u)
            .bind(40_000)
            .unwrap();
        let dns = IpEndpoint::new(IpAddress::Ipv4(DNS), 53);
        let question = query(9, "intranet.example", TYPE_A);
        net.guest
            .sockets
            .get_mut::<udp::Socket>(u)
            .send_slice(&question, dns)
            .unwrap();
        let mut reply = Vec::new();
        net.guest.until("the DNS answer", |g| {
            if let Ok((data, _)) = g.sockets.get_mut::<udp::Socket>(u).recv() {
                reply = data.to_vec();
            }
            !reply.is_empty()
        });
        assert_eq!(
            reply[3] & 0x0f,
            3,
            "NXDOMAIN: the LAN address is not given out"
        );
        assert!(addresses(&reply).is_empty());
        let h = net.guest.tcp(SocketAddrV4::new(lan, 443), 49_300);
        net.guest
            .until("the reset", |g| g.socket(h).state() == tcp::State::Closed);
        assert!(
            connect.asked.lock().unwrap().is_empty(),
            "the connector was never called"
        );
        net.finish();
    }

    #[test]
    fn the_257th_connection_is_refused() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        let held = Arc::new(Mutex::new(Vec::new()));
        let keep = held.clone();
        thread::spawn(move || {
            for s in server.incoming() {
                let Ok(s) = s else { break };
                keep.lock().unwrap().push(s);
            }
        });
        let mut net = Net::start(Vec::new(), to_local(at), no_names());
        let handles: Vec<_> = (0..=MAX_SOCKETS as u16)
            .map(|i| net.guest.tcp(SocketAddrV4::new(PUBLIC, 443), 50_000 + i))
            .collect();
        let count = |g: &mut Guest, state: tcp::State| {
            handles
                .iter()
                .filter(|&&h| g.socket(h).state() == state)
                .count()
        };
        net.guest.until("256 open and 1 refused", |g| {
            count(g, tcp::State::Established) == MAX_SOCKETS && count(g, tcp::State::Closed) == 1
        });
        let stats = net.finish();
        assert_eq!((stats.tcp_opened, stats.refused), (MAX_SOCKETS as u64, 1));
    }

    #[test]
    fn an_idle_network_does_not_spin() {
        let mut net = Net::start(
            Vec::new(),
            to_local("127.0.0.1:9".parse().unwrap()),
            no_names(),
        );
        for _ in 0..20 {
            net.guest.step();
            thread::sleep(Duration::from_millis(5));
        }
        let before = net.turns.load(Ordering::SeqCst);
        thread::sleep(Duration::from_secs(2));
        let turns = net.turns.load(Ordering::SeqCst) - before;
        assert!(turns < 20, "{turns} loop turns in 2 idle seconds");
        net.finish();
    }

    /// Never connects, so random SYNs cost nothing on the host.
    struct Nowhere;

    impl Connector for Nowhere {
        fn connect(&self, _: SocketAddrV4, _: Duration) -> io::Result<TcpStream> {
            Err(io::ErrorKind::ConnectionRefused.into())
        }
    }

    #[test]
    fn random_ip_packets_never_panic() {
        let mut net = Net::start(Vec::new(), Arc::new(Nowhere), no_names());
        // Real frames to start from: ARP, TCP SYNs and a DNS question.
        let h = net.guest.tcp(SocketAddrV4::new(PUBLIC, 80), 49_400);
        let socket = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 2048]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 2048]),
        );
        let u = net.guest.sockets.add(socket);
        net.guest
            .sockets
            .get_mut::<udp::Socket>(u)
            .bind(40_001)
            .unwrap();
        let dns = IpEndpoint::new(IpAddress::Ipv4(DNS), 53);
        net.guest
            .sockets
            .get_mut::<udp::Socket>(u)
            .send_slice(&query(1, "a.example", TYPE_A), dns)
            .unwrap();
        let mut seeds = Vec::new();
        for _ in 0..50 {
            while let Ok(frame) = net.guest.frames.try_recv() {
                net.guest.device.rx.push_back(frame);
            }
            net.guest.iface.poll(
                SmolInstant::now(),
                &mut net.guest.device,
                &mut net.guest.sockets,
            );
            seeds.append(&mut net.guest.device.tx);
            thread::sleep(Duration::from_millis(5));
        }
        let _ = net.guest.socket(h);
        assert!(!seeds.is_empty());
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        for n in 0..30_000 {
            let frame = if n % 3 == 0 {
                rng.bytes(1514)
            } else {
                let mut f = seeds[rng.next() as usize % seeds.len()].clone();
                for _ in 0..1 + rng.next() % 4 {
                    let at = rng.next() as usize % f.len();
                    f[at] = rng.next() as u8;
                }
                f.truncate(rng.next() as usize % (f.len() + 1));
                f
            };
            write_frame(&mut net.guest.link, &frame).unwrap();
        }
        // Random ARP replies may have taught the stack a wrong MAC for the
        // guest, as only the guest itself can; a real request puts it right.
        write_frame(&mut net.guest.link, &crate::arp::tests::request(GATEWAY)).unwrap();
        // Still alive and answering: a fresh connection gets its reset.
        let h = net
            .guest
            .tcp(SocketAddrV4::new(Ipv4Addr::new(10, 1, 2, 3), 80), 49_401);
        net.guest.until("the stack to still answer", |g| {
            g.socket(h).state() == tcp::State::Closed
        });
        net.finish();
    }
}
