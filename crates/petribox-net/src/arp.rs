//! ARP: the guest asks who has the gateway's or the DNS server's address.
//! Nothing else is answered, so the guest cannot find other machines.
use crate::{DNS, GATEWAY, GATEWAY_MAC};
use smoltcp::wire::{
    ArpOperation, ArpPacket, ArpRepr, EthernetFrame, EthernetProtocol, EthernetRepr,
};

/// The reply to an ARP request for GATEWAY or DNS, as a whole Ethernet frame.
pub fn answer(frame: &[u8]) -> Option<Vec<u8>> {
    let eth = EthernetFrame::new_checked(frame).ok()?;
    if eth.ethertype() != EthernetProtocol::Arp {
        return None;
    }
    let ArpRepr::EthernetIpv4 {
        operation: ArpOperation::Request,
        source_hardware_addr,
        source_protocol_addr,
        target_protocol_addr,
        ..
    } = ArpRepr::parse(&ArpPacket::new_checked(eth.payload()).ok()?).ok()?
    else {
        return None;
    };
    if target_protocol_addr != GATEWAY && target_protocol_addr != DNS {
        return None;
    }
    let reply = ArpRepr::EthernetIpv4 {
        operation: ArpOperation::Reply,
        source_hardware_addr: GATEWAY_MAC,
        source_protocol_addr: target_protocol_addr,
        target_hardware_addr: source_hardware_addr,
        target_protocol_addr: source_protocol_addr,
    };
    let head = EthernetRepr {
        src_addr: GATEWAY_MAC,
        dst_addr: source_hardware_addr,
        ethertype: EthernetProtocol::Arp,
    };
    let mut buf = vec![0u8; head.buffer_len() + reply.buffer_len()];
    let mut out = EthernetFrame::new_unchecked(&mut buf[..]);
    head.emit(&mut out);
    reply.emit(&mut ArpPacket::new_unchecked(out.payload_mut()));
    Some(buf)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use smoltcp::wire::{
        ArpOperation, ArpPacket, ArpRepr, EthernetAddress, EthernetFrame, EthernetProtocol,
        EthernetRepr,
    };
    use std::net::Ipv4Addr;

    pub const GUEST_MAC: EthernetAddress = EthernetAddress([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);

    pub fn request(target: Ipv4Addr) -> Vec<u8> {
        let arp = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Request,
            source_hardware_addr: GUEST_MAC,
            source_protocol_addr: crate::GUEST,
            target_hardware_addr: EthernetAddress([0; 6]),
            target_protocol_addr: target,
        };
        let eth = EthernetRepr {
            src_addr: GUEST_MAC,
            dst_addr: EthernetAddress::BROADCAST,
            ethertype: EthernetProtocol::Arp,
        };
        let mut buf = vec![0u8; eth.buffer_len() + arp.buffer_len()];
        let mut frame = EthernetFrame::new_unchecked(&mut buf[..]);
        eth.emit(&mut frame);
        arp.emit(&mut ArpPacket::new_unchecked(frame.payload_mut()));
        buf
    }

    #[test]
    fn arp_is_answered_for_the_gateway_only() {
        for target in [GATEWAY, DNS] {
            let reply = answer(&request(target)).expect("answered");
            let frame = EthernetFrame::new_checked(&reply[..]).unwrap();
            assert_eq!(frame.dst_addr(), GUEST_MAC);
            let arp = ArpRepr::parse(&ArpPacket::new_checked(frame.payload()).unwrap()).unwrap();
            let ArpRepr::EthernetIpv4 {
                operation,
                source_hardware_addr,
                source_protocol_addr,
                target_protocol_addr,
                ..
            } = arp
            else {
                panic!()
            };
            assert_eq!(operation, ArpOperation::Reply);
            assert_eq!(
                (source_hardware_addr, source_protocol_addr),
                (GATEWAY_MAC, target)
            );
            assert_eq!(target_protocol_addr, crate::GUEST);
        }
        for other in [
            Ipv4Addr::new(10, 0, 2, 1),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(8, 8, 8, 8),
        ] {
            assert!(answer(&request(other)).is_none(), "{other}");
        }
    }
}
