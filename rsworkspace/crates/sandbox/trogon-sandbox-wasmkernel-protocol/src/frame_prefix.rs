use crate::FrameError;
use crate::constants::{MAX_MESSAGE_BYTES, MAX_PAYLOAD_BYTES, PREFIX_BYTES};

/// The first eight bytes of a frame: the message's length, then the payload's, each a little-endian `u32`.
///
/// Both lengths are within their bounds, so a reader can allocate for them.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct FramePrefix {
    message_bytes: usize,
    payload_bytes: usize,
}

impl FramePrefix {
    pub const BYTES: usize = PREFIX_BYTES;
    pub const MAX_MESSAGE_BYTES: usize = MAX_MESSAGE_BYTES;
    pub const MAX_PAYLOAD_BYTES: usize = MAX_PAYLOAD_BYTES;

    pub(crate) fn new(message_bytes: usize, payload_bytes: usize) -> Result<Self, FrameError> {
        if message_bytes > MAX_MESSAGE_BYTES {
            return Err(FrameError::MessageTooLong(message_bytes));
        }
        if payload_bytes > MAX_PAYLOAD_BYTES {
            return Err(FrameError::PayloadTooLong(payload_bytes));
        }
        Ok(Self {
            message_bytes,
            payload_bytes,
        })
    }

    pub fn parse(bytes: [u8; PREFIX_BYTES]) -> Result<Self, FrameError> {
        let [a, b, c, d, e, f, g, h] = bytes;
        let length = |bytes| usize::try_from(u32::from_le_bytes(bytes)).unwrap_or(usize::MAX);
        Self::new(length([a, b, c, d]), length([e, f, g, h]))
    }

    pub(crate) fn encode(self) -> [u8; PREFIX_BYTES] {
        // Both bounds are far below `u32::MAX`, so neither cast can lose bits.
        let [a, b, c, d] = (self.message_bytes as u32).to_le_bytes();
        let [e, f, g, h] = (self.payload_bytes as u32).to_le_bytes();
        [a, b, c, d, e, f, g, h]
    }

    /// How many bytes follow the prefix.
    pub fn body_bytes(self) -> usize {
        self.message_bytes + self.payload_bytes
    }

    pub(crate) fn message_bytes(self) -> usize {
        self.message_bytes
    }
}
