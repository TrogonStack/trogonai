use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{CapabilityProfile, ProviderKind, ProviderOffering, ProviderOfferingEntry, WorkerHeartbeat};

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

impl ProviderOfferingEntry {
    /// Groups the heartbeats of live workers by provider, ordered by display name.
    pub fn from_live_workers(workers: &[WorkerHeartbeat]) -> Vec<Self> {
        let mut providers: HashMap<ProviderKind, Vec<&WorkerHeartbeat>> = HashMap::new();
        for worker in workers {
            providers.entry(worker.provider).or_default().push(worker);
        }
        let mut entries: Vec<Self> = providers
            .into_iter()
            .filter_map(|(provider, workers)| {
                Some(Self {
                    provider,
                    live_workers: u32::try_from(workers.len()).unwrap_or(u32::MAX),
                    offering: ProviderOffering::merge(provider, workers.iter().map(|worker| &worker.profile))?,
                })
            })
            .collect();
        entries.sort_by(|left, right| left.offering.display_name.cmp(&right.offering.display_name));
        entries
    }
}

#[cfg(test)]
mod tests;
