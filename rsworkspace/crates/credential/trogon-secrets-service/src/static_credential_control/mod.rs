//! Custody-side static Connector credential control.
//!
//! The management edge authenticates an operator and seals one complete
//! [`trogonai_proto::secrets::broker::material::v1alpha1::StaticCredentialSubmission`]
//! to custody. This module admits only the registered edge, verifies the
//! sender, tenant, operator, project and repeated intent, then durably
//! reserves one candidate before any material write.
//!
//! The service is deliberately fail-closed. It has no management-edge
//! registry, operator authority, candidate store reference, credential
//! history, qualification or Connection writer of its own. Production wiring
//! must supply those ports. Basic material remains disabled until its durable
//! representation is reviewed.

mod caller;
mod commitment;
mod connections;
mod history;
mod material;
mod nats;
mod ports;
mod qualification;
mod release;
mod reservation;
mod service;
mod wire;

#[cfg(test)]
mod tests;

pub use crate::broker_static_material::AdmittedStaticCredential;
pub use caller::{StaticControlMethod, StaticManagementCaller, StaticManagementRoute};
pub use commitment::{
    CommitmentInput, MaterialCommitmentKeyError, PrivateMaterialCommitment, PrivateMaterialCommitmentKey, StaticAction,
    StaticCommitmentKeys,
};
#[cfg(feature = "connector-authority")]
pub use connections::ConnectorRuntimeStaticConnections;
pub use connections::{
    ActivateStaticConnection, ExistingStaticConnection, ReplaceStaticBindings, ReserveStaticConnection,
    ReservedStaticConnection, StaticConnectionActivator, StaticConnectionReader, StaticConnectionReserver,
    StaticCredentialBindingReplacer,
};
pub use history::{CredentialHistoryStaticCredentials, StaticCredentialHistory};
pub use history::{StaticCredentialHistoryError, StaticCredentialHistoryWrite};
pub use material::{StaticCandidateMaterial, StaticCandidateWrite, StaticMaterial, StoredStaticCandidateMaterial};
pub use nats::{StaticControlHandler, StaticCredentialControlServer, StaticCredentialControlServerError};
pub use ports::{
    AdmittedStaticRequest, RegisteredStaticManagementEdge, StaticCandidateMaterialError, StaticConnectionPortError,
    StaticControlError, StaticManagementEdgeRegistry, StaticManagementOperatorAdmission, StaticReleasePortError,
    StaticSubmissionOpener, StaticTenantDirectory, TenantDirectoryAdapter, UnavailableStaticAuthority,
    XkeyStaticSubmissionOpener,
};
pub use qualification::{QualificationOutcome, StaticConnectionQualification, StaticQualificationError};
pub use release::{ReviewedStaticRelease, StaticReleaseReader, resolve_static_profile};
pub use reservation::{
    JetStreamStaticReservationStore, ReservationAdmission, ReservationClaim, ReservationEntry, ReservationRecord,
    ReservationState, STATIC_RESERVATION_BUCKET, StaticReservationKey, StaticReservationLedger, StaticReservationStore,
    StaticReservationStoreError, StoredStaticReservation,
};
pub use service::{StaticControlDependencies, StaticControlDependencyProvider, StaticCredentialControlService};
pub use wire::StaticControlWireError;
pub use wire::{MAX_INTENT_BYTES, MAX_REQUEST_BYTES, MAX_SEALED_SUBMISSION_BYTES, StaticControlWire};

/// Protected Core NATS route for the registered management edge.
///
/// The route has the same tenant/service shape as the protected secrets
/// exchange. The wildcard subscription is only platform trust; the service
/// still requires the registered edge and scoped reply inbox.
pub const STATIC_CREDENTIAL_CONTROL_SUBSCRIPTION: &str = "*.secrets.v1.service.*.StaticCredentialControlService.*";
