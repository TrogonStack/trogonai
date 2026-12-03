use std::net::Ipv4Addr;

use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    DhcpMessageType, DhcpPacket, DhcpRepr, EthernetAddress, EthernetFrame, EthernetProtocol, IpProtocol, Ipv4Packet,
    Ipv4Repr, UdpPacket, UdpRepr,
};

pub(super) const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub(super) const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
pub(super) const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub(super) const HOST_MAC: EthernetAddress = EthernetAddress([0x02, 0, 0, 0, 0, 2]);
pub(super) const GUEST_MAC: EthernetAddress = EthernetAddress([0x02, 0xdc, 0x72, 0, 0, 1]);

#[derive(Default)]
pub(super) struct Names(pub(super) Vec<String>);

impl Names {
    pub(super) fn destination(&self, ip: Ipv4Addr) -> Option<String> {
        let [a, b, c, d] = ip.octets();
        if (a, b, c) == (198, 18, 0) {
            return self.0.get(usize::from(d.checked_sub(1)?)).cloned();
        }
        Some(ip.to_string())
    }

    fn address(&mut self, name: String) -> Option<Ipv4Addr> {
        let index = match self.0.iter().position(|existing| existing == &name) {
            Some(index) => index,
            None if self.0.len() < 254 => {
                self.0.push(name);
                self.0.len() - 1
            }
            None => return None,
        };
        Some(Ipv4Addr::new(198, 18, 0, index as u8 + 1))
    }

    fn dns(&mut self, query: &[u8]) -> Option<Vec<u8>> {
        if query.len() < 17 || query.len() > 512 || query[2] & 0xf8 != 0 || query[4..6] != [0, 1] {
            return None;
        }
        let mut labels = Vec::new();
        let mut end = 12;
        loop {
            let n = usize::from(*query.get(end)?);
            end += 1;
            if n == 0 {
                break;
            }
            let label = query.get(end..end + n)?;
            if n > 63
                || !label.first()?.is_ascii_alphanumeric()
                || !label.last()?.is_ascii_alphanumeric()
                || !label.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
            {
                return None;
            }
            labels.push(std::str::from_utf8(label).ok()?.to_ascii_lowercase());
            end += n;
            if end - 12 >= 255 {
                return None;
            }
        }
        let question = query.get(end..end + 4)?;
        if labels.is_empty() || question[2..] != [0, 1] {
            return None;
        }
        let mut response = query[..end + 4].to_vec();
        response[2] = 0x80 | (query[2] & 1);
        response[3] = 0x80;
        response[6..12].fill(0);
        if question[..2] == [0, 1] {
            let name = labels.join(".");
            if !crate::virtio_net::valid_hostname(&name) {
                return None;
            }
            if let Some(ip) = self.address(name) {
                response[7] = 1;
                response.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4]);
                response.extend(ip.octets());
            } else {
                response[3] |= 2;
            }
        }
        Some(response)
    }

    pub(super) fn local_response(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        let link = EthernetFrame::new_checked(frame).ok()?;
        if link.ethertype() != EthernetProtocol::Ipv4
            || link.src_addr() != GUEST_MAC
            || !(link.dst_addr() == HOST_MAC || link.dst_addr().is_broadcast())
        {
            return None;
        }
        let ip = Ipv4Packet::new_checked(link.payload()).ok()?;
        let checks = ChecksumCapabilities::default();
        let header = Ipv4Repr::parse(&ip, &checks).ok()?;
        if header.next_header != IpProtocol::Udp || ip.more_frags() || ip.frag_offset() != 0 {
            return None;
        }
        let packet = UdpPacket::new_checked(ip.payload()).ok()?;
        let udp = UdpRepr::parse(&packet, &header.src_addr.into(), &header.dst_addr.into(), &checks).ok()?;
        let (source, destination, target, body) = match (udp.src_port, udp.dst_port) {
            (68, 67)
                if [GATEWAY, Ipv4Addr::BROADCAST].contains(&header.dst_addr)
                    && [GUEST, Ipv4Addr::UNSPECIFIED].contains(&header.src_addr) =>
            {
                let (body, broadcast) = dhcp(packet.payload())?;
                if broadcast {
                    (GATEWAY, Ipv4Addr::BROADCAST, EthernetAddress::BROADCAST, body)
                } else {
                    (GATEWAY, GUEST, GUEST_MAC, body)
                }
            }
            (_, 53) if header.src_addr == GUEST && header.dst_addr == DNS => {
                (DNS, GUEST, GUEST_MAC, self.dns(packet.payload())?)
            }
            _ => return None,
        };
        let reply = UdpRepr {
            src_port: udp.dst_port,
            dst_port: udp.src_port,
        };
        Some(datagram(source, destination, target, reply, &body))
    }
}

fn dhcp(payload: &[u8]) -> Option<(Vec<u8>, bool)> {
    let packet = DhcpPacket::new_checked(payload).ok()?;
    let mut reply = DhcpRepr::parse(&packet).ok()?;
    if reply.client_hardware_address != GUEST_MAC
        || !reply.relay_agent_ip.is_unspecified()
        || reply.server_identifier.is_some_and(|ip| ip != GATEWAY)
    {
        return None;
    }
    let kind = match reply.message_type {
        DhcpMessageType::Discover => DhcpMessageType::Offer,
        DhcpMessageType::Request if reply.requested_ip.unwrap_or(reply.client_ip) == GUEST => DhcpMessageType::Ack,
        DhcpMessageType::Request => DhcpMessageType::Nak,
        DhcpMessageType::Inform if reply.client_ip == GUEST => DhcpMessageType::Ack,
        _ => return None,
    };
    let assign = kind != DhcpMessageType::Nak && reply.message_type != DhcpMessageType::Inform;
    let broadcast = reply.broadcast || kind == DhcpMessageType::Nak;
    reply.message_type = kind;
    reply.your_ip = if assign { GUEST } else { Ipv4Addr::UNSPECIFIED };
    reply.server_ip = GATEWAY;
    reply.server_identifier = Some(GATEWAY);
    reply.parameter_request_list = None;
    reply.requested_ip = None;
    reply.max_size = None;
    reply.additional_options = &[];
    reply.secs = 0;
    reply.renew_duration = None;
    reply.rebind_duration = None;
    reply.lease_duration = assign.then_some(86400);
    reply.router = (kind != DhcpMessageType::Nak).then_some(GATEWAY);
    reply.subnet_mask = reply.router.map(|_| Ipv4Addr::new(255, 255, 255, 0));
    reply.dns_servers = reply.router.map(|_| [DNS].into_iter().collect());
    let mut bytes = vec![0; reply.buffer_len().max(300)];
    reply.emit(&mut DhcpPacket::new_unchecked(&mut bytes)).ok()?;
    Some((bytes, broadcast))
}

fn datagram(src: Ipv4Addr, dst: Ipv4Addr, target: EthernetAddress, udp: UdpRepr, body: &[u8]) -> Vec<u8> {
    let ip = Ipv4Repr {
        src_addr: src,
        dst_addr: dst,
        next_header: IpProtocol::Udp,
        payload_len: udp.header_len() + body.len(),
        hop_limit: 64,
    };
    let checks = ChecksumCapabilities::default();
    let mut frame = vec![0; 14 + ip.buffer_len() + ip.payload_len];
    let mut link = EthernetFrame::new_unchecked(&mut frame);
    link.set_src_addr(HOST_MAC);
    link.set_dst_addr(target);
    link.set_ethertype(EthernetProtocol::Ipv4);
    let mut packet = Ipv4Packet::new_unchecked(link.payload_mut());
    ip.emit(&mut packet, &checks);
    udp.emit(
        &mut UdpPacket::new_unchecked(packet.payload_mut()),
        &src.into(),
        &dst.into(),
        body.len(),
        |out| out.copy_from_slice(body),
        &checks,
    );
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Fault;

    #[test]
    fn discovery_and_request_preserve_transaction_and_assign_one_guest() -> Result<(), Fault> {
        let mut discover = vec![0; 240];
        discover[0..3].copy_from_slice(&[1, 1, 6]);
        discover[4..8].copy_from_slice(&1234u32.to_be_bytes());
        discover[10] = 0x80;
        discover[28..34].copy_from_slice(GUEST_MAC.as_bytes());
        discover[236..240].copy_from_slice(&[99, 130, 83, 99]);
        discover.extend([53, 1, 1, 255]);
        let (offer, broadcast) = dhcp(&discover).ok_or(Fault::Device)?;
        let packet = DhcpPacket::new_checked(offer.as_slice()).map_err(|_| Fault::Device)?;
        let reply = DhcpRepr::parse(&packet).map_err(|_| Fault::Device)?;
        assert!(broadcast);
        assert_eq!(
            (reply.transaction_id, reply.message_type, reply.your_ip),
            (1234, DhcpMessageType::Offer, GUEST)
        );
        assert_eq!(reply.router, Some(GATEWAY));
        assert_eq!(reply.dns_servers.as_deref(), Some([DNS].as_slice()));
        discover.truncate(242);
        discover.extend([3, 50, 4, 10, 0, 2, 15, 255]);
        let (ack, _) = dhcp(&discover).ok_or(Fault::Device)?;
        let packet = DhcpPacket::new_checked(ack.as_slice()).map_err(|_| Fault::Device)?;
        assert_eq!(
            DhcpRepr::parse(&packet).map_err(|_| Fault::Device)?.message_type,
            DhcpMessageType::Ack
        );
        discover[248] = 99;
        let (nak, _) = dhcp(&discover).ok_or(Fault::Device)?;
        let packet = DhcpPacket::new_checked(nak.as_slice()).map_err(|_| Fault::Device)?;
        assert_eq!(
            DhcpRepr::parse(&packet).map_err(|_| Fault::Device)?.message_type,
            DhcpMessageType::Nak
        );
        Ok(())
    }

    #[test]
    fn dns_returns_a_stable_address_for_the_exact_relay_name() -> Result<(), Fault> {
        let mut names = Names::default();
        let mut q = vec![0x42, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend(b"\x05BUILD\x07example\0\0\x01\0\x01");
        let a = names.dns(&q).ok_or(Fault::Device)?;
        let ip = Ipv4Addr::new(198, 18, 0, 1);
        assert_eq!(a.get(a.len() - 4..), Some(ip.octets().as_slice()));
        assert_eq!(names.destination(ip).as_deref(), Some("build.example"));
        assert_eq!(names.dns(&q), Some(a));
        assert!(names.destination(Ipv4Addr::new(198, 18, 0, 2)).is_none());
        q[12] = 0xc0;
        assert!(names.dns(&q).is_none());
        Ok(())
    }
}
