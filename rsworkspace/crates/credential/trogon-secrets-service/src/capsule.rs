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

mod constants;
pub use constants::CAPSULE_CONSUME_SUBSCRIPTION;
pub use constants::CAPSULE_MAX_LIFETIME;
pub use constants::CAPSULE_OPEN_SUBSCRIPTION;
pub(crate) use constants::CAPSULE_REF_ATTEMPTS;
