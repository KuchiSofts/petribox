//! UDP from the guest. Each guest source port gets its own host socket;
//! every packet out and in is checked against the policy, and idle flows
//! close after a minute. Queries to the guest's DNS server are answered
//! here, on worker threads, through the host's resolver.
use crate::policy::Policy;
use crate::{DNS, dns};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// A flow with no traffic for this long is closed.
pub const IDLE: Duration = Duration::from_secs(60);

/// The time, from the system or from a test.
pub trait Clock: Send {
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A packet the guest may not send.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused;

pub type Resolver = Arc<dyn Fn(&str) -> Vec<Ipv4Addr> + Send + Sync>;

/// At most this many guest ports may have a host socket at once.
const MAX_FLOWS: usize = 256;
/// At most this many DNS questions may wait for the resolver at once.
const MAX_DNS: usize = 32;
/// At most this many datagrams are taken from one flow per poll, so that
/// one busy flow cannot starve the others.
const BURST: usize = 64;

/// The host's own resolver, IPv4 answers only.
pub fn system_resolver() -> Resolver {
    Arc::new(|name: &str| match (name, 0).to_socket_addrs() {
        Ok(found) => found
            .filter_map(|a| match a {
                SocketAddr::V4(v4) => Some(*v4.ip()),
                SocketAddr::V6(_) => None,
            })
            .collect(),
        Err(_) => Vec::new(),
    })
}

struct Flow {
    socket: UdpSocket,
    last: Instant,
}

pub struct Nat {
    policy: Arc<Policy>,
    clock: Box<dyn Clock>,
    resolve: Resolver,
    flows: HashMap<u16, Flow>,
    dns_busy: Arc<AtomicUsize>,
    dns_tx: Sender<(u16, Vec<u8>)>,
    dns_rx: Receiver<(u16, Vec<u8>)>,
    buf: Box<[u8]>,
}

impl Nat {
    pub fn new(policy: Arc<Policy>, clock: Box<dyn Clock>, resolve: Resolver) -> Nat {
        let (dns_tx, dns_rx) = channel();
        Nat {
            policy,
            clock,
            resolve,
            flows: HashMap::new(),
            dns_busy: Arc::new(AtomicUsize::new(0)),
            dns_tx,
            dns_rx,
            buf: vec![0; 65_536].into_boxed_slice(),
        }
    }

    pub fn outbound(
        &mut self,
        src_port: u16,
        dst: SocketAddrV4,
        payload: &[u8],
    ) -> Result<(), Refused> {
        if dst == SocketAddrV4::new(DNS, 53) {
            return self.ask_dns(src_port, payload);
        }
        if dst.port() == 0 || !self.policy.allows(*dst.ip()) {
            return Err(Refused);
        }
        let now = self.clock.now();
        if !self.flows.contains_key(&src_port) {
            if self.flows.len() >= MAX_FLOWS {
                return Err(Refused);
            }
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|_| Refused)?;
            socket.set_nonblocking(true).map_err(|_| Refused)?;
            self.flows.insert(src_port, Flow { socket, last: now });
        }
        let flow = self.flows.get_mut(&src_port).expect("inserted above");
        flow.last = now;
        // UDP may lose packets; a send that fails is one of those.
        let _ = flow.socket.send_to(payload, dst);
        Ok(())
    }

    fn ask_dns(&mut self, src_port: u16, query: &[u8]) -> Result<(), Refused> {
        if self.dns_busy.fetch_add(1, Ordering::SeqCst) >= MAX_DNS {
            self.dns_busy.fetch_sub(1, Ordering::SeqCst);
            return Err(Refused);
        }
        let (query, policy, resolve) = (query.to_vec(), self.policy.clone(), self.resolve.clone());
        let (busy, tx) = (self.dns_busy.clone(), self.dns_tx.clone());
        let spawned = std::thread::Builder::new()
            .name("petribox-dns".into())
            .spawn(move || {
                // Private addresses are left out, so the guest learns nothing
                // about the host's local network from its names.
                let public = |name: &str| {
                    let mut found = resolve(name);
                    found.retain(|ip| policy.allows(*ip));
                    found
                };
                if let Some(reply) = dns::answer(&query, &public) {
                    let _ = tx.send((src_port, reply));
                }
                busy.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.dns_busy.fetch_sub(1, Ordering::SeqCst);
            return Err(Refused);
        }
        Ok(())
    }

    /// Hands every datagram that arrived for the guest to `out`, as
    /// (where it came from, the guest port it is for, the payload).
    pub fn poll_inbound(&mut self, out: &mut dyn FnMut(SocketAddrV4, u16, &[u8])) {
        while let Ok((port, reply)) = self.dns_rx.try_recv() {
            out(SocketAddrV4::new(DNS, 53), port, &reply);
        }
        let now = self.clock.now();
        let Nat {
            policy, flows, buf, ..
        } = self;
        for (&port, flow) in flows.iter_mut() {
            for _ in 0..BURST {
                match flow.socket.recv_from(buf) {
                    Ok((n, SocketAddr::V4(from))) if policy.allows(*from.ip()) => {
                        flow.last = now;
                        out(from, port, &buf[..n]);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        flows.retain(|_, flow| now.saturating_duration_since(flow.last) < IDLE);
    }

    /// How many flows are open.
    pub fn flows(&self) -> usize {
        self.flows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::tests::{TYPE_A, addresses, query};
    use crate::{DNS, GATEWAY};
    use std::sync::Mutex;

    #[derive(Clone)]
    struct FakeClock(Arc<Mutex<Instant>>);

    impl FakeClock {
        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }
    }

    fn nat(host: Vec<Ipv4Addr>) -> (Nat, FakeClock) {
        let clock = FakeClock(Arc::new(Mutex::new(Instant::now())));
        let resolve: Resolver = Arc::new(|name: &str| match name {
            "example.com" => vec![
                Ipv4Addr::new(93, 184, 215, 14),
                Ipv4Addr::new(192, 168, 1, 10),
            ],
            _ => Vec::new(),
        });
        (
            Nat::new(
                Arc::new(Policy::new(host)),
                Box::new(clock.clone()),
                resolve,
            ),
            clock,
        )
    }

    /// TEST-NET-1: public by the policy, and never answered.
    const NOWHERE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 9);

    #[test]
    fn udp_to_a_private_address_is_dropped() {
        let (mut nat, _) = nat(vec![Ipv4Addr::new(203, 0, 113, 7)]);
        for dst in [
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 1), 53),
            SocketAddrV4::new(GATEWAY, 53),
            SocketAddrV4::new(Ipv4Addr::new(255, 255, 255, 255), 67),
            SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 9),
        ] {
            assert_eq!(nat.outbound(40_000, dst, b"x"), Err(Refused), "{dst}");
        }
        assert_eq!(nat.flows(), 0);
    }

    #[test]
    fn udp_round_trip_to_a_local_echo_is_refused_because_loopback_is_private() {
        let echo = UdpSocket::bind("127.0.0.1:0").unwrap();
        echo.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let SocketAddr::V4(at) = echo.local_addr().unwrap() else {
            unreachable!()
        };
        let (mut nat, _) = nat(Vec::new());
        assert_eq!(nat.outbound(40_001, at, b"hello"), Err(Refused));
        assert!(
            echo.recv_from(&mut [0; 64]).is_err(),
            "nothing reached the host"
        );
    }

    #[test]
    fn udp_flows_expire_after_60_seconds() {
        let (mut nat, clock) = nat(Vec::new());
        nat.outbound(40_002, NOWHERE, b"ping").unwrap();
        nat.outbound(40_002, NOWHERE, b"again").unwrap();
        nat.outbound(40_003, NOWHERE, b"ping").unwrap();
        assert_eq!(nat.flows(), 2, "one flow per guest port");
        clock.advance(Duration::from_secs(30));
        nat.outbound(40_003, NOWHERE, b"keep").unwrap();
        clock.advance(Duration::from_secs(31));
        nat.poll_inbound(&mut |_, _, _| {});
        assert_eq!(nat.flows(), 1, "the idle flow closed, the busy one stays");
        clock.advance(IDLE);
        nat.poll_inbound(&mut |_, _, _| {});
        assert_eq!(nat.flows(), 0);
    }

    #[test]
    fn dns_queries_are_answered_with_public_addresses_only() {
        let (mut nat, _) = nat(Vec::new());
        let dns = SocketAddrV4::new(DNS, 53);
        nat.outbound(5353, dns, &query(77, "example.com", TYPE_A))
            .unwrap();
        let mut replies = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while replies.is_empty() && Instant::now() < deadline {
            nat.poll_inbound(&mut |from, port, data| replies.push((from, port, data.to_vec())));
            std::thread::sleep(Duration::from_millis(10));
        }
        let [(from, port, reply)] = &replies[..] else {
            panic!("{replies:?}")
        };
        assert_eq!((*from, *port), (dns, 5353));
        let found: Vec<_> = addresses(reply).into_iter().map(|(ip, _)| ip).collect();
        assert_eq!(
            found,
            [Ipv4Addr::new(93, 184, 215, 14)],
            "the LAN address is left out"
        );
        assert_eq!(nat.flows(), 0, "DNS opens no host socket");
    }
}
