//! Short-lived PKCE transaction capsules (ADR#0094 Decision 3).
//!
//! [`CapsuleCustody`] opens a capsule for one authorization attempt and
//! consumes it once, at code exchange, for the broker's registered recipient
//! xkey. Opening generates the RFC 7636 verifier and returns only the S256
//! challenge and an opaque capsule reference. The verifier is sealed under a
//! dedicated custody storage key before it reaches JetStream KV, so the bucket
//! holds ciphertext only and survives service replicas and restarts.
//!
//! Consuming is atomic and one-use: the capsule is read at a JetStream
//! revision, its tenant/project/attempt binding and expiry are checked, and it
//! is deleted at that exact revision. Only the caller that wins the delete
//! receives the verifier, sealed to the admitted registered recipient.
//!
//! [`CapsuleServer`] binds the protected exchange subjects when its caller
//! supplies custody with a live [`CapsuleAdmission`] authority.
//! [`RegisteredCapsuleAdmission`] is the production-facing adapter over a
//! [`CapsuleServiceRegistry`]. That registry is the missing authoritative
//! source for the exact connections service, broker, and broker recipient
//! xkey; [`UnavailableCapsuleRegistry`] fails closed until it exists.

mod admission;
mod cipher;
mod custody;
mod record;
mod registry;
mod store;
mod transport;
mod wire;

#[cfg(test)]
mod tests;

pub use admission::{
    AdmittedCapsuleRecipient, CapsuleAdmission, CapsuleAdmissionError, CapsuleCaller, CapsuleCallerError, CapsuleScope,
    CapsuleScopeError, RegisteredCapsuleAdmission,
};
pub use cipher::{CapsuleCipher, CapsuleCipherError};
pub use custody::{
    CapsuleConsumeRequest, CapsuleCustody, CapsuleError, CapsuleOpenRequest, ConsumedCapsule, OpenedCapsule,
};
pub use registry::{
    CapsuleRegistryError, CapsuleServiceRegistration, CapsuleServiceRegistry, RegisteredCapsuleBroker,
    RegisteredCapsuleService, StaticCapsuleRegistry, StaticCapsuleRegistryError, UnavailableCapsuleRegistry,
};
pub use store::{
    CAPSULE_BUCKET, CAPSULE_BUCKET_MIN_MAX_AGE, CapsuleStore, CapsuleStoreError, JetStreamCapsuleStore,
    JetStreamCapsuleStoreError, SealedCapsule, StoredCapsule,
};
pub use transport::{CapsuleServer, CapsuleServerError};
pub use wire::{CAPSULE_DEADLINE, CapsuleConsumeAnswer, CapsuleOpenAnswer};

use std::time::Duration;

/// The longest a capsule may live, matching the ADR#0094 operational default
/// for the attempt, state and capsule lifetime.
pub const CAPSULE_MAX_LIFETIME: Duration = Duration::from_secs(600);

/// The subject the connections service calls to open a capsule.
pub const CAPSULE_OPEN_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.OpenTransactionCapsule";

/// The subject the broker calls to consume a capsule.
pub const CAPSULE_CONSUME_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.ConsumeTransactionCapsule";

/// How many random capsule references `open` tries before it gives up. A
/// collision is a 2^-256 event; the bound exists so a broken store cannot
/// spin forever.
pub(crate) const CAPSULE_REF_ATTEMPTS: usize = 4;
