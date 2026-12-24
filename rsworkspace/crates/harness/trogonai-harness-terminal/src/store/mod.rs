//! What a store persists, and the limits and schema versions its records must
//! respect.

pub mod artifact_cleanup;
pub mod authority_store;
pub mod checkpoint_file;
pub mod close_store;
mod constants;
pub mod durable_session;
pub use durable_session::{CatalogAlwaysAdmits, OwnerCatalogVerifier, ProfileCapacity, UnlimitedProfileCapacity};
pub mod eviction;
pub mod failure;
pub mod naming;
#[cfg(test)]
pub(crate) mod observed_dir;
pub mod options;
#[cfg(test)]
pub(crate) mod owner_fixture;
pub mod owner_identity;
#[cfg(test)]
mod owner_reconciliation_tests;
pub mod profile_store;
pub mod proof;
pub mod proof_store;
pub mod record;
pub mod record_store;
pub mod recovery_evidence;
pub mod takeover_reconciliation;
pub mod wire;

pub use failure::{CloseRecoveryErrorClass, CloseRecoveryFault, FailurePoint, classify_close_recovery_error};
pub use options::{InvalidStoreOptions, InvalidStoreOptionsError, Options};
pub use profile_store::{
    LoadOrCreateOwnerCatalogClaimError, OpenProfileStoreError, OwnerAuthorityReload, OwnerCatalogAuthorityReload,
    ProfileStore, ReloadAuthorityError, load_or_create_owner_catalog_claim, reload_owner_authority_claim,
};
pub use record::{
    InvalidPersistedTermination, InvalidPersistedTerminationError, InvalidRecord, InvalidRecordError,
    PersistedTermination, Record, RecordWire,
};
pub use wire::{
    AuthorityWire, CloseTransaction, DurableEvent, EventWire, InvalidCloseTransaction, InvalidCloseTransactionError,
    InvalidDurableEvent, InvalidDurableEventError, InvalidJournalFile, InvalidJournalFileError, JournalFile,
    OwnerCatalogAuthorityWire,
};

pub(crate) use crate::store::constants::{
    AUTHORITY_SCHEMA_VERSION, CHECKPOINT_HEADER_BYTES, CHECKPOINT_MAGIC, CHECKPOINT_SCHEMA_VERSION,
    CLOSE_TRANSACTION_SCHEMA_VERSION, DEFAULT_SEGMENT_BYTES, EVENT_RETENTION_LIMIT, EVENT_SCHEMA_VERSION,
    MAX_EVENT_BYTES, MAX_RECORD_BYTES, OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION, RECORD_SCHEMA_VERSION,
};
pub use crate::store::constants::{PER_SESSION_PAYLOAD_LIMIT, PROFILE_PAYLOAD_LIMIT};
