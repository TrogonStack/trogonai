//! KSM-backed token-set envelope for native OAuth custody (ADR 0083/0095).
//!
//! [`KsmTokenSetEnvelope`] implements the custody read/refresh ports
//! [`TokenSetOpener`] and [`TokenSetSealer`] with the repository's
//! `trogon-key-management` wrapping ports. It seals the ADR 0095 token-set
//! JSON object in an ADR 0083 `SealedContent` envelope under the tenant's
//! `<tenant>.token-sets` series, with the `trogon/sealing/token-set/v1`
//! associated-data layout binding the tenant, `SecretRef`, purpose and bundle
//! generation. Both the platform and customer shares are required when the
//! selected generation belongs to a customer-managed tier.
//!
//! This checkout does not yet contain the `trogon-sealing` crate, so the
//! `SealedContent` codec in [`envelope`] is a local, wire-compatible
//! implementation of the ADR 0083 format. It can be replaced by that crate's
//! `SealedEnvelope` once it lands. [`KeyCustodyTokenSetKeySeries`] is the
//! production [`TokenSetKeySeriesSource`], backed by the default-key history,
//! authoritative registration tier and live admission view.

mod envelope;
mod key_series;
mod key_series_source;
mod ksm;
mod plaintext;

#[cfg(test)]
mod tests;

pub use key_series::{
    TOKEN_SET_STORE, TokenSetKeySelectionError, TokenSetKeySeries, TokenSetKeySeriesSource, TokenSetSeries,
};
pub(crate) use key_series_source::KeyCheckError;
pub use key_series_source::{
    CurrentKeyError, CurrentTokenSetKey, CustodyTokenSetKeySeries, DefaultKeyHistory, HistoricalKey, KeyCustodyTier,
    KeyCustodyTokenSetKeySeries, TenantKeyTier, TenantKeyTierError, TenantKeyTierSource, TokenSetKeyHistory,
    TokenSetKeyHistoryError,
};
pub use ksm::{
    CustodyTokenSetEnvelope, KsmErrorCategory, KsmErrorClass, KsmPreparedTokenSetSeal, KsmTokenSetEnvelope,
    SEALING_PURPOSE, SEALING_RESOURCE_TYPE, TokenSetKsm,
};
