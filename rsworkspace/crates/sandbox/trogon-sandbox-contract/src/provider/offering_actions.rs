use serde::{Deserialize, Serialize};

/// What a caller can do with a lease, whichever live worker of the provider takes it. A missing
/// action reads as `false`.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OfferingActions {
    pub shell: bool,
    pub files: bool,
    pub terminal: bool,
    pub pause: bool,
    pub snapshot: bool,
    pub expose_ports: bool,
}
