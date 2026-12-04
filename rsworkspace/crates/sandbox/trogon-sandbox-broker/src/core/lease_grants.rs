//! The access a lease starts with that no runtime decision covers, logged once
//! when the broker commits the lease and again for the network when its policy
//! changes, so an operator can see what a lease can reach without replaying
//! its spec.

use std::fmt::Display;

use tracing::info;
use trogon_sandbox_contract::{LeaseId, NetworkGrant, NetworkPolicy};

/// Logs `grants` for `lease_id` as one line, in order.
pub(super) fn log_lease_grants<G: Display>(lease_id: &LeaseId, grants: impl IntoIterator<Item = G>) {
    let grants: Vec<String> = grants.into_iter().map(|grant| grant.to_string()).collect();
    info!(
        lease_id = %lease_id,
        count = grants.len(),
        grants = %grants.join("; "),
        "effective grants"
    );
}

/// Logs the network grants of the policy `lease_id` now runs under.
pub(super) fn log_network_grants(lease_id: &LeaseId, policy: Option<&NetworkPolicy>) {
    log_lease_grants(lease_id, NetworkGrant::of(policy));
}
