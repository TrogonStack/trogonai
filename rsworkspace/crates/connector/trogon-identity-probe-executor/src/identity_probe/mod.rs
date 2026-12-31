//! Trusted executor for the release-reviewed account identity probe.
//!
//! The executor is deliberately not a general provider HTTP client. It admits
//! one registered worker and one exact attempt/stage/release, waits for durable
//! audit acceptance, resolves only the staged access credential, and makes one
//! bounded call using the reviewed GET or GraphQL request. Raw provider
//! identity exists only long enough to seal it to custody.

mod audit;
mod composition;
mod executor;
mod http;
mod nats;
mod onboarding;
mod ports;
mod profile;
mod response;
mod worker;

pub use audit::AttemptIdentityProbeAudit;
pub use composition::{ConnectionsServiceIdentityReceipts, NatsIdentityProbeExecutor};
pub use executor::{IdentityProbeExecutor, IdentityProbeExecutor as LinearIdentityProbeExecutor};
pub use http::{
    IDENTITY_CONNECT_TIMEOUT, IDENTITY_CONNECT_TIMEOUT as LINEAR_IDENTITY_CONNECT_TIMEOUT, IDENTITY_TOTAL_TIMEOUT,
    IDENTITY_TOTAL_TIMEOUT as LINEAR_IDENTITY_TOTAL_TIMEOUT, ReqwestIdentityTransport,
    ReqwestIdentityTransport as ReqwestLinearIdentityTransport,
};
pub use nats::{NatsIdentityProbeConnectError, NatsIdentityProbeExchange, NatsIdentityProbeRoute};
pub use onboarding::{
    NatsOnboardingContinuation, NatsOnboardingContinuationWorker, OnboardingProject, OnboardingWorkerError,
};
pub use ports::{
    AuditAcceptanceState, AuthorizedIdentityProbe, IdentityCustody, IdentityProbeAudit, IdentityProbeAuditAcceptance,
    IdentityProbeAuditContext, IdentityProbeAuditRequest, IdentityProbeAuthority, IdentityProviderTransport,
    IdentityReceiptReader, ProviderIdentityResponse, StagedAccessResolver,
};
pub use profile::{
    IdentityGet, IdentityQuery, LINEAR_ACCOUNT_ID_POINTER, LINEAR_GRAPHQL_HOST, LINEAR_GRAPHQL_PATH,
    LINEAR_GRAPHQL_PORT, LINEAR_IDENTITY_QUERY, LINEAR_ISSUER, LINEAR_ORGANIZATION_ID_POINTER, LinearIdentityQuery,
    REVIEWED_LINEAR_IDENTITY_QUERY,
};
pub use worker::{IdentityProbeWorker, IdentityProbeWorkerKey, OpenedStagedAccess, PinnedCustodyXkey, WorkerKeyError};

#[cfg(test)]
mod tests;
