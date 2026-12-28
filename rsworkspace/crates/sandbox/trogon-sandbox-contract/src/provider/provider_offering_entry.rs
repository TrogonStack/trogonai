use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{ProviderKind, ProviderOffering, WorkerHeartbeat};

/// One provider in the broker's capability listing.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderOfferingEntry {
    pub provider: ProviderKind,
    pub live_workers: u32,
    #[serde(flatten)]
    pub offering: ProviderOffering,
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
