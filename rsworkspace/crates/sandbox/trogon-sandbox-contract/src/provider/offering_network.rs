use crate::EgressEnforcementLevel;
use serde::{Deserialize, Serialize};

/// The network control every live worker of a provider offers.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct OfferingNetwork {
    pub deny_all: bool,
    pub enforcement: EgressEnforcementLevel,
}
