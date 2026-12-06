use std::net::Ipv4Addr;

use smoltcp::wire::EthernetAddress;

pub(in crate::network) const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
pub(in crate::network) const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
pub(in crate::network) const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
pub(in crate::network) const HOST_MAC: EthernetAddress = EthernetAddress([0x02, 0, 0, 0, 0, 2]);
pub(in crate::network) const GUEST_MAC: EthernetAddress = EthernetAddress([0x02, 0xdc, 0x72, 0, 0, 1]);
