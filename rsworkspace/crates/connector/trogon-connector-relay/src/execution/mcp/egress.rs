use std::future::Future;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::InvocationId;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;

use super::{McpToolRequest, McpToolResponse};
use crate::acquisition::VerifiedCredential;
use crate::execution::{AcceptanceAcknowledgement, McpSendAuthorization};

/// One admitted MCP tool call ready for the live egress adapter.
///
/// The credential is attached only after broker-only acquisition. The adapter
/// owns the MCP session and transport, and must not retry, follow redirects,
/// or otherwise repeat the provider effect.
pub struct McpEgressRequest {
    invocation_id: InvocationId,
    acceptance: AcceptanceAcknowledgement,
    grant: McpGrantRef,
    request: McpToolRequest,
    credential: VerifiedCredential,
}

impl McpEgressRequest {
    pub(in crate::execution) fn from_send_intent(
        authorization: &McpSendAuthorization,
        acceptance: AcceptanceAcknowledgement,
        grant: McpGrantRef,
        request: McpToolRequest,
        credential: VerifiedCredential,
    ) -> Self {
        Self::new(
            authorization.invocation_id().clone(),
            acceptance,
            grant,
            request,
            credential,
        )
    }

    #[cfg(test)]
    pub(super) fn for_test(
        invocation_id: InvocationId,
        acceptance: AcceptanceAcknowledgement,
        grant: McpGrantRef,
        request: McpToolRequest,
        credential: VerifiedCredential,
    ) -> Self {
        Self::new(invocation_id, acceptance, grant, request, credential)
    }

    fn new(
        invocation_id: InvocationId,
        acceptance: AcceptanceAcknowledgement,
        grant: McpGrantRef,
        request: McpToolRequest,
        credential: VerifiedCredential,
    ) -> Self {
        Self {
            invocation_id,
            acceptance,
            grant,
            request,
            credential,
        }
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn acceptance(&self) -> &AcceptanceAcknowledgement {
        &self.acceptance
    }

    pub const fn grant(&self) -> &McpGrantRef {
        &self.grant
    }

    pub const fn request(&self) -> &McpToolRequest {
        &self.request
    }

    pub const fn credential(&self) -> &VerifiedCredential {
        &self.credential
    }

    pub fn into_parts(self) -> (McpToolRequest, VerifiedCredential) {
        (self.request, self.credential)
    }
}

impl std::fmt::Debug for McpEgressRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpEgressRequest")
            .field("invocation_id", &self.invocation_id)
            .field("tool", self.request.tool())
            .finish_non_exhaustive()
    }
}

/// The single live egress effect available to the trusted MCP entry path.
///
/// A failure after dispatch is an unknown outcome. The caller must not retry
/// the accepted invocation through this or any other route.
pub trait McpEgressPort: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn send(&self, request: McpEgressRequest) -> impl Future<Output = Result<McpToolResponse, Self::Error>> + Send;
}
