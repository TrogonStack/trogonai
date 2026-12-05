//! KSM-backed sealing and opening for the token-set envelope.

use std::error::Error;
use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use tokio::time::Instant;
use trogon_key_custody::{
    CustodyKeyManagement, DefaultKeyStore, KeyCustodyAssembly, KvProjection, OpenBaoTokenSource, RegistrationStore,
    RepositoryRegistrationReader,
};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, MaterialSuite,
    ResourceId, ResourceTypeId, TenantId, UnwrapDek, WrapDek, WrappedDek,
};
use trogon_key_management_openbao::AdapterError;
use trogonai_proto::connections::types::v1alpha1::AuditCorrelationId;
use trogonai_proto::secrets::credentials::v1alpha1::CredentialPurpose;
use zeroize::Zeroizing;

use crate::broker_material::{
    OpenedTokenSet, PreparedTokenSetSeal, RefreshTokenSetSealer, TokenSetOpenError, TokenSetOpener, TokenSetPlaintext,
    TokenSetSealBinding, TokenSetSealError, TokenSetSealer,
};

use super::envelope::{EnvelopeError, SealingAlgorithm, TokenSetEnvelope, TokenSetWrap};
use super::key_series::{TOKEN_SET_STORE, TokenSetKeySelectionError, TokenSetKeySeriesSource, TokenSetSeries};
use super::key_series_source::CustodyTokenSetKeySeries;
use super::plaintext::{PlaintextError, decode_plaintext, encode_plaintext};

pub const SEALING_PURPOSE: &str = "sealing";
pub const SEALING_RESOURCE_TYPE: &str = "trogon.sealing/series";

const DEK_LABEL: &str = "trogon/sealing/dek/v1";
const KEY_LEN: usize = 32;
const SEALING_LEASE_LIFETIME: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KsmErrorCategory {
    Denied,
    Unavailable,
    Integrity,
    Internal,
}

pub trait KsmErrorClass: Error {
    fn category(&self) -> KsmErrorCategory;
}

impl KsmErrorClass for KeyOperationError {
    fn category(&self) -> KsmErrorCategory {
        match self {
            Self::KeyUseDenied(_) | Self::BindingMismatch | Self::UnsupportedCapability => KsmErrorCategory::Denied,
            Self::ProviderUnavailable | Self::ProviderThrottled => KsmErrorCategory::Unavailable,
            Self::TransportIntegrityMismatch | Self::IntegrityFailure => KsmErrorCategory::Integrity,
            Self::InternalFailure => KsmErrorCategory::Internal,
        }
    }
}

impl<E: Error + 'static> KsmErrorClass for AdapterError<E> {
    fn category(&self) -> KsmErrorCategory {
        KsmErrorClass::category(&self.category())
    }
}

/// The narrow KSM authority the token-set envelope needs. The blanket
/// implementation adapts any `WrapDek + UnwrapDek` port whose error classifies
/// itself.
pub trait TokenSetKsm: Send + Sync {
    type Error: KsmErrorClass + Send + Sync + 'static;

    fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> impl Future<Output = Result<WrappedDek, Self::Error>> + Send;

    fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> impl Future<Output = Result<Dek, Self::Error>> + Send;
}

impl<T, E> TokenSetKsm for T
where
    T: WrapDek<Error = E> + UnwrapDek<Error = E> + Send + Sync,
    E: KsmErrorClass + Send + Sync + 'static,
{
    type Error = E;

    async fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        <T as WrapDek>::wrap_dek(self, key, dek, binding).await
    }

    async fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        <T as UnwrapDek>::unwrap_dek(self, key, wrapped, binding).await
    }
}

#[derive(Clone)]
pub struct KsmTokenSetEnvelope<S, K> {
    key_series: S,
    ksm: K,
}

impl<H, D>
    KsmTokenSetEnvelope<
        CustodyTokenSetKeySeries<DefaultKeyStore, KvProjection, RepositoryRegistrationReader<RegistrationStore>>,
        CustodyKeyManagement<H, D>,
    >
where
    H: Clone,
    D: OpenBaoTokenSource + Clone,
{
    /// Uses the same authoritative key history and live admission for envelope
    /// selection and data-plane wrapping.
    pub fn from_custody<V>(custody: &KeyCustodyAssembly<H, V, D>) -> Self
    where
        V: OpenBaoTokenSource + Clone,
    {
        let key_series = CustodyTokenSetKeySeries::from_custody(&custody.stores().default_keys, custody.admission());
        Self::new(key_series, custody.key_management().clone())
    }
}

impl<S, K> KsmTokenSetEnvelope<S, K> {
    pub fn new(key_series: S, ksm: K) -> Self {
        Self { key_series, ksm }
    }
}

impl<S, K> TokenSetSealer for KsmTokenSetEnvelope<S, K>
where
    S: TokenSetKeySeriesSource,
    K: TokenSetKsm,
{
    async fn seal(
        &self,
        plaintext: &TokenSetPlaintext,
        binding: &TokenSetSealBinding,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Vec<u8>, TokenSetSealError> {
        if plaintext.bundle_generation != binding.bundle_generation {
            return Err(TokenSetSealError::Internal);
        }
        self.prepare_refresh_seal(binding, correlation_id)
            .await?
            .seal(plaintext)
    }
}

/// A single-use prepared envelope with the data key held in zeroizing memory.
pub struct KsmPreparedTokenSetSeal {
    deadline: Instant,
    bundle_generation: u64,
    series: TokenSetSeries,
    generation: NonZeroU32,
    wraps: Vec<TokenSetWrap>,
    aad: Vec<u8>,
    data_key: Zeroizing<[u8; KEY_LEN]>,
}

impl PreparedTokenSetSeal for KsmPreparedTokenSetSeal {
    fn deadline(&self) -> Instant {
        self.deadline
    }

    fn seal(self, plaintext: &TokenSetPlaintext) -> Result<Vec<u8>, TokenSetSealError> {
        if Instant::now() >= self.deadline {
            return Err(TokenSetSealError::Unavailable);
        }
        if plaintext.bundle_generation != self.bundle_generation {
            return Err(TokenSetSealError::Internal);
        }
        let plaintext_json = encode_plaintext(plaintext).map_err(|_| TokenSetSealError::Internal)?;
        let (nonce, ciphertext) =
            seal_aead(&self.data_key, &self.aad, &plaintext_json).map_err(|_| TokenSetSealError::Internal)?;
        if Instant::now() >= self.deadline {
            return Err(TokenSetSealError::Unavailable);
        }
        Ok(TokenSetEnvelope {
            series_id: self.series.to_string(),
            generation: self.generation.get(),
            wraps: self.wraps,
            nonce,
            ciphertext,
        }
        .encode())
    }
}

impl<S, K> RefreshTokenSetSealer for KsmTokenSetEnvelope<S, K>
where
    S: TokenSetKeySeriesSource,
    K: TokenSetKsm,
{
    type Prepared = KsmPreparedTokenSetSeal;

    async fn prepare_refresh_seal(
        &self,
        binding: &TokenSetSealBinding,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Self::Prepared, TokenSetSealError> {
        let deadline = Instant::now() + SEALING_LEASE_LIFETIME;
        validate_binding(binding).map_err(|_| TokenSetSealError::Internal)?;
        let series = TokenSetSeries::for_tenant(&binding.tenant_id).map_err(map_seal_selection)?;
        let selected = self
            .key_series
            .select(binding, None, correlation_id)
            .await
            .map_err(map_seal_selection)?;
        if selected.series() != &series {
            return Err(TokenSetSealError::Internal);
        }
        let ksm_binding =
            sealing_binding(binding, &series, selected.generation()).map_err(|_| TokenSetSealError::Internal)?;
        let mut wraps = Vec::with_capacity(selected.wrapping_keys().count());
        let mut shares = Zeroizing::new(Vec::with_capacity(wraps.capacity() * KEY_LEN));
        for key_ref in selected.wrapping_keys() {
            let share = random_share().map_err(|_| TokenSetSealError::Internal)?;
            shares.extend_from_slice(share.as_ref());
            let wrapped = self
                .ksm
                .wrap_dek(key_ref, Dek::from_bytes(share), &ksm_binding)
                .await
                .map_err(|error| map_seal_ksm(error.category()))?;
            wraps.push(TokenSetWrap {
                kek_ref: key_ref.as_str().to_owned(),
                wrapped_dek: wrapped.adapter_payload().to_vec(),
            });
        }
        let data_key =
            derive_data_key(&shares, &series, selected.generation()).map_err(|_| TokenSetSealError::Internal)?;
        let aad = token_set_aad(binding).map_err(|_| TokenSetSealError::Internal)?;
        if Instant::now() >= deadline {
            return Err(TokenSetSealError::Unavailable);
        }
        // A pause can land while the provider wraps are in flight. The lease
        // must not carry material that is no longer admissible.
        self.key_series
            .recheck(&selected, &binding.tenant_id, KeyUsage::Wrap, correlation_id)
            .await
            .map_err(map_seal_selection)?;
        Ok(KsmPreparedTokenSetSeal {
            deadline,
            bundle_generation: binding.bundle_generation,
            series,
            generation: selected.generation(),
            wraps,
            aad,
            data_key,
        })
    }
}

impl<S, K> TokenSetOpener for KsmTokenSetEnvelope<S, K>
where
    S: TokenSetKeySeriesSource,
    K: TokenSetKsm,
{
    async fn open(
        &self,
        sealed: &[u8],
        binding: &TokenSetSealBinding,
        correlation_id: &AuditCorrelationId,
    ) -> Result<OpenedTokenSet, TokenSetOpenError> {
        validate_binding(binding).map_err(|_| TokenSetOpenError::Integrity)?;
        let envelope = TokenSetEnvelope::decode(sealed).map_err(map_envelope_error)?;
        let expected_series =
            TokenSetSeries::for_tenant(&binding.tenant_id).map_err(|_| TokenSetOpenError::Integrity)?;
        if envelope.series_id != expected_series.as_str() {
            return Err(TokenSetOpenError::Integrity);
        }
        let generation = NonZeroU32::new(envelope.generation).ok_or(TokenSetOpenError::Malformed)?;
        let stored_keys = envelope
            .wraps
            .iter()
            .map(|wrap| KeyRef::new(wrap.kek_ref.clone()).map_err(|_| TokenSetOpenError::Malformed))
            .collect::<Result<Vec<_>, _>>()?;
        let selected = self
            .key_series
            .select_stored(binding, generation, &stored_keys, correlation_id)
            .await
            .map_err(map_open_selection)?;
        if selected.series() != &expected_series
            || selected.generation() != generation
            || selected
                .wrapping_keys()
                .map(KeyRef::as_str)
                .ne(envelope.wraps.iter().map(|wrap| wrap.kek_ref.as_str()))
        {
            return Err(TokenSetOpenError::Integrity);
        }
        let ksm_binding =
            sealing_binding(binding, &expected_series, generation).map_err(|_| TokenSetOpenError::Integrity)?;
        let mut shares = Zeroizing::new(Vec::with_capacity(envelope.wraps.len() * KEY_LEN));
        for (key_ref, wrap) in selected.wrapping_keys().zip(envelope.wraps) {
            let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, wrap.wrapped_dek)
                .map_err(|_| TokenSetOpenError::Malformed)?;
            let share = self
                .ksm
                .unwrap_dek(key_ref, &wrapped, &ksm_binding)
                .await
                .map_err(|error| map_open_ksm(error.category()))?;
            shares.extend_from_slice(share.expose());
        }
        self.key_series
            .recheck(&selected, &binding.tenant_id, KeyUsage::Unwrap, correlation_id)
            .await
            .map_err(map_open_selection)?;
        let data_key =
            derive_data_key(&shares, &expected_series, generation).map_err(|_| TokenSetOpenError::Integrity)?;
        let aad = token_set_aad(binding).map_err(|_| TokenSetOpenError::Integrity)?;
        let plaintext_json = open_aead(&data_key, &aad, &envelope.nonce, &envelope.ciphertext)
            .map_err(|_| TokenSetOpenError::Integrity)?;
        decode_plaintext(&plaintext_json, binding).map_err(map_plaintext_error)
    }
}

fn map_envelope_error(error: EnvelopeError) -> TokenSetOpenError {
    match error {
        EnvelopeError::Empty | EnvelopeError::Version | EnvelopeError::Wire => TokenSetOpenError::Malformed,
        EnvelopeError::Invalid => TokenSetOpenError::Integrity,
    }
}

fn map_plaintext_error(error: PlaintextError) -> TokenSetOpenError {
    match error {
        PlaintextError::Malformed => TokenSetOpenError::Malformed,
        PlaintextError::Integrity => TokenSetOpenError::Integrity,
    }
}

fn map_seal_selection(error: TokenSetKeySelectionError) -> TokenSetSealError {
    match error {
        TokenSetKeySelectionError::Unavailable => TokenSetSealError::Unavailable,
        TokenSetKeySelectionError::Denied => TokenSetSealError::KeyDenied,
        TokenSetKeySelectionError::UnknownGeneration | TokenSetKeySelectionError::Invalid => {
            TokenSetSealError::Internal
        }
    }
}

fn map_open_selection(error: TokenSetKeySelectionError) -> TokenSetOpenError {
    match error {
        TokenSetKeySelectionError::Unavailable => TokenSetOpenError::Unavailable,
        TokenSetKeySelectionError::Denied => TokenSetOpenError::KeyDenied,
        TokenSetKeySelectionError::UnknownGeneration | TokenSetKeySelectionError::Invalid => {
            TokenSetOpenError::Integrity
        }
    }
}

fn map_seal_ksm(category: KsmErrorCategory) -> TokenSetSealError {
    match category {
        KsmErrorCategory::Denied => TokenSetSealError::KeyDenied,
        KsmErrorCategory::Unavailable => TokenSetSealError::Unavailable,
        KsmErrorCategory::Integrity | KsmErrorCategory::Internal => TokenSetSealError::Internal,
    }
}

fn map_open_ksm(category: KsmErrorCategory) -> TokenSetOpenError {
    match category {
        KsmErrorCategory::Denied => TokenSetOpenError::KeyDenied,
        KsmErrorCategory::Unavailable => TokenSetOpenError::Unavailable,
        KsmErrorCategory::Integrity | KsmErrorCategory::Internal => TokenSetOpenError::Integrity,
    }
}

fn validate_binding(binding: &TokenSetSealBinding) -> Result<(), ()> {
    if binding.tenant_id.value.is_empty()
        || binding.tenant_id.value.contains('.')
        || binding.secret_ref.id.len() != 43
        || !binding
            .secret_ref
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        || binding.purpose == CredentialPurpose::Unspecified
        || binding.bundle_generation == 0
    {
        return Err(());
    }
    Ok(())
}

fn token_set_aad(binding: &TokenSetSealBinding) -> Result<Vec<u8>, ()> {
    // lp(label) || lp(tenant) || lp("token-sets") || lp(secret_ref)
    //     || lp(purpose) || u64_be(bundle_generation)
    //
    // `purpose` is the stable lowercase name `live` or `staged`. The
    // generation is fixed-width, so it needs no length prefix.
    let mut aad = LengthPrefixed::default();
    aad.push(b"trogon/sealing/token-set/v1")?
        .push(binding.tenant_id.value.as_bytes())?
        .push(TOKEN_SET_STORE.as_bytes())?
        .push(binding.secret_ref.id.as_bytes())?
        .push(purpose_name(binding.purpose)?.as_bytes())?
        .push_raw(&binding.bundle_generation.to_be_bytes());
    Ok(aad.into_bytes())
}

fn purpose_name(purpose: CredentialPurpose) -> Result<&'static str, ()> {
    match purpose {
        CredentialPurpose::Live => Ok("live"),
        CredentialPurpose::Staged => Ok("staged"),
        _ => Err(()),
    }
}

fn sealing_binding(
    binding: &TokenSetSealBinding,
    series: &TokenSetSeries,
    generation: NonZeroU32,
) -> Result<AuthenticatedBinding, ()> {
    let tenant = TenantId::new(binding.tenant_id.value.clone()).map_err(|_| ())?;
    let resource_type = ResourceTypeId::new(SEALING_RESOURCE_TYPE).map_err(|_| ())?;
    let resource = ResourceId::new(format!("{series}/{generation}")).map_err(|_| ())?;
    let purpose = KeyPurpose::new(SEALING_PURPOSE).map_err(|_| ())?;
    let version = BindingVersion::new(1).map_err(|_| ())?;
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

fn derive_data_key(
    shares: &[u8],
    series: &TokenSetSeries,
    generation: NonZeroU32,
) -> Result<Zeroizing<[u8; KEY_LEN]>, ()> {
    let mut info = LengthPrefixed::default();
    info.push(DEK_LABEL.as_bytes())?
        .push_raw(&SealingAlgorithm::Aes256GcmHkdfSha256.number().to_be_bytes())
        .push(series.as_str().as_bytes())?
        .push_raw(&generation.get().to_be_bytes());
    let info = info.into_bytes();
    let prk = Salt::new(HKDF_SHA256, &[]).extract(shares);
    let mut data_key = Zeroizing::new([0u8; KEY_LEN]);
    prk.expand(&[info.as_slice()], OutputLen)
        .and_then(|okm| okm.fill(data_key.as_mut()))
        .map_err(|_| ())?;
    Ok(data_key)
}

fn random_share() -> Result<Zeroizing<[u8; KEY_LEN]>, ()> {
    let mut share = Zeroizing::new([0u8; KEY_LEN]);
    SystemRandom::new().fill(&mut share[..]).map_err(|_| ())?;
    Ok(share)
}

fn seal_aead(data_key: &Zeroizing<[u8; KEY_LEN]>, aad: &[u8], plaintext: &[u8]) -> Result<([u8; 12], Vec<u8>), ()> {
    let key = RandomizedNonceKey::new(&AES_256_GCM, &data_key[..]).map_err(|_| ())?;
    let mut in_out = ZeroizingVec(Zeroizing::new(plaintext.to_vec()));
    let nonce = key
        .seal_in_place_append_tag(Aad::from(aad), &mut in_out)
        .map_err(|_| ())?;
    let nonce: [u8; 12] = *nonce.as_ref();
    Ok((nonce, in_out.0.to_vec()))
}

fn open_aead(
    data_key: &Zeroizing<[u8; KEY_LEN]>,
    aad: &[u8],
    nonce: &[u8; 12],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, ()> {
    let key = RandomizedNonceKey::new(&AES_256_GCM, &data_key[..]).map_err(|_| ())?;
    let mut in_out = Zeroizing::new(ciphertext.to_vec());
    let plaintext_len = key
        .open_in_place(Nonce::from(nonce), Aad::from(aad), &mut in_out[..])
        .map_err(|_| ())?
        .len();
    in_out.truncate(plaintext_len);
    Ok(in_out)
}

struct ZeroizingVec(Zeroizing<Vec<u8>>);

impl AsMut<[u8]> for ZeroizingVec {
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_mut_slice()
    }
}

impl<'a> Extend<&'a u8> for ZeroizingVec {
    fn extend<T: IntoIterator<Item = &'a u8>>(&mut self, iter: T) {
        self.0.extend(iter.into_iter().copied());
    }
}

#[derive(Default)]
struct LengthPrefixed(Vec<u8>);

impl LengthPrefixed {
    fn push(&mut self, value: &[u8]) -> Result<&mut Self, ()> {
        let len = u32::try_from(value.len()).map_err(|_| ())?;
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(value);
        Ok(self)
    }

    fn push_raw(&mut self, value: &[u8]) -> &mut Self {
        self.0.extend_from_slice(value);
        self
    }

    #[cfg(test)]
    fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ksm_errors_keep_denial_distinct_from_unavailability() {
        assert_eq!(
            KsmErrorClass::category(&KeyOperationError::ProviderUnavailable),
            KsmErrorCategory::Unavailable
        );
        assert_eq!(
            KsmErrorClass::category(&KeyOperationError::KeyUseDenied(
                trogon_key_management::KeyUseDenialReason::ProviderDenied
            )),
            KsmErrorCategory::Denied
        );
        assert_eq!(
            KsmErrorClass::category(&KeyOperationError::IntegrityFailure),
            KsmErrorCategory::Integrity
        );
    }

    #[test]
    fn aad_binds_tenant_store_secret_purpose_and_generation() {
        let binding = TokenSetSealBinding {
            tenant_id: trogonai_proto::hierarchy::v1alpha1::NodeId {
                value: "tenant-node".to_owned(),
            },
            secret_ref: trogonai_proto::secrets::v1alpha1::SecretRef { id: "a".repeat(43) },
            purpose: CredentialPurpose::Live,
            bundle_generation: 7,
        };
        let aad = token_set_aad(&binding).expect("aad");
        let mut expected = LengthPrefixed::default();
        expected
            .push(b"trogon/sealing/token-set/v1")
            .unwrap()
            .push(b"tenant-node")
            .unwrap()
            .push(TOKEN_SET_STORE.as_bytes())
            .unwrap()
            .push(binding.secret_ref.id.as_bytes())
            .unwrap()
            .push(b"live")
            .unwrap()
            .push_raw(&7u64.to_be_bytes());
        assert_eq!(aad, expected.as_bytes());
    }
}
