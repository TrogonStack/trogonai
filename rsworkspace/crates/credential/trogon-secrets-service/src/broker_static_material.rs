//! Custody material for reviewed static Connector credentials.
//!
//! The only durable static layout proved by the current contracts is the
//! single-value API-key/PAT form: the secret store plaintext is the exact
//! non-empty UTF-8 key, with no JSON, base64 or protobuf wrapper.
//!
//! Basic has a typed submission and reply shape, but no durable `SecretStore`
//! encoding is pinned by ADR 0083, ADR 0095 or the credential contracts. This
//! module recognizes a reviewed Basic profile and refuses it before the store
//! read instead of inventing a Basic bundle layout. Enabling
//! `STATIC_CREDENTIAL_KIND_BASIC` first needs a reviewed decision that pins:
//!
//! * the username/password plaintext encoding, including whether the two
//!   fields are length-prefixed, protobuf-encoded, or otherwise delimited;
//! * the `SecretStore` representation and the exact `SecretRef`/version
//!   semantics for one Basic pair;
//! * field validation, including charset, empty-password, and the 4096-byte
//!   reply bounds;
//! * replacement semantics: one atomic pair replacement, the binding
//!   generation change, and the lifecycle of the superseded value.
//!
//! Until that decision exists, Basic stays fail-closed at
//! [`StaticMaterialError::BasicStorageNotPinned`].
//!
//! Selection is authoritative. The adapter receives the exact admitted
//! Connection, role and static method, then resolves the current stored
//! `CredentialBinding` and `SecretRef`. It never derives a binding index, a
//! store reference or a secret reference from caller input, and it never
//! falls back to the legacy public release path.

use AcquisitionFailureReason as Reason;
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use trogon_credential_domain::{AuditCorrelationId, CredentialRef};
use trogon_secret_store::{SecretMaterial, SecretStoreCorrelatedGet, SecretStoreError};
use trogon_std::time::EpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, ConnectionRef, CredentialBinding, CredentialRoleName, access_expiry::Evidence,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionFailureReason, CredentialReply, StaticCredentialKind, acquisition_method,
    acquisition_purpose, credential_reply,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialKind, CredentialLifecycle};
use zeroize::{Zeroize, Zeroizing};

use crate::broker::ports::{
    CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest,
};
use crate::broker_material::{
    BindingError, RecipientError, RecipientKeySource, ReplySealer, ValidityPolicy, verify_recipient,
};

mod binding;
mod dispatch;

pub use crate::broker_material::NkeysReplySealer;
pub use binding::{
    AuthoritativeStaticBindings, ConnectionHistoryStaticConnections, CredentialHistoryStaticState, StaticConnection,
    StaticConnectionError, StaticConnectionSource, StaticCredentialState, StaticCredentialStateSource,
    StaticStoreRefSource,
};
pub use dispatch::{BrokerStaticMaterial, StaticDispatchError};

/// The exact admitted static identity used to select stored material.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedStaticCredential {
    pub tenant_id: NodeId,
    pub connection_ref: ConnectionRef,
    pub role: CredentialRoleName,
    pub kind: StaticCredentialKind,
    pub binding_generation: u64,
    pub authorization_generation: u64,
}

/// The authoritative stored binding and current version for one static use.
///
/// `connection_ref` and `binding` come from the current Connection state.
/// `secret_ref` is the binding's opaque reference, `store_ref` is the current
/// version selected by `secrets/credentials`, and `kind`/`lifecycle` come from
/// that credential's folded state. None of these fields is caller supplied.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectedStaticCredential {
    pub connection_ref: ConnectionRef,
    pub secret_ref: SecretRef,
    pub store_ref: CredentialRef,
    pub binding: CredentialBinding,
    pub kind: CredentialKind,
    pub lifecycle: CredentialLifecycle,
}

/// Resolves the current stored binding for an admitted static credential.
///
/// Implementations must read the authoritative Connection and credential
/// state. They must not maintain a role-to-secret index or derive a store
/// reference from the opaque `SecretRef`.
pub trait StaticCredentialBindingSource: Send + Sync {
    fn select(
        &self,
        admitted: &AdmittedStaticCredential,
    ) -> impl Future<Output = Result<SelectedStaticCredential, BindingError>> + Send;
}

/// Why static custody could not produce material.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticMaterialError {
    #[error("the credential binding is not available")]
    BindingUnavailable,
    #[error("the static credential use is denied")]
    Denied,
    #[error("the tenant key refused this use")]
    KeyDenied,
    #[error("the static credential material is unavailable")]
    Unavailable,
    #[error("the credential is unusable until the user reconnects")]
    ReconnectRequired,
    #[error("the credential generation is stale")]
    StaleGeneration,
    #[error("the recipient is not the registered recipient")]
    RecipientMismatch,
    #[error("the stored credential material is malformed")]
    MalformedMaterial,
    #[error("the static credential kind is not supported")]
    UnsupportedStaticKind,
    #[error("the Basic credential storage layout is not pinned")]
    BasicStorageNotPinned,
    #[error("the custody material integration failed")]
    Internal,
}

impl From<BindingError> for StaticMaterialError {
    fn from(error: BindingError) -> Self {
        match error {
            BindingError::Denied => Self::Denied,
            BindingError::Unavailable => Self::Unavailable,
            BindingError::Stale => Self::StaleGeneration,
        }
    }
}

impl From<SecretStoreError> for StaticMaterialError {
    fn from(error: SecretStoreError) -> Self {
        match error {
            SecretStoreError::Missing { .. }
            | SecretStoreError::Unreadable { .. }
            | SecretStoreError::StaticVersionMismatch
            | SecretStoreError::StaticVersionRetired => Self::Denied,
            SecretStoreError::BackendUnavailable { .. } => Self::Unavailable,
            SecretStoreError::Unwritable { .. } | SecretStoreError::InvalidGenerated { .. } => Self::Internal,
        }
    }
}

impl From<RecipientError> for StaticMaterialError {
    fn from(error: RecipientError) -> Self {
        match error {
            RecipientError::NotFound => Self::RecipientMismatch,
            RecipientError::Unavailable => Self::Unavailable,
        }
    }
}

/// Read-only static material for a reviewed API-key/PAT profile.
pub struct StoredStaticCredentialMaterial<B, S, K, R, P, C> {
    bindings: B,
    store: S,
    key_policy: K,
    recipients: R,
    sealer: P,
    clock: C,
    validity: ValidityPolicy,
}

impl<B, S, K, R, P, C> StoredStaticCredentialMaterial<B, S, K, R, P, C> {
    pub fn new(
        bindings: B,
        store: S,
        key_policy: K,
        recipients: R,
        sealer: P,
        clock: C,
        validity: ValidityPolicy,
    ) -> Self {
        Self {
            bindings,
            store,
            key_policy,
            recipients,
            sealer,
            clock,
            validity,
        }
    }
}

/// Production static material adapter using the service xkey reply sealer.
pub type NkeysStaticCredentialMaterial<B, S, K, R, C> = StoredStaticCredentialMaterial<B, S, K, R, NkeysReplySealer, C>;

impl<B, S, K, R, P, C> CustodyMaterial for StoredStaticCredentialMaterial<B, S, K, R, P, C>
where
    B: StaticCredentialBindingSource,
    S: SecretStoreCorrelatedGet<Error = SecretStoreError>,
    K: KeyPolicy,
    R: RecipientKeySource,
    P: ReplySealer,
    C: EpochClock,
{
    type Error = StaticMaterialError;

    fn refusal(&self, error: &Self::Error) -> Option<AcquisitionFailureReason> {
        Some(match error {
            StaticMaterialError::Denied
            | StaticMaterialError::StaleGeneration
            | StaticMaterialError::RecipientMismatch => Reason::Denied,
            StaticMaterialError::BindingUnavailable | StaticMaterialError::Unavailable => Reason::CustodyUnavailable,
            StaticMaterialError::KeyDenied => Reason::KeyDenied,
            StaticMaterialError::ReconnectRequired => Reason::ReconnectRequired,
            StaticMaterialError::MalformedMaterial => Reason::IntegrityFailure,
            StaticMaterialError::UnsupportedStaticKind | StaticMaterialError::BasicStorageNotPinned => {
                Reason::UnsupportedProfile
            }
            StaticMaterialError::Internal => Reason::Internal,
        })
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        let admitted = admitted_static(&request)?;
        let key_request = key_policy_request(&request)?;

        recheck(&self.key_policy, &key_request).await?;
        let selected = self.bindings.select(&admitted).await?;
        validate_selected(&admitted, &selected)?;
        recheck(&self.key_policy, &key_request).await?;

        if admitted.kind == StaticCredentialKind::Basic {
            return Err(StaticMaterialError::BasicStorageNotPinned);
        }

        let material = self
            .store
            .get_correlated(&selected.store_ref, &store_correlation(&request)?)
            .await?;
        recheck(&self.key_policy, &key_request).await?;

        let api_key = match material {
            SecretMaterial::Plaintext(value) => static_api_key(&value)?,
            SecretMaterial::Verifier(_) => return Err(StaticMaterialError::Denied),
        };

        let current = self.bindings.select(&admitted).await?;
        validate_selected(&admitted, &current)?;
        if current.connection_ref != selected.connection_ref
            || current.secret_ref != selected.secret_ref
            || current.store_ref != selected.store_ref
            || current.binding != selected.binding
            || current.kind != selected.kind
        {
            return Err(StaticMaterialError::StaleGeneration);
        }
        recheck(&self.key_policy, &key_request).await?;

        let recipient = request
            .acceptance
            .recipient
            .as_option()
            .ok_or(StaticMaterialError::RecipientMismatch)?;
        let acquisition = request
            .operation
            .acquisition_ref
            .as_option()
            .ok_or(StaticMaterialError::Denied)?;
        let registered = self.recipients.resolve_recipient(acquisition, recipient).await?;
        let recipient = verify_recipient(recipient, registered).map_err(|_| StaticMaterialError::RecipientMismatch)?;
        recheck(&self.key_policy, &key_request).await?;

        if self.validity.max_local.is_zero() {
            return Err(StaticMaterialError::Internal);
        }
        let valid_until = self
            .clock
            .system_time()
            .checked_add(self.validity.max_local)
            .ok_or(StaticMaterialError::Internal)?;
        let metadata = AcquiredAccessMetadata {
            credential_generation: request.credential_generation,
            provider_expiry: MessageField::some(AccessExpiry {
                evidence: Some(Evidence::Unknown(Box::default())),
            }),
            valid_until: MessageField::some(timestamp(valid_until)?),
        };
        let mut reply = CredentialReply {
            acquisition_ref: request.operation.acquisition_ref.clone(),
            request_digest: request.acceptance.request_digest.clone(),
            access_metadata: MessageField::some(metadata.clone()),
            credential: Some(credential_reply::Credential::ApiKey(api_key.to_vec())),
        };
        let encoded = Zeroizing::new(reply.encode_to_vec());
        if let Some(credential_reply::Credential::ApiKey(bytes)) = reply.credential.as_mut() {
            bytes.zeroize();
        }
        let sealed_reply = self
            .sealer
            .seal_reply(&encoded, &recipient)
            .map_err(|_| StaticMaterialError::Internal)?;
        Ok(CustodyMaterialOutcome {
            access_metadata: metadata,
            sealed_reply,
        })
    }
}

fn admitted_static(request: &CustodyMaterialRequest) -> Result<AdmittedStaticCredential, StaticMaterialError> {
    let operation = &request.operation;
    let acquisition_ref = operation
        .acquisition_ref
        .as_option()
        .ok_or(StaticMaterialError::Denied)?;
    let tenant_id = acquisition_ref
        .tenant_id
        .as_option()
        .cloned()
        .ok_or(StaticMaterialError::Denied)?;
    if tenant_id.value.is_empty() {
        return Err(StaticMaterialError::Denied);
    }
    if operation.credential_operation_id.as_option().is_none()
        || request.credential_generation == 0
        || request.acceptance.connection_ref.as_option().is_none()
        || request.acceptance.credential_role.as_option().is_none()
        || request.acceptance.recipient.as_option().is_none()
        || request.acceptance.request_digest.as_option().is_none()
        || request.acceptance.purpose.as_option().is_none()
        || request.acceptance.authorization_generation == 0
        || request.acceptance.correlation_id.as_option() != Some(&request.correlation_id)
    {
        return Err(StaticMaterialError::Denied);
    }
    let method = request
        .acceptance
        .method
        .as_option()
        .ok_or(StaticMaterialError::Denied)?;
    let static_method = match method.method.as_ref() {
        Some(acquisition_method::Method::StaticCredential(method)) => method.as_ref(),
        _ => return Err(StaticMaterialError::Denied),
    };
    let kind = static_method
        .kind
        .as_known()
        .ok_or(StaticMaterialError::UnsupportedStaticKind)?;
    if kind == StaticCredentialKind::Unspecified || static_method.binding_generation == 0 {
        return Err(StaticMaterialError::Denied);
    }
    if static_method.binding_generation != request.credential_generation {
        return Err(StaticMaterialError::StaleGeneration);
    }
    if let Some(acquisition_purpose::Purpose::Replacement(replacement)) = request
        .acceptance
        .purpose
        .as_option()
        .and_then(|purpose| purpose.purpose.as_ref())
        && request.credential_generation <= replacement.rejected_credential_generation
    {
        return Err(StaticMaterialError::StaleGeneration);
    }
    Ok(AdmittedStaticCredential {
        tenant_id,
        connection_ref: request
            .acceptance
            .connection_ref
            .as_option()
            .cloned()
            .ok_or(StaticMaterialError::Denied)?,
        role: request
            .acceptance
            .credential_role
            .as_option()
            .cloned()
            .ok_or(StaticMaterialError::Denied)?,
        kind,
        binding_generation: static_method.binding_generation,
        authorization_generation: request.acceptance.authorization_generation,
    })
}

fn validate_selected(
    admitted: &AdmittedStaticCredential,
    selected: &SelectedStaticCredential,
) -> Result<(), StaticMaterialError> {
    let expected_kind = match admitted.kind {
        StaticCredentialKind::ApiKey => CredentialKind::ConnectorApiKey,
        StaticCredentialKind::Basic => CredentialKind::ConnectorBasic,
        _ => return Err(StaticMaterialError::UnsupportedStaticKind),
    };
    if selected.connection_ref != admitted.connection_ref
        || selected.binding.role.as_option() != Some(&admitted.role)
        || selected.binding.secret_ref.as_option() != Some(&selected.secret_ref)
        || !valid_secret_ref(&selected.secret_ref)
        || selected.store_ref.version().get() == 0
        || selected.kind != expected_kind
    {
        return Err(StaticMaterialError::Denied);
    }
    if selected.lifecycle == CredentialLifecycle::Unusable {
        return Err(StaticMaterialError::ReconnectRequired);
    }
    if selected.lifecycle != CredentialLifecycle::Active {
        return Err(StaticMaterialError::Denied);
    }
    if selected.binding.binding_generation != admitted.binding_generation {
        return Err(StaticMaterialError::StaleGeneration);
    }
    Ok(())
}

pub(super) fn valid_secret_ref(secret_ref: &SecretRef) -> bool {
    secret_ref.id.len() == 43
        && secret_ref
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn static_api_key(value: &trogon_std::SecretString) -> Result<Zeroizing<Vec<u8>>, StaticMaterialError> {
    let bytes = value.as_str().as_bytes();
    if bytes.is_empty() || bytes.len() > 65_536 {
        return Err(StaticMaterialError::MalformedMaterial);
    }
    Ok(Zeroizing::new(bytes.to_vec()))
}

fn store_correlation(request: &CustodyMaterialRequest) -> Result<AuditCorrelationId, StaticMaterialError> {
    AuditCorrelationId::new(&request.correlation_id.value).map_err(|_| StaticMaterialError::Denied)
}

fn key_policy_request(request: &CustodyMaterialRequest) -> Result<KeyPolicyRequest, StaticMaterialError> {
    let acquisition_ref = request
        .operation
        .acquisition_ref
        .as_option()
        .cloned()
        .ok_or(StaticMaterialError::Denied)?;
    let tenant_id = acquisition_ref
        .tenant_id
        .as_option()
        .cloned()
        .ok_or(StaticMaterialError::Denied)?;
    let credential_operation_id = request
        .operation
        .credential_operation_id
        .as_option()
        .cloned()
        .ok_or(StaticMaterialError::Denied)?;
    Ok(KeyPolicyRequest {
        tenant_id,
        acquisition_ref,
        credential_operation_id,
        credential_generation: request.credential_generation,
        correlation_id: request.correlation_id.clone(),
    })
}

async fn recheck<K: KeyPolicy>(key_policy: &K, request: &KeyPolicyRequest) -> Result<(), StaticMaterialError> {
    match key_policy.recheck(request.clone()).await {
        Ok(KeyPolicyDecision::Eligible) => Ok(()),
        Ok(KeyPolicyDecision::Denied) => Err(StaticMaterialError::KeyDenied),
        Err(_) => Err(StaticMaterialError::Unavailable),
    }
}

fn timestamp(time: SystemTime) -> Result<Timestamp, StaticMaterialError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| StaticMaterialError::Internal)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| StaticMaterialError::Internal)?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| StaticMaterialError::Internal)?,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests;
