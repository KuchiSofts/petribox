//! Which addresses the guest may reach: public IPv4 addresses that are not
//! the host's own.
use std::net::Ipv4Addr;

/// False for every private, shared, loopback, link-local, multicast,
/// reserved and broadcast address.
pub fn is_public(ip: Ipv4Addr) -> bool {
    const REFUSED: [(u32, u32); 10] = [
        (0x0000_0000, 8),  // 0.0.0.0/8, "this network"
        (0x0a00_0000, 8),  // 10.0.0.0/8
        (0x6440_0000, 10), // 100.64.0.0/10, shared address space
        (0x7f00_0000, 8),  // 127.0.0.0/8, loopback
        (0xa9fe_0000, 16), // 169.254.0.0/16, link-local
        (0xac10_0000, 12), // 172.16.0.0/12
        (0xc0a8_0000, 16), // 192.168.0.0/16
        (0xe000_0000, 4),  // 224.0.0.0/4, multicast
        (0xf000_0000, 4),  // 240.0.0.0/4, reserved, and the broadcast address
        (0xffff_ffff, 32), // 255.255.255.255
    ];
    let ip = u32::from(ip);
    !REFUSED
        .iter()
        .any(|&(net, bits)| ip >> (32 - bits) == net >> (32 - bits))
}

#[derive(Debug, Clone)]
pub struct Policy {
    host: Vec<Ipv4Addr>,
}

impl Policy {
    /// `host` holds every address of the host's own interfaces.
    pub fn new(host: Vec<Ipv4Addr>) -> Policy {
        Policy { host }
    }

    pub fn allows(&self, ip: Ipv4Addr) -> bool {
        is_public(ip) && !self.host.contains(&ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "193.0.0.1",
            "9.255.255.255",
            "223.255.255.254",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn the_hosts_own_public_address_is_refused() {
        let policy = Policy::new(vec![Ipv4Addr::new(203, 0, 113, 7)]);
        assert!(!policy.allows(Ipv4Addr::new(203, 0, 113, 7)));
        assert!(policy.allows(Ipv4Addr::new(203, 0, 113, 8)));
        assert!(!policy.allows(Ipv4Addr::new(192, 168, 1, 1)));
    }
}
