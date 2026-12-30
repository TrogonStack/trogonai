//! Durable key-custody admission for the platform key backend registrations.
//!
//! The crate owns the registration stream's deciders, its JetStream-backed
//! repository, and a read-model projection that yields
//! [`trogon_key_management::KeyAdmissionView`]. Provider adapters, transport
//! authorization, and receipt verification stay with their owners.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod assembly;
pub mod commands;
pub use commands::{
    BindExternalKeyCommand, KeyCustodyDecideError, PauseKeyBackendCommand, RegisterKeyBackendCommand,
    ResumeKeyBackendCommand, RetireKeyBackendCommand, ValidateKeyBackendCommand, bind_external_key_from_proto,
    pause_key_backend_from_proto, register_key_backend_from_proto, resume_key_backend_from_proto,
    retire_key_backend_from_proto, validate_key_backend_from_proto,
};
pub mod data_plane;
pub mod default_key;
mod event_codec;
pub mod files_generation;
mod generation_accounting;
pub mod journal_generation;
pub mod journal_invalidation;
pub mod openbao_binding_validation;
pub mod openbao_key_state;
pub mod process;
mod projection;
pub mod read;
pub mod reconciliation;
pub mod registration_dispatch;
mod repository;
pub mod routing;
pub mod sealing_streams;
pub mod session_generation;
pub mod session_invalidation;
mod state;
mod subject;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use assembly::{
    AssemblySetDefaultKeyError, CustodyAdmission, CustodyDefaultKeyDispatch, CustodyDefaultKeyRouter,
    CustodyKeyManagement, CustodyKeyStateObservationError, CustodyKeyStateObservationPass, CustodyKeyStateObserver,
    CustodyReconciler, CustodyRegistrationDispatch, CustodySetDefaultKeyError, CustodyTenantAdminError,
    CustodyValidation, DefaultKeyStore, KEY_CUSTODY_BINDING_RECORDS_BUCKET, KEY_CUSTODY_KEY_REF_CLAIMS_BUCKET,
    KEY_CUSTODY_KEY_STATE_OBSERVATIONS_BUCKET, KeyCustodyAssembly, KeyCustodyStoreConfig, KeyCustodyStoreError,
    KeyCustodyStores, OwnerLocatorReadError, ProjectionCatchUpError, RegistrationStore, ScopedKeyCustodyAssemblyError,
};
pub use data_plane::{
    FileJwtAssertion, FileJwtAssertionError, JwtWorkloadCredential, JwtWorkloadCredentialError, OpenBaoDataPlaneAuth,
};
pub use default_key::{KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET, TenantAdminResolutionError, resolve_tenant_admin};
pub use event_codec::{KEY_BACKEND_EVENT_TYPE, KeyBackendEvent};
pub use openbao_binding_validation::{
    BindingAdmission, KvProtectedBindingRecords, KvProtectedBindingRecordsError, OpenBaoBindingValidation,
    OpenBaoBindingValidationError, OpenBaoBindingValidationInputError, OpenBaoRegistrationFacts,
    OpenBaoRegistrationSource, OpenBaoTokenScope, OpenBaoTokenSource, OwnerLocatorError, PreflightError,
    ProtectedBindingRecordKey, ProtectedBindingRecords, StaticOpenBaoToken,
};
#[cfg(any(test, feature = "test-support"))]
pub use openbao_binding_validation::{InMemoryProtectedBindingRecords, InMemoryProtectedBindingRecordsError};
pub use openbao_key_state::{
    InvalidKeyStateObservationScheduleError, KeyStateObservationFailure, KeyStateObservationPass,
    KeyStateObservationReport, KeyStateObservationSchedule, ObservationTime, OpenBaoKeyStateObservationError,
    OpenBaoKeyStateObserver, SystemObservationTime,
};
pub use process::{
    AppRoleOpenBaoTokenSource, AppRoleOpenBaoTokenSourceError, KeyCustodyProcess, KeyCustodyProcessConfig,
    KeyCustodyProcessConfigError, KeyCustodyProcessError,
};
pub use projection::{
    AdmissionView, AuthoritativeBinding, AuthoritativeRegistration, AuthoritativeRegistrationReader,
    InMemoryProjection, InMemoryProjectionError, KeyCustodyProjection, KvProjection, KvProjectionError, ObservedAt,
    ProjectedAdmission, ProjectedBinding, ProjectedCapability, ProjectedKeyState, ProjectedKeyStateObservation,
    ProjectedLifecycle, ProjectedRegistration, ProjectionApplyError, RoutedKey,
};
pub use read::KeyCustodyRead;
pub use reconciliation::{AuditedKeyRef, KeyRefEnumerationError, KeyStateReconciler, KeyStateReconciliationError};
pub use repository::{
    CustodyCommandError, CustodyExecution, KeyCustodyRepository, LoadError, LoadedRegistration, RepositoryError,
    RepositoryRegistrationReader, apply_events,
};
pub use routing::{DefaultKeyRouter, DefaultKeyRoutingError, OpenBaoKeyManagement};
pub use sealing_streams::{
    EnsureSealingStreamError, ensure_sealing_data_keys_stream, ensure_sealing_key_invalidations_stream,
    ensure_sealing_streams, sealing_data_keys_stream_config, sealing_data_keys_stream_name,
    sealing_key_invalidations_stream_config, sealing_key_invalidations_stream_name,
};
pub use session_invalidation::{
    ProtectedInvalidationError, ProtectedInvalidationPublisher, SEALING_KEY_INVALIDATIONS_BUCKET,
    SessionInvalidationDenied, SessionInvalidationHealth, SessionInvalidationReady, SessionInvalidationReceiver,
    SessionInvalidationUnhealthy, SessionInvalidationWatch, SessionInvalidationWatchError,
    SessionInvalidationWatchState,
};
pub use state::{BoundKey, EvolveError, KeyCustodyState, RegistrationState};
pub use subject::{
    EnsureKeyCustodyStreamError, KEY_CUSTODY_EVENT_SUBJECT_PREFIX, KEY_CUSTODY_PROJECTION_BUCKET,
    KEY_CUSTODY_SNAPSHOT_BUCKET, KEY_CUSTODY_STREAM, KeyCustodySubjectError, KeyCustodySubjectResolver,
    ensure_key_custody_stream,
};
