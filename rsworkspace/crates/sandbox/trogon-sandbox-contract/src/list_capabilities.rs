use serde::{Deserialize, Serialize};

use crate::{CapabilityProfile, ProviderKind, ProviderOfferingEntry};

/// Request for tenant-facing capability profiles, optionally filtered to one provider.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ListCapabilitiesRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
}

#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ListCapabilitiesResponse {
    pub profiles: Vec<CapabilityProfile>,
    /// What each provider with a live worker offers. Empty from brokers that predate offerings.
    #[serde(default)]
    pub offerings: Vec<ProviderOfferingEntry>,
}
