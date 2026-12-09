//! Custody-side OAuth account identity and attempt/stage receipts.
//!
//! The registered probe worker seals an [`AccountIdentityProbe`] to custody's
//! authenticated xkey. Custody admits that worker, validates the exact
//! attempt/stage/correlation and pinned release/app/owner/resource boundary,
//! computes keyed aliases, and commits the canonical claim, every accepted
//! generation alias and the attempt/stage receipt in one atomic registry
//! operation. The registered connections service then reads the receipt by
//! exact attempt, staged version and correlation.
//!
//! Receipts are never accepted from callers. An unknown caller/scope is
//! `DENIED`; an admitted scope with no committed receipt is `absent`.
//! Missing live authorities fail closed. The exact owning authority is named
//! by [`AccountIdentityAuthorityOwner`]:
//! - Connector control must supply the registered connections service,
//!   registered probe worker class and xkeys, authoritative authorization
//!   attempts, and ProviderApp/ConnectorRelease state.
//! - The secrets-service composition root must supply the account-identity
//!   key authority and durable registry, with an external monotonic recovery
//!   fence established after claim/receipt reconciliation.
//!
//! [`AccountIdentityRegistry`] stores one complete image per tenant/custody
//! project. [`JetStreamAccountIdentityStore`] compare-and-swaps that image in
//! one operator-managed KV key, so aliases and the receipt cannot be split
//! into separate non-atomic writes. Rotation, claim-append fencing, bootstrap
//! reconciliation and the Connector client/startup wiring are separate
//! owner obligations; this module does not invent them.

mod authority;
mod framing;
#[cfg(feature = "connector-authority")]
pub mod history_authority;
mod keys;
mod registry;
mod scope;
mod sealer;
mod service;
mod store;
mod transport;
mod wire;

#[cfg(test)]
mod tests;

pub use authority::{
    AccountIdentityAuthority, AccountIdentityAuthorityOwner, AccountIdentityCaller, AccountIdentityCallerError,
    AccountIdentityMethod, AuthorityError, AuthorizedAttempt, AuthorizedProbeWorker,
    UnavailableAccountIdentityAuthority,
};
pub use framing::{
    AuthorizedBoundary, FingerprintBoundary, FingerprintInput, IdentityAppBoundary, IdentityComponentRequirements,
    IdentityFrameError, IdentityOwner, ProviderIdentityTuple, claim_id, provider_account,
};
pub use keys::{
    AccountIdentityKey, AccountIdentityKeys, AdmittedKeyRing, KeyError, StaticAccountIdentityKeys, StaticKeyRing,
    UnavailableAccountIdentityKeys,
};
pub use registry::{
    AccountIdentityRegistry, AccountIdentityStore, CanonicalClaim, REGISTRY_FORMAT_VERSION, ReceiptLookup,
    ReceiptRecord, RegistryAllocation, RegistryError, RegistryImage, RegistryStatus, RegistryStoreError,
    StoredRegistry,
};
pub use scope::{RegistryScope, RegistryScopeError};
pub use sealer::{AccountIdentityProbeSealer, ProbeSealError, XkeyAccountIdentityProbeSealer};
pub use service::{AccountIdentityError, AccountIdentityService, AccountIdentityServiceError};
pub use store::{ACCOUNT_IDENTITY_REGISTRY_BUCKET, JetStreamAccountIdentityStore, JetStreamAccountIdentityStoreError};
pub use transport::{
    AccountIdentityServer, AccountIdentityServerError, FINGERPRINT_ACCOUNT_IDENTITY_SUBSCRIPTION,
    GET_ACCOUNT_IDENTITY_RECEIPT_SUBSCRIPTION,
};
pub use wire::{AccountIdentityWire, AccountIdentityWireError};
