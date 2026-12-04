/// The lease counts one heartbeat advertises.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct AdvertisedCapacity {
    pub max_concurrent_leases: u32,
    pub current_leases: u32,
}
