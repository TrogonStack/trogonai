use std::error::Error;

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;

/// Resolves the authenticated tenant account token to its hierarchy node.
///
/// The subject carries the tenant account key, while the submission contract
/// carries a `NodeId`. Production must back this port with the same
/// authoritative tenant directory custody uses. A deployment must not assume
/// those two identifiers are equal.
pub trait StaticSubmissionTenantDirectory: Send + Sync {
    /// The directory lookup failed or has no live answer.
    type Error: Error + Send + Sync + 'static;

    /// Returns the current hierarchy node for the exact tenant account.
    fn tenant_node(&self, tenant_account: &str) -> impl Future<Output = Result<NodeId, Self::Error>> + Send;
}
