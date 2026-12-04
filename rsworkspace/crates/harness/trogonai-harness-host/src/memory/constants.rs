/// The one device an in-memory filesystem has.
///
/// Not zero, so that a test asserting on a device number cannot pass against a
/// value some other code left unset.
pub(super) const MEMORY_DEVICE: u64 = 1;

/// How many links a single resolution may be chased through.
///
/// A map can hold a cycle just as a disk can, and a double that spun on one
/// would hang the test rather than fail it.
pub(super) const MAX_LINK_HOPS: usize = 40;
