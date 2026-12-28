pub(crate) const PROTOCOL_VERSION: u32 = 1;
pub(crate) const PREFIX_BYTES: usize = 8;
/// A command, the longest message, reaches the guest in one frame of 64 KiB, so a much longer message can only be a
/// mistake.
pub(crate) const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// The contract's largest file read or write.
pub(crate) const MAX_PAYLOAD_BYTES: usize = 16 << 20;
