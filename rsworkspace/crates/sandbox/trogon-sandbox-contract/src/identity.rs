//! Identifiers and small value types that several domain modules name (lease, provider,
//! operation, sandbox, native). They sit below every domain module so the module graph
//! stays acyclic; a type here must not depend on a domain module.

mod lease_epoch;
mod lease_epoch_error;
mod lease_id;
mod lease_name;
mod lease_name_error;
mod lease_ttl;
mod operation_id;
mod provider_kind;
mod provider_volume_id;
mod provider_volume_id_error;
mod provider_volume_ref;

pub use lease_epoch::LeaseEpoch;
pub use lease_epoch_error::LeaseEpochError;
pub use lease_id::LeaseId;
pub use lease_name::LeaseName;
pub use lease_name_error::LeaseNameError;
pub use lease_ttl::LeaseTtl;
pub use operation_id::OperationId;
pub use provider_kind::{IsolationTier, ProviderKind};
pub use provider_volume_id::ProviderVolumeId;
pub use provider_volume_id_error::ProviderVolumeIdError;
pub use provider_volume_ref::ProviderVolumeRef;
