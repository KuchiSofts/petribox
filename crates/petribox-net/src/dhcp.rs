//! DHCP: the guest always gets 10.0.2.15, with the gateway as its router
//! and 10.0.2.3 as its DNS server.
use crate::{DNS, GATEWAY, GATEWAY_MAC, GUEST, NETMASK};
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    DhcpMessageType, DhcpPacket, DhcpRepr, EthernetAddress, EthernetFrame, EthernetProtocol,
    EthernetRepr, IpAddress, IpProtocol, Ipv4Packet, Ipv4Repr, UdpPacket, UdpRepr,
};
use std::net::{Ipv4Addr, SocketAddrV4};

pub const LEASE_SECONDS: u32 = 86_400;
const SERVER_PORT: u16 = 67;
const CLIENT_PORT: u16 = 68;

/// The OFFER or ACK for a guest's DISCOVER or REQUEST, as a whole
/// Ethernet frame. Anything else gets nothing.
pub fn answer(frame: &[u8]) -> Option<Vec<u8>> {
    let caps = ChecksumCapabilities::default();
    let eth = EthernetFrame::new_checked(frame).ok()?;
    if eth.ethertype() != EthernetProtocol::Ipv4 {
        return None;
    }
    let ip = Ipv4Packet::new_checked(eth.payload()).ok()?;
    let ip_repr = Ipv4Repr::parse(&ip, &caps).ok()?;
    if ip_repr.next_header != IpProtocol::Udp {
        return None;
    }
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    if udp.dst_port() != SERVER_PORT || udp.src_port() != CLIENT_PORT {
        return None;
    }
    let packet = DhcpPacket::new_checked(udp.payload()).ok()?;
    let request = DhcpRepr::parse(&packet).ok()?;
    let message_type = match request.message_type {
        DhcpMessageType::Discover => DhcpMessageType::Offer,
        DhcpMessageType::Request => DhcpMessageType::Ack,
        _ => return None,
    };
    let mut dns = heapless_dns();
    dns.push(DNS).ok()?;
    let reply = DhcpRepr {
        message_type,
        transaction_id: request.transaction_id,
        secs: 0,
        client_hardware_address: request.client_hardware_address,
        client_ip: Ipv4Addr::UNSPECIFIED,
        your_ip: GUEST,
        server_ip: GATEWAY,
        router: Some(GATEWAY),
        subnet_mask: Some(NETMASK),
        relay_agent_ip: Ipv4Addr::UNSPECIFIED,
        broadcast: false,
        requested_ip: None,
        client_identifier: None,
        server_identifier: Some(GATEWAY),
        parameter_request_list: None,
        dns_servers: Some(dns),
        max_size: None,
        lease_duration: Some(LEASE_SECONDS),
        renew_duration: None,
        rebind_duration: None,
        additional_options: &[],
    };
    Some(udp_frame(
        request.client_hardware_address,
        SocketAddrV4::new(GATEWAY, SERVER_PORT),
        SocketAddrV4::new(Ipv4Addr::BROADCAST, CLIENT_PORT),
        reply.buffer_len(),
        |payload| {
            let _ = reply.emit(&mut DhcpPacket::new_unchecked(payload));
        },
    ))
}

fn heapless_dns() -> heapless::Vec<Ipv4Addr, 3> {
    heapless::Vec::new()
}

/// An Ethernet frame from the gateway carrying one UDP datagram.
pub(crate) fn udp_frame(
    to_mac: EthernetAddress,
    from: SocketAddrV4,
    to: SocketAddrV4,
    payload_len: usize,
    emit_payload: impl FnOnce(&mut [u8]),
) -> Vec<u8> {
    let caps = ChecksumCapabilities::default();
    let udp = UdpRepr {
        src_port: from.port(),
        dst_port: to.port(),
    };
    let (from_ip, to_ip) = (*from.ip(), *to.ip());
    let ip = Ipv4Repr {
        src_addr: from_ip,
        dst_addr: to_ip,
        next_header: IpProtocol::Udp,
        payload_len: udp.header_len() + payload_len,
        hop_limit: 64,
    };
    let eth = EthernetRepr {
        src_addr: GATEWAY_MAC,
        dst_addr: to_mac,
        ethertype: EthernetProtocol::Ipv4,
    };
    let mut buf = vec![0u8; eth.buffer_len() + ip.buffer_len() + ip.payload_len];
    let mut frame = EthernetFrame::new_unchecked(&mut buf[..]);
    eth.emit(&mut frame);
    let mut ipp = Ipv4Packet::new_unchecked(frame.payload_mut());
    ip.emit(&mut ipp, &caps);
    let mut udpp = UdpPacket::new_unchecked(ipp.payload_mut());
    udp.emit(
        &mut udpp,
        &IpAddress::Ipv4(from_ip),
        &IpAddress::Ipv4(to_ip),
        payload_len,
        emit_payload,
        &caps,
    );
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arp::tests::GUEST_MAC;
    use crate::testkit::XorShift;
    use smoltcp::phy::ChecksumCapabilities;
    use smoltcp::wire::{
        DhcpMessageType, DhcpPacket, DhcpRepr, EthernetAddress, EthernetFrame, EthernetProtocol,
        EthernetRepr, IpAddress, IpProtocol, Ipv4Packet, Ipv4Repr, UdpPacket, UdpRepr,
    };
    use std::net::Ipv4Addr;

    fn client(message_type: DhcpMessageType) -> Vec<u8> {
        let dhcp = DhcpRepr {
            message_type,
            transaction_id: 0x1234_5678,
            secs: 0,
            client_hardware_address: GUEST_MAC,
            client_ip: Ipv4Addr::UNSPECIFIED,
            your_ip: Ipv4Addr::UNSPECIFIED,
            server_ip: Ipv4Addr::UNSPECIFIED,
            router: None,
            subnet_mask: None,
            relay_agent_ip: Ipv4Addr::UNSPECIFIED,
            broadcast: false,
            requested_ip: (message_type == DhcpMessageType::Request).then_some(GUEST),
            client_identifier: Some(GUEST_MAC),
            server_identifier: (message_type == DhcpMessageType::Request).then_some(GATEWAY),
            parameter_request_list: Some(&[1, 3, 6]),
            dns_servers: None,
            max_size: None,
            lease_duration: None,
            renew_duration: None,
            rebind_duration: None,
            additional_options: &[],
        };
        let udp = UdpRepr {
            src_port: 68,
            dst_port: 67,
        };
        let ip = Ipv4Repr {
            src_addr: Ipv4Addr::UNSPECIFIED,
            dst_addr: Ipv4Addr::BROADCAST,
            next_header: IpProtocol::Udp,
            payload_len: udp.header_len() + dhcp.buffer_len(),
            hop_limit: 64,
        };
        let eth = EthernetRepr {
            src_addr: GUEST_MAC,
            dst_addr: EthernetAddress::BROADCAST,
            ethertype: EthernetProtocol::Ipv4,
        };
        let mut buf = vec![0u8; eth.buffer_len() + ip.buffer_len() + ip.payload_len];
        let caps = ChecksumCapabilities::default();
        let mut frame = EthernetFrame::new_unchecked(&mut buf[..]);
        eth.emit(&mut frame);
        let mut ipp = Ipv4Packet::new_unchecked(frame.payload_mut());
        ip.emit(&mut ipp, &caps);
        let mut udpp = UdpPacket::new_unchecked(ipp.payload_mut());
        udp.emit(
            &mut udpp,
            &IpAddress::Ipv4(ip.src_addr),
            &IpAddress::Ipv4(ip.dst_addr),
            dhcp.buffer_len(),
            |payload| dhcp.emit(&mut DhcpPacket::new_unchecked(payload)).unwrap(),
            &caps,
        );
        buf
    }

    /// The DHCP reply inside a frame, checked layer by layer.
    fn reply(
        frame: &[u8],
    ) -> (
        DhcpMessageType,
        Ipv4Addr,
        Option<Ipv4Addr>,
        Vec<Ipv4Addr>,
        Option<u32>,
        Option<Ipv4Addr>,
    ) {
        let eth = EthernetFrame::new_checked(frame).unwrap();
        assert_eq!(eth.src_addr(), GATEWAY_MAC);
        let ip = Ipv4Packet::new_checked(eth.payload()).unwrap();
        assert!(ip.verify_checksum());
        assert_eq!(ip.src_addr(), GATEWAY);
        let udp = UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!((udp.src_port(), udp.dst_port()), (67, 68));
        let packet = DhcpPacket::new_checked(udp.payload()).unwrap();
        let dhcp = DhcpRepr::parse(&packet).unwrap();
        assert_eq!(dhcp.transaction_id, 0x1234_5678);
        let dns = dhcp
            .dns_servers
            .map(|d| d.iter().copied().collect())
            .unwrap_or_default();
        (
            dhcp.message_type,
            dhcp.your_ip,
            dhcp.router,
            dns,
            dhcp.lease_duration,
            dhcp.subnet_mask,
        )
    }

    #[test]
    fn dhcp_discover_gets_an_offer_for_the_guest_address() {
        let (kind, you, ..) = reply(&answer(&client(DhcpMessageType::Discover)).unwrap());
        assert_eq!((kind, you), (DhcpMessageType::Offer, GUEST));
    }

    #[test]
    fn dhcp_request_gets_an_ack_with_router_and_dns() {
        let (kind, you, router, dns, lease, mask) =
            reply(&answer(&client(DhcpMessageType::Request)).unwrap());
        assert_eq!((kind, you), (DhcpMessageType::Ack, GUEST));
        assert_eq!(router, Some(GATEWAY));
        assert_eq!(dns, [DNS]);
        assert_eq!(lease, Some(LEASE_SECONDS));
        assert_eq!(mask, Some(NETMASK));
    }

    #[test]
    fn other_dhcp_messages_get_nothing() {
        assert!(answer(&client(DhcpMessageType::Release)).is_none());
        assert!(answer(&client(DhcpMessageType::Inform)).is_none());
    }

    #[test]
    fn random_frames_never_panic() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        let discover = client(DhcpMessageType::Discover);
        for n in 0..200_000 {
            let frame = if n % 2 == 0 {
                rng.bytes(1600)
            } else {
                // Real headers with random damage reach deeper code.
                let mut f = discover.clone();
                for _ in 0..4 {
                    let at = rng.next() as usize % f.len();
                    f[at] = rng.next() as u8;
                }
                f.truncate(rng.next() as usize % (f.len() + 1));
                f
            };
            let _ = answer(&frame);
            let _ = crate::arp::answer(&frame);
        }
    }
}
