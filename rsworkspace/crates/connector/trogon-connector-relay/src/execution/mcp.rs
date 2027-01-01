mod egress;
mod request;
#[cfg(test)]
mod tests;

pub use egress::{McpEgressPort, McpEgressRequest};
pub(super) use request::MAX_ADMITTED_TOOLS;
pub use request::{McpRequestError, McpResponseError, McpToolRequest, McpToolResponse};

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialRoleName;
#[cfg(test)]
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpToolName;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;

#[cfg(test)]
use super::AcquisitionRefusal;
use super::{AcquisitionPort, AdmissionError, AdmittedInvocation, BrokerOnlyAcquisition, BrokerOnlyAcquisitionError};
use crate::acquisition::VerifiedCredential;

/// The admitted MCP grant and its credential recipient role.
///
/// The role is the recipient selected by admission. It is not a caller-chosen
/// value, and an invocation for another role is refused before acquisition.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedMcpGrant {
    grant: McpGrantRef,
    recipient: CredentialRoleName,
}

impl AdmittedMcpGrant {
    pub fn new(grant: McpGrantRef) -> Result<Self, AdmissionError> {
        let grant_ref = grant.grant_ref.as_option().ok_or(AdmissionError::MissingGrant)?;
        if grant_ref.grant_id.as_option().is_none_or(|id| id.value.is_empty()) {
            return Err(AdmissionError::MissingGrant);
        }
        if grant_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .is_none_or(|project| project.value.is_empty())
        {
            return Err(AdmissionError::MissingGrant);
        }
        if grant.binding_id.as_option().is_none_or(|id| id.value.is_empty()) {
            return Err(AdmissionError::MissingBinding);
        }
        let recipient = grant
            .credential_role
            .as_option()
            .filter(|role| !role.value.is_empty())
            .cloned()
            .ok_or(AdmissionError::MissingCredentialRole)?;
        Ok(Self { grant, recipient })
    }

    pub const fn grant(&self) -> &McpGrantRef {
        &self.grant
    }

    pub const fn recipient(&self) -> &CredentialRoleName {
        &self.recipient
    }

    pub fn authorize(&self, invocation: &AdmittedInvocation) -> Result<(), AdmissionError> {
        invocation.require_mcp_grant(&self.grant)
    }
}

/// Broker-only acquisition for one admitted MCP grant and role.
///
/// Acquisition is broker-only. There is deliberately no legacy
/// `ResolveForTrustedUse` fallback: a broker status, refusal, transport
/// failure, or missing admission proof fails closed.
pub struct McpToolExecutor<P> {
    acquisition: BrokerOnlyAcquisition<P>,
    grant: AdmittedMcpGrant,
    #[cfg(test)]
    admitted_tools: Vec<McpToolName>,
}

impl<P> McpToolExecutor<P>
where
    P: AcquisitionPort,
{
    /// Builds an acquisition-only executor. Provider egress uses the
    /// journaled MCP executor.
    pub fn new(acquisition: BrokerOnlyAcquisition<P>, grant: McpGrantRef) -> Result<Self, AdmissionError> {
        Ok(Self {
            acquisition,
            grant: AdmittedMcpGrant::new(grant)?,
            #[cfg(test)]
            admitted_tools: Vec::new(),
        })
    }

    /// Builds an executor for the exact tool allowlist admitted by the live
    /// permit. An empty allowlist is refused; use [`Self::new`] for
    /// acquisition-only use.
    #[cfg(test)]
    fn with_admitted_tools(
        acquisition: BrokerOnlyAcquisition<P>,
        grant: McpGrantRef,
        admitted_tools: Vec<McpToolName>,
    ) -> Result<Self, McpSetupError> {
        if admitted_tools.is_empty() {
            return Err(McpSetupError::NoAdmittedTools);
        }
        if admitted_tools.len() > request::MAX_ADMITTED_TOOLS {
            return Err(McpSetupError::TooManyTools);
        }
        for (index, tool) in admitted_tools.iter().enumerate() {
            request::validate_tool_name(tool)?;
            if admitted_tools[..index].contains(tool) {
                return Err(McpSetupError::DuplicateTool);
            }
        }
        Ok(Self {
            acquisition,
            grant: AdmittedMcpGrant::new(grant)?,
            admitted_tools,
        })
    }

    pub const fn grant(&self) -> &McpGrantRef {
        self.grant.grant()
    }

    pub const fn admitted_grant(&self) -> &AdmittedMcpGrant {
        &self.grant
    }

    pub const fn acquisition(&self) -> &BrokerOnlyAcquisition<P> {
        &self.acquisition
    }

    pub async fn acquire_for(
        &self,
        invocation: &AdmittedInvocation,
    ) -> Result<VerifiedCredential, McpExecutionError<P::Error>> {
        self.grant.authorize(invocation)?;
        Ok(self.acquisition.acquire(invocation).await?)
    }

    /// Executes one admitted MCP tool call through broker-only acquisition
    /// and the live egress port.
    ///
    /// Admission and broker refusal happen before egress. An egress failure
    /// is an unknown outcome and is never retried, including through the
    /// legacy trusted-use resolve path.
    #[cfg(test)]
    async fn execute<E>(&self, invocation: &AdmittedInvocation, request: McpToolRequest, egress: &E) -> McpToolOutcome
    where
        E: McpEgressPort,
    {
        if let Err(error) = self.grant.authorize(invocation) {
            return McpToolOutcome::Denied(McpToolDenialError::Admission(error));
        }
        if !self.admitted_tools.iter().any(|tool| tool == request.tool()) {
            return McpToolOutcome::Denied(McpToolDenialError::ToolNotAdmitted);
        }
        let credential = match self.acquisition.acquire(invocation).await {
            Ok(credential) => credential,
            Err(BrokerOnlyAcquisitionError::Admission(error)) => {
                return McpToolOutcome::Denied(McpToolDenialError::Admission(error));
            }
            Err(BrokerOnlyAcquisitionError::NoCredential(AcquisitionRefusal::Pending(_))) => {
                return McpToolOutcome::NotSent(McpNotSentReason::Pending);
            }
            Err(BrokerOnlyAcquisitionError::NoCredential(AcquisitionRefusal::Refused(_))) => {
                return McpToolOutcome::NotSent(McpNotSentReason::Refused);
            }
            Err(BrokerOnlyAcquisitionError::Transport(_)) => {
                return McpToolOutcome::NotSent(McpNotSentReason::Unavailable);
            }
        };
        let request = McpEgressRequest::for_test(
            invocation.invocation_id().clone(),
            invocation.acceptance().clone(),
            self.grant.grant().clone(),
            request,
            credential,
        );
        match egress.send(request).await {
            Ok(response) => McpToolOutcome::Completed(response),
            Err(_) => McpToolOutcome::OutcomeUnknown,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
enum McpSetupError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("MCP execution requires at least one admitted tool")]
    NoAdmittedTools,
    #[error("MCP tool allowlist exceeds the bounded profile")]
    TooManyTools,
    #[error("MCP tool allowlist contains a duplicate tool")]
    DuplicateTool,
    #[error("MCP tool name is invalid")]
    InvalidTool(#[from] McpRequestError),
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
enum McpToolDenialError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("tool is not in the admitted MCP allowlist")]
    ToolNotAdmitted,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum McpNotSentReason {
    Pending,
    Refused,
    Unavailable,
}

/// Safe result of one MCP entry-path invocation.
///
/// Only `Completed` carries provider content. Replay and lost-egress outcomes
/// never carry a response body.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
enum McpToolOutcome {
    Completed(McpToolResponse),
    Denied(McpToolDenialError),
    NotSent(McpNotSentReason),
    OutcomeUnknown,
}

#[derive(Debug, thiserror::Error)]
pub enum McpExecutionError<E>
where
    E: std::error::Error + 'static,
{
    #[error("invocation does not match the MCP grant")]
    Admission(#[from] AdmissionError),
    #[error("broker-only acquisition failed")]
    Acquisition(#[from] BrokerOnlyAcquisitionError<E>),
}
