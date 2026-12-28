use serde::{Deserialize, Serialize};

use crate::{ProviderKind, ProviderOffering};

/// One provider in the broker's capability listing.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderOfferingEntry {
    pub provider: ProviderKind,
    pub live_workers: u32,
    #[serde(flatten)]
    pub offering: ProviderOffering,
}
