use std::error::Error;
use std::future::Future;
use std::num::NonZeroU32;

use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyPurpose, MaterialSuite, ResourceId, ResourceTypeId, TenantId,
    UnwrapDek, WrapDek, WrappedDek,
};
use zeroize::Zeroizing;

use super::{
    SessionDataKeyRef, SessionFactContext, SessionKeyWrap, SessionSealingAuthority, SessionSealingKeySet,
    SessionSealingLease,
};

const SEALING_PURPOSE: &str = "sealing";
const SEALING_RESOURCE_TYPE: &str = "trogon.sealing/series";
const DEK_LABEL: &str = "trogon/sealing/dek/v1";
const KEY_LEN: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum KeyManagementSealingError<S, K>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    #[error("authoritative Session key selection failed")]
    Selection(#[source] S),
    #[error("Session share wrapping failed")]
    Wrapping(#[source] K),
    #[error("Session share unwrapping failed")]
    Unwrapping(#[source] K),
    #[error("Session sealing key selection is invalid")]
    InvalidSelection,
    #[error("Session sealing randomness is unavailable")]
    Random,
}

/// Resolves the authoritative keys for a new Session envelope or for the
/// exact generation and wraps an existing envelope names.
///
/// This is the remaining production key contract. The implementation belongs
/// to the Key Custody owner, which must preserve per-series generations and
/// authorize every stored wrapping key before returning it.
pub trait SessionSealingKeySource: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn current_key(
        &self,
        context: &SessionFactContext,
    ) -> impl Future<Output = Result<SessionSealingKeySet, Self::Error>> + Send;

    fn stored_key(
        &self,
        context: &SessionFactContext,
        key_ref: &SessionDataKeyRef,
        wraps: &[SessionKeyWrap],
    ) -> impl Future<Output = Result<SessionSealingKeySet, Self::Error>> + Send;
}

impl<T> SessionSealingKeySource for std::sync::Arc<T>
where
    T: SessionSealingKeySource + ?Sized,
{
    type Error = T::Error;

    async fn current_key(&self, context: &SessionFactContext) -> Result<SessionSealingKeySet, Self::Error> {
        (**self).current_key(context).await
    }

    async fn stored_key(
        &self,
        context: &SessionFactContext,
        key_ref: &SessionDataKeyRef,
        wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingKeySet, Self::Error> {
        (**self).stored_key(context, key_ref, wraps).await
    }
}

/// Real Key Management adapter for [`super::SessionSealingAuthority`].
///
/// New seals use one random 32-byte share per wrapping key. Opens unwrap the
/// exact stored shares. Both paths derive the data key with ADR 0083 HKDF and
/// bind every provider operation to the tenant, series, generation and
/// sealing purpose. There is no static or plaintext fallback.
#[derive(Clone, Debug)]
pub struct KeyManagementSealing<S, K> {
    source: S,
    kms: K,
}

impl<S, K> KeyManagementSealing<S, K> {
    pub fn new(source: S, kms: K) -> Self {
        Self { source, kms }
    }

    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn kms(&self) -> &K {
        &self.kms
    }
}

impl<S, K> SessionSealingAuthority for KeyManagementSealing<S, K>
where
    S: SessionSealingKeySource,
    K: WrapDek + UnwrapDek<Error = <K as WrapDek>::Error> + Send + Sync,
{
    type Error = KeyManagementSealingError<S::Error, <K as WrapDek>::Error>;

    async fn seal_lease(&self, context: &SessionFactContext) -> Result<SessionSealingLease, Self::Error> {
        let selection = self
            .source
            .current_key(context)
            .await
            .map_err(KeyManagementSealingError::Selection)?;
        validate_selection(context, &selection)?;
        let binding = sealing_binding(context, selection.series(), selection.generation())?;
        let mut shares = Vec::with_capacity(selection.wrapping_keys().len());
        let mut wraps = Vec::with_capacity(selection.wrapping_keys().len());
        for key in selection.wrapping_keys() {
            let mut share = Zeroizing::new([0u8; KEY_LEN]);
            SystemRandom::new()
                .fill(share.as_mut_slice())
                .map_err(|_| KeyManagementSealingError::Random)?;
            let wrapped = self
                .kms
                .wrap_dek(key, Dek::from_bytes(Zeroizing::new(*share)), &binding)
                .await
                .map_err(KeyManagementSealingError::Wrapping)?;
            if wrapped.suite() != MaterialSuite::Dek32V1 || wrapped.format_version() != 1 {
                return Err(KeyManagementSealingError::InvalidSelection);
            }
            let wrap = SessionKeyWrap::new(key.as_str(), wrapped.adapter_payload().to_vec())
                .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
            shares.push(share);
            wraps.push(wrap);
        }
        let key_ref = SessionDataKeyRef::new(selection.series(), selection.generation())
            .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        let data_key = derive_data_key(&shares, selection.series(), selection.generation())
            .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        SessionSealingLease::new(key_ref, data_key, wraps).map_err(|_| KeyManagementSealingError::InvalidSelection)
    }

    async fn open_lease(
        &self,
        context: &SessionFactContext,
        key_ref: &SessionDataKeyRef,
        wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingLease, Self::Error> {
        let selection = self
            .source
            .stored_key(context, key_ref, wraps)
            .await
            .map_err(KeyManagementSealingError::Selection)?;
        validate_selection(context, &selection)?;
        if selection.series() != key_ref.series()
            || selection.generation() != key_ref.generation()
            || selection.wrapping_keys().len() != wraps.len()
            || selection
                .wrapping_keys()
                .iter()
                .zip(wraps)
                .any(|(key, wrap)| key.as_str() != wrap.kek_ref())
        {
            return Err(KeyManagementSealingError::InvalidSelection);
        }
        let binding = sealing_binding(context, selection.series(), selection.generation())?;
        let mut shares = Vec::with_capacity(wraps.len());
        for (key, wrap) in selection.wrapping_keys().iter().zip(wraps) {
            let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, wrap.wrapped_dek().to_vec())
                .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
            let dek = self
                .kms
                .unwrap_dek(key, &wrapped, &binding)
                .await
                .map_err(KeyManagementSealingError::Unwrapping)?;
            let mut share = Zeroizing::new([0u8; KEY_LEN]);
            share.copy_from_slice(dek.expose());
            shares.push(share);
        }
        let data_key = derive_data_key(&shares, selection.series(), selection.generation())
            .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        SessionSealingLease::new(key_ref.clone(), data_key, wraps.to_vec())
            .map_err(|_| KeyManagementSealingError::InvalidSelection)
    }
}

fn validate_selection<S, K>(
    context: &SessionFactContext,
    selection: &SessionSealingKeySet,
) -> Result<(), KeyManagementSealingError<S, K>>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    if selection.series() != context.series()
        || selection.wrapping_keys().is_empty()
        || selection.wrapping_keys().len() > 2
    {
        return Err(KeyManagementSealingError::InvalidSelection);
    }
    Ok(())
}

fn sealing_binding<S, K>(
    context: &SessionFactContext,
    series: &str,
    generation: NonZeroU32,
) -> Result<AuthenticatedBinding, KeyManagementSealingError<S, K>>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    let tenant = TenantId::new(context.tenant()).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let resource_type =
        ResourceTypeId::new(SEALING_RESOURCE_TYPE).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let resource =
        ResourceId::new(format!("{series}/{generation}")).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let purpose = KeyPurpose::new(SEALING_PURPOSE).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let version = BindingVersion::new(1).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    Ok(AuthenticatedBinding::new(
        tenant,
        resource_type,
        resource,
        purpose,
        version,
    ))
}

struct OutputLen;

impl KeyType for OutputLen {
    fn len(&self) -> usize {
        KEY_LEN
    }
}

pub(super) fn derive_data_key(
    shares: &[Zeroizing<[u8; KEY_LEN]>],
    series: &str,
    generation: NonZeroU32,
) -> Result<Zeroizing<[u8; KEY_LEN]>, ()> {
    let mut info = Vec::new();
    push_lp(&mut info, DEK_LABEL.as_bytes())?;
    info.extend_from_slice(&1u32.to_be_bytes());
    push_lp(&mut info, series.as_bytes())?;
    info.extend_from_slice(&generation.get().to_be_bytes());
    let mut ikm = Zeroizing::new(Vec::with_capacity(shares.len() * KEY_LEN));
    for share in shares {
        ikm.extend_from_slice(share.as_slice());
    }
    let prk = Salt::new(HKDF_SHA256, &[]).extract(&ikm);
    let mut data_key = Zeroizing::new([0u8; KEY_LEN]);
    prk.expand(&[info.as_slice()], OutputLen)
        .and_then(|okm| okm.fill(data_key.as_mut_slice()))
        .map_err(|_| ())?;
    Ok(data_key)
}

fn push_lp(output: &mut Vec<u8>, value: &[u8]) -> Result<(), ()> {
    let len = u32::try_from(value.len()).map_err(|_| ())?;
    output.extend_from_slice(&len.to_be_bytes());
    output.extend_from_slice(value);
    Ok(())
}
