use serde::Serialize;
use trogon_sandbox_contract::{IsolationTier, ProviderKind, ProviderOffering};

/// What one provider offers right now.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderCapabilityEntry {
    pub kind: ProviderKind,
    pub isolation_tiers: Vec<IsolationTier>,
    pub live_workers: u32,
    pub worker_capabilities: u32,
    /// `null` without a live worker. Always present, so a client can tell this gateway from one
    /// that predates offerings.
    pub offering: Option<ProviderOffering>,
}
