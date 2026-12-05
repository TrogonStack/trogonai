//! Typed `<tenant>.token-sets` key-series selection.
//!
//! [`TokenSetKeySeriesSource`] is the narrow authority the service implements
//! from its key-custody state. A seal resolves the current series from
//! authoritative key history. An open resolves the exact generation and
//! `KeyRef`s the envelope already stores, so a later default-key rotation or
//! tier change never retargets an existing envelope.

use std::fmt;
use std::future::Future;
use std::num::NonZeroU32;

use trogon_key_management::KeyRef;
use trogonai_proto::connections::types::v1alpha1::AuditCorrelationId;
use trogonai_proto::hierarchy::v1alpha1::NodeId;

use crate::broker_material::TokenSetSealBinding;

pub const TOKEN_SET_STORE: &str = "token-sets";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenSetSeries(String);

impl TokenSetSeries {
    pub fn for_tenant(tenant: &NodeId) -> Result<Self, TokenSetKeySelectionError> {
        if tenant.value.is_empty() || tenant.value.contains('.') {
            return Err(TokenSetKeySelectionError::Invalid);
        }
        Ok(Self(format!("{}.{TOKEN_SET_STORE}", tenant.value)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TokenSetSeries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenSetKeySeries {
    series: TokenSetSeries,
    generation: NonZeroU32,
    key_ref: KeyRef,
    customer_key_ref: Option<KeyRef>,
}

impl TokenSetKeySeries {
    /// Selects the platform share for a platform-managed generation.
    pub fn new(tenant: &NodeId, generation: u32, key_ref: KeyRef) -> Result<Self, TokenSetKeySelectionError> {
        let series = TokenSetSeries::for_tenant(tenant)?;
        let generation = NonZeroU32::new(generation).ok_or(TokenSetKeySelectionError::Invalid)?;
        Ok(Self {
            series,
            generation,
            key_ref,
            customer_key_ref: None,
        })
    }

    /// Selects both shares for a customer-managed generation, with the platform share first.
    pub fn customer_managed(
        tenant: &NodeId,
        generation: u32,
        platform_key_ref: KeyRef,
        customer_key_ref: KeyRef,
    ) -> Result<Self, TokenSetKeySelectionError> {
        if platform_key_ref == customer_key_ref {
            return Err(TokenSetKeySelectionError::Invalid);
        }
        let mut series = Self::new(tenant, generation, platform_key_ref)?;
        series.customer_key_ref = Some(customer_key_ref);
        Ok(series)
    }

    pub fn series(&self) -> &TokenSetSeries {
        &self.series
    }

    pub fn generation(&self) -> NonZeroU32 {
        self.generation
    }

    pub fn wrapping_keys(&self) -> impl Iterator<Item = &KeyRef> {
        std::iter::once(&self.key_ref).chain(self.customer_key_ref.iter())
    }

    /// The platform share, which is always the first wrapping key.
    pub fn platform_key_ref(&self) -> &KeyRef {
        &self.key_ref
    }

    /// The customer share when this generation is customer managed.
    pub fn customer_key_ref(&self) -> Option<&KeyRef> {
        self.customer_key_ref.as_ref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenSetKeySelectionError {
    Unavailable,
    Denied,
    UnknownGeneration,
    Invalid,
}

/// Resolves the key series for a seal (`generation` is `None`, meaning the
/// current generation) or for an open (`generation` is the envelope's exact
/// generation).
///
/// For an open, `stored_keys` carries the envelope's `kek_ref` values in wrap
/// order. The source authorizes those exact stored references against current
/// custody facts; it never substitutes the current default. For a seal,
/// `stored_keys` is empty and the source resolves the current key history.
pub trait TokenSetKeySeriesSource: Send + Sync {
    fn select(
        &self,
        binding: &TokenSetSealBinding,
        generation: Option<NonZeroU32>,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<TokenSetKeySeries, TokenSetKeySelectionError>> + Send;

    /// Resolves the exact series an envelope stores for an open.
    ///
    /// `stored_keys` carries the envelope's `kek_ref` values in wrap order.
    /// The default delegates to [`Self::select`] for sources that resolve a
    /// generation from their own history. A production source backed by
    /// authoritative custody state overrides this to authorize the stored
    /// references directly, so a later default or tier change never retargets
    /// an existing envelope.
    fn select_stored(
        &self,
        binding: &TokenSetSealBinding,
        generation: NonZeroU32,
        stored_keys: &[KeyRef],
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<TokenSetKeySeries, TokenSetKeySelectionError>> + Send {
        let _ = stored_keys;
        self.select(binding, Some(generation), correlation_id)
    }

    /// Re-authorizes an already selected series for `usage`.
    ///
    /// Sealing calls this after the provider wrap awaits and before the
    /// prepared lease is returned, so a pause that lands while wrapping is in
    /// flight cannot produce usable lease material. The default is a no-op for
    /// fixed test sources; production sources must enforce live admission.
    fn recheck(
        &self,
        series: &TokenSetKeySeries,
        tenant: &NodeId,
        usage: trogon_key_management::KeyUsage,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<(), TokenSetKeySelectionError>> + Send {
        let _ = (series, tenant, usage, correlation_id);
        async { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(value: &str) -> NodeId {
        NodeId {
            value: value.to_owned(),
        }
    }

    #[test]
    fn series_is_the_tenant_token_set_store() {
        let series = TokenSetSeries::for_tenant(&tenant("tenant-node")).expect("series");
        assert_eq!(series.as_str(), "tenant-node.token-sets");
    }

    #[test]
    fn series_refuses_an_ambiguous_tenant() {
        assert_eq!(
            TokenSetSeries::for_tenant(&tenant("tenant.with.dot")),
            Err(TokenSetKeySelectionError::Invalid)
        );
        assert_eq!(
            TokenSetSeries::for_tenant(&tenant("")),
            Err(TokenSetKeySelectionError::Invalid)
        );
    }

    #[test]
    fn key_series_requires_a_positive_generation() {
        let key_ref = KeyRef::new("key-1").expect("key ref");
        assert_eq!(
            TokenSetKeySeries::new(&tenant("tenant-node"), 0, key_ref),
            Err(TokenSetKeySelectionError::Invalid)
        );
    }
}
