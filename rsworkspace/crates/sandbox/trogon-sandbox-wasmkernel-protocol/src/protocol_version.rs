use serde::{Deserialize, Serialize};

use crate::constants::PROTOCOL_VERSION;

/// The protocol revision a peer speaks. Peers with different versions refuse each other.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProtocolVersion(u32);

impl ProtocolVersion {
    pub const CURRENT: Self = Self(PROTOCOL_VERSION);

    pub const fn new(version: u32) -> Self {
        Self(version)
    }

    pub fn is_current(self) -> bool {
        self == Self::CURRENT
    }
}

impl std::fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
