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
