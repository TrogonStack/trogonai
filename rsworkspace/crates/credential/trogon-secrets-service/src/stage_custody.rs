//! Custody-side staged OAuth token bundles (ADR#0095 Decision 12).
//!
//! A code exchange stages a token bundle under its authorization attempt. This
//! module owns that staged credential stream: its genesis, promotion
//! protection, metadata reads, promotion into the connection's live token set,
//! and closure by promotion or authoritative terminal discard. It also owns
//! the transport handlers for the four staged exchange operations.
//!
//! The staged and live token sets are separate `secrets/credentials` streams.
//! Every transition is a typed [`Decider`] command over protected JetStream
//! history, with deterministic command identities and optimistic concurrency.
//! The transport never accepts a live `SecretRef`, a generation, a token
//! bundle or a self-attested activation: promotion is derived from the exact
//! protection receipt, the staged stream and authoritative connection history.

mod commands;
mod error;
#[cfg(feature = "connector-authority")]
pub mod history_authority;
pub mod material_adapter;
mod ports;
mod service;
mod state;
mod store;
mod transport;
mod wire;

#[cfg(test)]
mod tests;

pub use commands::{
    CloseStageCommand, CloseStageOutcome, DestroyStageMaterialCommand, ProtectStagePromotionCommand,
    RecordStageCleanupDebtCommand, StageTokenBundleCommand,
};
pub use error::{StageCommandError, StageError, StageStoreError};
pub use material_adapter::{
    AttemptStageHistory, AuthorizationCodeStageAdapter, AuthorizationCodeStageDispatcher,
    HistoryStageWriteContextSource, StageCallerIdentity, StageCredentialContext, StageCredentialContextSource,
    StageMaterialAdapterError, StageWriteContext, StageWriteContextSource, StagedStoreAssignment,
    StagedStoreAssignmentSource,
};
pub use ports::{
    AdmittedStageCaller, AttemptStageFacts, CommittedActivation, PromotedStageMaterial, StageAuthority, StageCaller,
    StageClaimState, StageMaterial, StageMaterialPromotion, StageMethod, StageTarget, StageTerminalAttempt,
};
pub use service::{PromotionAck, StageClosureAck, StageCustodyService, StageReceipt, StagedBundleMetadata};
pub use state::{StageDiscard, StagedCredential, StagedCredentialState, StagedLifecycle};
pub use store::{LivePromotion, StageSnapshot, StageStore};
pub use transport::{StageServer, StageServerError};
pub use wire::{StageAnswer, resolve_failure};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::types::v1alpha1::{AuthorizationAttemptId, ConnectionId, ProjectResourceParent};
use trogonai_proto::secrets::v1alpha1::SecretRef;

/// The subject the connections service calls to read staged metadata.
pub const GET_STAGED_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.GetStagedTokenBundle";
/// The subject the connections service calls to protect promotion.
pub const PROTECT_STAGE_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.ProtectStagePromotion";
/// The subject the connections service calls to promote a staged bundle.
pub const PROMOTE_STAGE_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.PromoteTokenBundle";
/// The subject the connections service calls to close a stage.
pub const CLOSE_STAGE_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.CloseStage";

const STAGED_REF_DOMAIN: &[u8] = b"trogonai.secrets.exchange.staged-token-set.v1";
const LIVE_REF_DOMAIN: &[u8] = b"trogonai.secrets.exchange.live-token-set.v1";

/// Derives the staged token-set `SecretRef` from its authorization attempt.
///
/// The derivation is deterministic so a caller that lost the exchange
/// acknowledgement can still find the stage from the attempt alone. It is a
/// 32 byte digest in the same unpadded base64url form every `SecretRef` uses.
pub fn staged_secret_ref_for_attempt(attempt_id: &AuthorizationAttemptId) -> SecretRef {
    derived_ref(STAGED_REF_DOMAIN, &[attempt_id.value.as_bytes()])
}

/// Issues the live token-set `SecretRef` for a freshly reserved connection.
///
/// Reconnects use the connection's existing live reference instead. Deriving a
/// fresh reference from immutable custody coordinates makes metadata reads
/// idempotent without persisting a separate assignment record.
pub fn live_secret_ref_for_connection(parent: &ProjectResourceParent, connection_id: &ConnectionId) -> SecretRef {
    let project = parent
        .project_id
        .as_option()
        .map(|project| project.value.as_bytes())
        .unwrap_or_default();
    derived_ref(LIVE_REF_DOMAIN, &[project, connection_id.value.as_bytes()])
}

fn derived_ref(domain: &[u8], parts: &[&[u8]]) -> SecretRef {
    let mut digest = Sha256::new();
    digest.update((domain.len() as u64).to_be_bytes());
    digest.update(domain);
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    SecretRef {
        id: URL_SAFE_NO_PAD.encode(digest.finalize()),
    }
}
