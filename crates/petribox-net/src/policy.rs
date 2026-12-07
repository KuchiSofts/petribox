//! Which addresses the guest may reach: public IPv4 addresses outside the
//! host's own networks (its addresses, their on-link subnets, its gateways).
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// False for every private, shared, loopback, link-local, multicast,
/// reserved and broadcast address.
pub fn is_public(ip: Ipv4Addr) -> bool {
    const REFUSED: [(u32, u32); 13] = [
        (0x0000_0000, 8),  // 0.0.0.0/8, "this network"
        (0x0a00_0000, 8),  // 10.0.0.0/8
        (0x6440_0000, 10), // 100.64.0.0/10, shared address space
        (0x7f00_0000, 8),  // 127.0.0.0/8, loopback
        (0xa9fe_0000, 16), // 169.254.0.0/16, link-local
        (0xac10_0000, 12), // 172.16.0.0/12
        (0xc0a8_0000, 16), // 192.168.0.0/16
        (0xc000_0000, 24), // 192.0.0.0/24, protocol assignments
        (0xc058_6300, 24), // 192.88.99.0/24, old 6to4 relays
        (0xc612_0000, 15), // 198.18.0.0/15, benchmarking, used inside some networks
        (0xe000_0000, 4),  // 224.0.0.0/4, multicast
        (0xf000_0000, 4),  // 240.0.0.0/4, reserved, and the broadcast address
        (0xffff_ffff, 32), // 255.255.255.255
    ];
    let ip = u32::from(ip);
    !REFUSED
        .iter()
        .any(|&(net, bits)| ip >> (32 - bits) == net >> (32 - bits))
}

#[derive(Clone)]
pub struct Policy {
    inner: Arc<Watched>,
}

struct Watched {
    source: HostNets,
    every: Duration,
    nets: Mutex<Read>,
}

/// When the host's networks were last read, and them as (network, mask).
type Read = (Option<Instant>, Vec<(u32, u32)>);

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy").finish_non_exhaustive()
    }
}

fn mask(prefix: u8) -> u32 {
    match prefix.min(32) {
        0 => 0,
        bits => u32::MAX << (32 - u32::from(bits)),
    }
}

/// The host's own networks: (address, prefix length) for every interface
/// address and its on-link subnet, and every gateway as a /32.
pub type HostNets = Arc<dyn Fn() -> Vec<(Ipv4Addr, u8)> + Send + Sync>;

impl Policy {
    /// Reads the host's networks from `source` again when they are older
    /// than `every`.
    pub fn watching(source: HostNets, every: Duration) -> Policy {
        Policy {
            inner: Arc::new(Watched {
                source,
                every,
                nets: Mutex::new((None, Vec::new())),
            }),
        }
    }

    /// A fixed list of host addresses, read once.
    pub fn new(host: Vec<Ipv4Addr>) -> Policy {
        let nets: Vec<(Ipv4Addr, u8)> = host.into_iter().map(|ip| (ip, 32)).collect();
        Policy::watching(Arc::new(move || nets.clone()), Duration::MAX)
    }

    pub fn allows(&self, ip: Ipv4Addr) -> bool {
        is_public(ip) && !self.is_hosts(u32::from(ip))
    }

    fn is_hosts(&self, ip: u32) -> bool {
        let watched = &self.inner;
        let mut nets = watched.nets.lock().unwrap_or_else(|e| e.into_inner());
        if nets.0.is_none_or(|at| at.elapsed() >= watched.every) {
            let fresh = (watched.source)()
                .into_iter()
                .map(|(net, prefix)| (u32::from(net) & mask(prefix), mask(prefix)))
                .collect();
            *nets = (Some(Instant::now()), fresh);
        }
        nets.1.iter().any(|&(net, mask)| ip & mask == net)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn refused_ranges_match_the_spec() {
        for ip in [
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "10.0.2.2",
            "100.127.255.255",
            "192.0.0.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.255",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "193.0.0.1",
            "198.20.0.1",
            "192.0.1.1",
            "9.255.255.255",
            "223.255.255.254",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn the_hosts_public_subnet_and_gateway_are_refused() {
        // A host on a public campus network, 130.1.2.20/24, router 130.1.2.1.
        let nets = vec![
            (Ipv4Addr::new(130, 1, 2, 20), 24),
            (Ipv4Addr::new(130, 1, 2, 1), 32),
        ];
        let policy = Policy::watching(Arc::new(move || nets.clone()), Duration::from_secs(60));
        for refused in ["130.1.2.1", "130.1.2.50", "130.1.2.255", "130.1.2.20"] {
            assert!(!policy.allows(refused.parse().unwrap()), "{refused}");
        }
        assert!(policy.allows(Ipv4Addr::new(130, 1, 3, 1)));
    }

    #[test]
    fn host_networks_are_read_again_when_they_change() {
        let vpn = Arc::new(AtomicBool::new(false));
        let seen = vpn.clone();
        let source = Arc::new(move || {
            if seen.load(Ordering::SeqCst) {
                vec![(Ipv4Addr::new(145, 7, 0, 9), 16)]
            } else {
                Vec::new()
            }
        });
        let policy = Policy::watching(source, Duration::ZERO);
        assert!(policy.allows(Ipv4Addr::new(145, 7, 200, 1)));
        vpn.store(true, Ordering::SeqCst);
        assert!(
            !policy.allows(Ipv4Addr::new(145, 7, 200, 1)),
            "a VPN that came up later"
        );
    }

    #[test]
    fn a_zero_prefix_refuses_everything_rather_than_nothing() {
        let policy = Policy::watching(
            Arc::new(|| vec![(Ipv4Addr::new(8, 8, 8, 8), 0)]),
            Duration::ZERO,
        );
        assert!(!policy.allows(Ipv4Addr::new(1, 1, 1, 1)));
        let odd = Policy::watching(
            Arc::new(|| vec![(Ipv4Addr::new(8, 8, 8, 8), 40)]),
            Duration::ZERO,
        );
        assert!(
            !odd.allows(Ipv4Addr::new(8, 8, 8, 8)),
            "a prefix over 32 counts as 32"
        );
        assert!(odd.allows(Ipv4Addr::new(8, 8, 8, 9)));
    }

    #[test]
    fn the_hosts_own_public_address_is_refused() {
        let policy = Policy::new(vec![Ipv4Addr::new(203, 0, 113, 7)]);
        assert!(!policy.allows(Ipv4Addr::new(203, 0, 113, 7)));
        assert!(policy.allows(Ipv4Addr::new(203, 0, 113, 8)));
        assert!(!policy.allows(Ipv4Addr::new(192, 168, 1, 1)));
    }
}
