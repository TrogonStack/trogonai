//! ADR 0083 whole-object sealing over the generated `SealedContent` envelope.
//!
//! The crate provides the object AAD/series, HKDF generation-key derivation,
//! AES-256-GCM seal/open and the lease boundary. It deliberately ships no
//! production lease issuer or static key source: a deployment must supply a
//! `LeaseForSeal`/`LeaseForOpen` implementation backed by Key Custody. The
//! Key Management adapter is a reference wrapping adapter, not a production
//! lease issuer, cache, or claim-blob naming authority.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod context;
mod derive;
mod envelope;
mod invalidation;
mod key_management;
mod lease;
mod sealer;
mod value;

pub use context::SealingContext;
pub use derive::{DeriveKeysError, derive_data_key, derive_keys};
pub use envelope::{EnvelopeDecodeError, EnvelopeError, SealedEnvelope};
pub use invalidation::InvalidationWatermark;
pub use key_management::{
    ConfirmedSealReservation, KeyManagementSealing, KeyManagementSealingError, SealingKeySet, SealingKeySetError,
    SealingKeySource,
};
pub use lease::{
    LeaseForOpen, LeaseForSeal, LeasedOpenError, LeasedOpener, LeasedSealError, LeasedSealer, OpenLease, SealLease,
};
pub use sealer::{OpenError, Opener, SealError, Sealer};
pub use value::{
    AadLayout, AadLayoutError, BucketName, BucketNameError, DataKey, DataKeyError, DataKeyRef, DataKeyRefError,
    EventType, EventTypeError, GcmNonce, GcmNonceError, Generation, GenerationError, KekRef, KekRefError, KvKey,
    KvKeyError, KvStoreName, KvStoreNameError, LengthPrefixError, LengthPrefixed, MessageFullName,
    MessageFullNameError, NamingKey, NamingKeyError, NatsMessageId, NatsMessageIdError, ObjectName, ObjectNameError,
    ObjectStoreName, ObjectStoreNameError, SealTooLargeError, SealedCiphertext, SealedCiphertextError,
    SealingAlgorithm, SealingAlgorithmError, SealingUnits, SealingUnitsError, SeriesId, SeriesIdError, Share,
    ShareError, ShareWrap, ShareWrapError, ShareWraps, ShareWrapsError, StoreName, StoreNameError, StoredSubject,
    StoredSubjectError, StreamName, StreamNameError, TenantId, TenantIdError, WrappedDek, WrappedDekError,
    WrappingAlgorithm, WrappingAlgorithmError,
};
