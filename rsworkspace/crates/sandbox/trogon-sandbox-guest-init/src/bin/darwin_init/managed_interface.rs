use std::ffi::CStr;
use std::net::Ipv4Addr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ManagedInterface {
    Ethernet,
    Loopback,
}

impl ManagedInterface {
    pub(super) fn name(self) -> &'static CStr {
        match self {
            Self::Ethernet => c"en0",
            Self::Loopback => c"lo0",
        }
    }

    pub(super) fn address(self) -> Ipv4Addr {
        match self {
            Self::Ethernet => Ipv4Addr::new(10, 0, 2, 15),
            Self::Loopback => Ipv4Addr::LOCALHOST,
        }
    }

    pub(super) fn netmask(self) -> Ipv4Addr {
        match self {
            Self::Ethernet => Ipv4Addr::new(255, 255, 255, 0),
            Self::Loopback => Ipv4Addr::new(255, 0, 0, 0),
        }
    }

    pub(super) fn broadcast(self) -> Option<Ipv4Addr> {
        match self {
            Self::Ethernet => Some(Ipv4Addr::new(10, 0, 2, 255)),
            Self::Loopback => None,
        }
    }
}
