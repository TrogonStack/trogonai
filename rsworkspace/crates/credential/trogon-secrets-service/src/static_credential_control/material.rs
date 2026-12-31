use std::fmt;
use std::future::Future;

use trogon_credential_domain::AuditCorrelationId;
use trogon_secret_store::{SecretMaterial as StoredSecretMaterial, SecretStoreCorrelatedGet, SecretStoreError};
use trogon_std::SecretString;
use trogonai_credential_broker_proto::material::v1alpha1::StaticCandidateReservation;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use zeroize::Zeroizing;

use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;

use super::{AdmittedStaticCredential, StaticCandidateMaterialError, UnavailableStaticAuthority};
use crate::broker_static_material::StaticStoreRefSource;
use crate::stage_custody::material_adapter::{CreateOnlyPolicy, CreateOnlySecretError, CreateOnlySecretStore};

/// The transient material opened inside custody.
///
/// The wrapper is intentionally not `Debug`: the generated protobuf types
/// print their byte fields, which would put credential material in logs.
#[derive(Clone, PartialEq, Eq)]
pub enum StaticMaterial {
    ApiKey(Zeroizing<Vec<u8>>),
    Basic {
        username: Zeroizing<Vec<u8>>,
        password: Zeroizing<Vec<u8>>,
    },
}

impl StaticMaterial {
    pub fn api_key(bytes: Vec<u8>) -> Result<Self, StaticMaterialError> {
        if bytes.is_empty() || bytes.len() > 65_536 {
            return Err(StaticMaterialError::Bounds);
        }
        Ok(Self::ApiKey(Zeroizing::new(bytes)))
    }

    pub fn basic(username: Vec<u8>, password: Vec<u8>) -> Result<Self, StaticMaterialError> {
        if username.is_empty() || username.len() > 4096 || password.len() > 4096 {
            return Err(StaticMaterialError::Bounds);
        }
        Ok(Self::Basic {
            username: Zeroizing::new(username),
            password: Zeroizing::new(password),
        })
    }

    pub fn kind(&self) -> StaticCredentialKind {
        match self {
            Self::ApiKey(_) => StaticCredentialKind::ApiKey,
            Self::Basic { .. } => StaticCredentialKind::Basic,
        }
    }
}

impl fmt::Debug for StaticMaterial {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey(_) => formatter.write_str("StaticMaterial::ApiKey([REDACTED])"),
            Self::Basic { .. } => formatter.write_str("StaticMaterial::Basic([REDACTED])"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticMaterialError {
    #[error("the static material is outside its wire bounds")]
    Bounds,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StaticCandidateWrite {
    pub admitted: AdmittedStaticCredential,
    pub version: SecretVersionRef,
    pub correlation_id: AuditCorrelationId,
}

/// Writes the candidate at create-only CAS and reconciles an uncertain or
/// repeated create by reading the exact candidate back.
pub trait StaticCandidateMaterial: Send + Sync {
    fn ensure(
        &self,
        reservation: &StaticCandidateReservation,
        material: &StaticMaterial,
        context: &StaticCandidateWrite,
    ) -> impl Future<Output = Result<SecretVersionRef, StaticCandidateMaterialError>> + Send;
}

impl StaticCandidateMaterial for UnavailableStaticAuthority {
    async fn ensure(
        &self,
        _reservation: &StaticCandidateReservation,
        _material: &StaticMaterial,
        _context: &StaticCandidateWrite,
    ) -> Result<SecretVersionRef, StaticCandidateMaterialError> {
        Err(StaticCandidateMaterialError::Unavailable)
    }
}

/// Real candidate adapter over the existing create-only store, authoritative
/// store-reference resolver and correlated read port.
pub struct StoredStaticCandidateMaterial<S, R, G> {
    create: S,
    store_refs: R,
    get: G,
}

impl<S, R, G> StoredStaticCandidateMaterial<S, R, G> {
    pub fn new(create: S, store_refs: R, get: G) -> Self {
        Self {
            create,
            store_refs,
            get,
        }
    }
}

impl<S, R, G> StaticCandidateMaterial for StoredStaticCandidateMaterial<S, R, G>
where
    S: CreateOnlySecretStore,
    R: StaticStoreRefSource,
    G: SecretStoreCorrelatedGet<Error = SecretStoreError>,
{
    async fn ensure(
        &self,
        reservation: &StaticCandidateReservation,
        material: &StaticMaterial,
        context: &StaticCandidateWrite,
    ) -> Result<SecretVersionRef, StaticCandidateMaterialError> {
        if reservation.candidate.as_option() != context.version.secret.as_option()
            || context.version.version != 1
            || context.admitted.kind != material.kind()
        {
            return Err(StaticCandidateMaterialError::Integrity);
        }
        let value = match material {
            StaticMaterial::ApiKey(bytes) => {
                let text = std::str::from_utf8(bytes).map_err(|_| StaticCandidateMaterialError::Integrity)?;
                SecretString::new(text).map_err(|_| StaticCandidateMaterialError::Integrity)?
            }
            StaticMaterial::Basic { .. } => return Err(StaticCandidateMaterialError::BasicStorageNotPinned),
        };
        let expected = self
            .store_refs
            .resolve(&context.admitted, &context.version)
            .await
            .map_err(|_| StaticCandidateMaterialError::Unavailable)?;
        if expected.version().get() != context.version.version {
            return Err(StaticCandidateMaterialError::Integrity);
        }
        match self
            .create
            .create(&expected, value, CreateOnlyPolicy::Live, &context.correlation_id)
            .await
        {
            Ok(written) if written == expected => Ok(context.version.clone()),
            Ok(_) => Err(StaticCandidateMaterialError::Integrity),
            Err(CreateOnlySecretError::AlreadyExists | CreateOnlySecretError::OutcomeUnknown) => {
                self.reconcile(expected, material, context).await
            }
            Err(CreateOnlySecretError::Unavailable) => Err(StaticCandidateMaterialError::Unavailable),
        }
    }
}

impl<S, R, G> StoredStaticCandidateMaterial<S, R, G>
where
    G: SecretStoreCorrelatedGet<Error = SecretStoreError>,
{
    async fn reconcile(
        &self,
        expected: trogon_credential_domain::CredentialRef,
        material: &StaticMaterial,
        context: &StaticCandidateWrite,
    ) -> Result<SecretVersionRef, StaticCandidateMaterialError> {
        let stored = self
            .get
            .get_correlated(&expected, &context.correlation_id)
            .await
            .map_err(map_store_error)?;
        let matches = match (stored, material) {
            (StoredSecretMaterial::Plaintext(value), StaticMaterial::ApiKey(bytes)) => {
                value.as_str().as_bytes() == bytes.as_slice()
            }
            _ => false,
        };
        if matches {
            Ok(context.version.clone())
        } else {
            Err(StaticCandidateMaterialError::Conflict)
        }
    }
}

fn map_store_error(error: SecretStoreError) -> StaticCandidateMaterialError {
    match error {
        SecretStoreError::Missing { .. } => StaticCandidateMaterialError::Conflict,
        SecretStoreError::Unreadable { .. }
        | SecretStoreError::StaticVersionMismatch
        | SecretStoreError::StaticVersionRetired => StaticCandidateMaterialError::Integrity,
        SecretStoreError::BackendUnavailable { .. } => StaticCandidateMaterialError::Unavailable,
        SecretStoreError::Unwritable { .. } | SecretStoreError::InvalidGenerated { .. } => {
            StaticCandidateMaterialError::Integrity
        }
    }
}
