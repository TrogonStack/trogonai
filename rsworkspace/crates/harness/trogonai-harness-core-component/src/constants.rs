/// Stands where the native launcher holds the proxy key. The transport drops
/// it before the request leaves the guest.
pub(crate) const HOST_HELD_CREDENTIAL: &str = "held-by-host";

pub(crate) const CHUNK_BYTES: usize = 16 * 1024;
