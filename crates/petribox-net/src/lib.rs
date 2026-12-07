//! Petribox's own user-mode network. The guest gets DHCP, DNS and the
//! internet; it never reaches the host, the host's local network, or any
//! private or special address. Every frame comes from the guest and is
//! untrusted: parsing never panics, and every address is checked.
#![forbid(unsafe_code)]

pub mod arp;
pub mod dhcp;
pub mod dns;
pub mod link;
pub mod policy;
pub mod serve;
pub mod tcp;
pub mod udp;

use smoltcp::wire::EthernetAddress;
use std::net::Ipv4Addr;

/// The guest's address, as in QEMU's own user-mode network.
pub const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
pub const NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
/// The MAC address the gateway and the DNS server answer with.
pub const GATEWAY_MAC: EthernetAddress = EthernetAddress([0x52, 0x55, 0x0a, 0x00, 0x02, 0x02]);
pub const MTU: usize = 1500;

#[cfg(test)]
pub(crate) mod testkit {
    /// A small fixed-seed generator, so random-input tests repeat exactly.
    pub struct XorShift(pub u64);
    impl XorShift {
        pub fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        pub fn bytes(&mut self, max: usize) -> Vec<u8> {
            let n = (self.next() as usize) % (max + 1);
            (0..n).map(|_| self.next() as u8).collect()
        }
    }
}
