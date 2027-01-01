use AcquisitionFailureReason as Reason;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use trogon_credential_domain::AuditCorrelationId;
use trogon_secret_store::{SecretMaterial, SecretStoreTokenSetGet};
use trogon_std::time::EpochClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AccessExpiry;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionFailureReason, CredentialReply, acquisition_purpose, credential_reply,
};
use trogonai_secrets_credentials_proto::v1alpha1::CredentialPurpose;
use zeroize::{Zeroize, Zeroizing};

use crate::broker::ports::{
    CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest,
};

use super::rotation::decode_stored_token_set;
use super::{
    BrokerMaterialError, CredentialBindingSource, CredentialLifecycleView, RecipientKeySource, ReplySealer,
    TokenSetOpener, TokenSetValidity, ValidityPolicy,
};

/// Read-only stored OAuth material.
///
/// It never writes, refreshes, or replays. A token set that needs a refresh is
/// a typed `RefreshRequired` refusal; the caller must run the write-ahead
/// refresh workflow before asking again.
pub struct StoredOAuthMaterial<B, S, K, O, R, P, C> {
    bindings: B,
    store: S,
    key_policy: K,
    opener: O,
    recipients: R,
    sealer: P,
    clock: C,
    validity: ValidityPolicy,
}

impl<B, S, K, O, R, P, C> StoredOAuthMaterial<B, S, K, O, R, P, C> {
    #[allow(
        clippy::too_many_arguments,
        reason = "the caller supplies the custody ports and validity policy"
    )]
    pub fn new(
        bindings: B,
        store: S,
        key_policy: K,
        opener: O,
        recipients: R,
        sealer: P,
        clock: C,
        validity: ValidityPolicy,
    ) -> Self {
        Self {
            bindings,
            store,
            key_policy,
            opener,
            recipients,
            sealer,
            clock,
            validity,
        }
    }
}

impl<B, S, K, O, R, P, C> CustodyMaterial for StoredOAuthMaterial<B, S, K, O, R, P, C>
where
    B: CredentialBindingSource,
    S: SecretStoreTokenSetGet,
    K: KeyPolicy,
    O: TokenSetOpener,
    R: RecipientKeySource,
    P: ReplySealer,
    C: EpochClock,
{
    type Error = BrokerMaterialError;

    fn refusal(&self, error: &Self::Error) -> Option<AcquisitionFailureReason> {
        broker_refusal(error)
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        validate_request(&request)?;
        let selected = self.bindings.select(&request).await?;
        validate_selected(&request, &selected)?;
        if replacement_is_stale(&request)? {
            return Err(BrokerMaterialError::RefreshRequired);
        }

        let key_request = key_policy_request(&request)?;
        recheck(&self.key_policy, &key_request).await?;

        let material = self
            .store
            .get_token_set(&selected.store_ref, &store_correlation(&request)?)
            .await?;
        let sealed = match material {
            SecretMaterial::Plaintext(value) => value,
            SecretMaterial::Verifier(_) => return Err(BrokerMaterialError::Denied),
        };

        // The grant, key and binding can change while the store read is in
        // flight. Recheck before opening, then again before using the result.
        recheck(&self.key_policy, &key_request).await?;
        let opened = self
            .opener
            .open(
                &decode_stored_token_set(&sealed)?,
                &selected.seal_binding,
                &request.correlation_id,
            )
            .await
            .map_err(map_open_error)?;
        recheck(&self.key_policy, &key_request).await?;

        if opened.bundle_generation != request.credential_generation {
            return Err(BrokerMaterialError::IntegrityFailure);
        }

        // Re-resolve the authoritative binding after every material await.
        // A changed secret, binding generation or bundle generation is a
        // stale read, never permission to release the old value.
        let current = self.bindings.select(&request).await?;
        validate_selected(&request, &current)?;
        if current.secret_ref != selected.secret_ref
            || current.binding.binding_generation != selected.binding.binding_generation
            || current.bundle_generation != selected.bundle_generation
            || current.store_ref != selected.store_ref
        {
            return Err(BrokerMaterialError::StaleGeneration);
        }

        let now = self.clock.system_time();
        let valid_until = match TokenSetValidity::until(&opened.access_expiry, now, self.validity) {
            Err(BrokerMaterialError::RefreshRequired)
                if opened.refresh_token.is_none()
                    || opened
                        .refresh_token_expires_at
                        .is_some_and(|expires_at| expires_at <= now) =>
            {
                return Err(BrokerMaterialError::ReconnectRequired);
            }
            validity => validity?,
        };
        seal_access_outcome(
            &self.recipients,
            &self.sealer,
            &self.key_policy,
            &key_request,
            &request,
            credential_reply::Credential::AccessCredential(opened.access_token.as_str().as_bytes().to_vec()),
            opened.access_expiry.clone(),
            valid_until,
            request.credential_generation,
        )
        .await
    }
}

/// Seals one provider-issued access credential to the registered recipient.
///
/// The recipient lookup is an await, so key policy is checked again
/// immediately before the only operation that emits material. The plaintext
/// reply is encoded into zeroizing memory and its credential bytes are cleared
/// before the sealed reply is returned.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn seal_access_outcome<R, P, K>(
    recipients: &R,
    sealer: &P,
    key_policy: &K,
    key_request: &KeyPolicyRequest,
    request: &CustodyMaterialRequest,
    credential: credential_reply::Credential,
    provider_expiry: AccessExpiry,
    valid_until: SystemTime,
    credential_generation: u64,
) -> Result<CustodyMaterialOutcome, BrokerMaterialError>
where
    R: RecipientKeySource,
    P: ReplySealer,
    K: KeyPolicy,
{
    let recipient = request
        .acceptance
        .recipient
        .as_option()
        .ok_or(BrokerMaterialError::RecipientMismatch)?;
    let acquisition = request
        .operation
        .acquisition_ref
        .as_option()
        .ok_or(BrokerMaterialError::Denied)?;
    let registered = recipients.resolve_recipient(acquisition, recipient).await?;
    let recipient = super::verify_recipient(recipient, registered)?;
    recheck(key_policy, key_request).await?;

    let metadata = AcquiredAccessMetadata {
        credential_generation,
        provider_expiry: MessageField::some(provider_expiry),
        valid_until: MessageField::some(timestamp(valid_until)?),
    };
    let mut reply = CredentialReply {
        acquisition_ref: request.operation.acquisition_ref.clone(),
        request_digest: request.acceptance.request_digest.clone(),
        access_metadata: MessageField::some(metadata.clone()),
        credential: Some(credential),
    };
    let encoded = Zeroizing::new(reply.encode_to_vec());
    match reply.credential.as_mut() {
        Some(credential_reply::Credential::AccessCredential(bytes))
        | Some(credential_reply::Credential::ApiKey(bytes)) => bytes.zeroize(),
        _ => {}
    }
    let sealed_reply = sealer
        .seal_reply(&encoded, &recipient)
        .map_err(|_| BrokerMaterialError::Internal)?;
    Ok(CustodyMaterialOutcome {
        access_metadata: metadata,
        sealed_reply,
    })
}

pub(crate) fn broker_refusal(error: &BrokerMaterialError) -> Option<AcquisitionFailureReason> {
    Some(match error {
        BrokerMaterialError::Denied | BrokerMaterialError::StaleGeneration | BrokerMaterialError::RecipientMismatch => {
            Reason::Denied
        }
        BrokerMaterialError::BindingUnavailable
        | BrokerMaterialError::Unavailable
        | BrokerMaterialError::RefreshPending
        | BrokerMaterialError::RefreshRequired => Reason::CustodyUnavailable,
        BrokerMaterialError::KeyDenied => Reason::KeyDenied,
        BrokerMaterialError::ReconnectRequired => Reason::ReconnectRequired,
        BrokerMaterialError::IntegrityFailure | BrokerMaterialError::MalformedMaterial => Reason::IntegrityFailure,
        BrokerMaterialError::Internal => Reason::Internal,
    })
}

pub(crate) fn store_correlation(request: &CustodyMaterialRequest) -> Result<AuditCorrelationId, BrokerMaterialError> {
    AuditCorrelationId::new(&request.correlation_id.value).map_err(|_| BrokerMaterialError::Denied)
}

pub(crate) fn validate_request(request: &CustodyMaterialRequest) -> Result<(), BrokerMaterialError> {
    let operation = &request.operation;
    let acquisition_ref = operation
        .acquisition_ref
        .as_option()
        .ok_or(BrokerMaterialError::Denied)?;
    if acquisition_ref.tenant_id.as_option().is_none()
        || operation.credential_operation_id.as_option().is_none()
        || request.credential_generation == 0
    {
        return Err(BrokerMaterialError::Denied);
    }
    let acceptance = &request.acceptance;
    if acceptance.connection_ref.as_option().is_none()
        || acceptance.credential_role.as_option().is_none()
        || acceptance.recipient.as_option().is_none()
        || acceptance.request_digest.as_option().is_none()
        || acceptance.purpose.as_option().is_none()
        || acceptance.authorization_generation == 0
        || acceptance.correlation_id.as_option() != Some(&request.correlation_id)
    {
        return Err(BrokerMaterialError::Denied);
    }
    Ok(())
}

fn replacement_is_stale(request: &CustodyMaterialRequest) -> Result<bool, BrokerMaterialError> {
    let purpose = request
        .acceptance
        .purpose
        .as_option()
        .ok_or(BrokerMaterialError::Denied)?;
    match purpose.purpose.as_ref() {
        Some(acquisition_purpose::Purpose::Initial(_)) => Ok(false),
        Some(acquisition_purpose::Purpose::Replacement(replacement)) => {
            Ok(request.credential_generation <= replacement.rejected_credential_generation)
        }
        None => Err(BrokerMaterialError::Denied),
    }
}

pub(crate) fn validate_selected(
    request: &CustodyMaterialRequest,
    selected: &super::SelectedCredential,
) -> Result<(), BrokerMaterialError> {
    let acceptance = &request.acceptance;
    if selected.binding.role.as_option() != acceptance.credential_role.as_option()
        || selected.binding.secret_ref.as_option() != Some(&selected.secret_ref)
        || selected.binding.binding_generation == 0
        || selected.bundle_generation != request.credential_generation
        || selected.lifecycle != CredentialLifecycleView::Active
        || selected.unsettled_refresh
        || selected.store_ref.version().get() == 0
        || !super::is_live_token_set_for(&selected.store_ref, &selected.secret_ref)
    {
        return Err(BrokerMaterialError::Denied);
    }
    let acquisition_ref = request
        .operation
        .acquisition_ref
        .as_option()
        .ok_or(BrokerMaterialError::Denied)?;
    if selected.seal_binding.secret_ref != selected.secret_ref
        || selected.seal_binding.bundle_generation != selected.bundle_generation
        || selected.seal_binding.purpose != CredentialPurpose::Live
        || selected.seal_binding.tenant_id
            != acquisition_ref
                .tenant_id
                .as_option()
                .cloned()
                .ok_or(BrokerMaterialError::Denied)?
    {
        return Err(BrokerMaterialError::IntegrityFailure);
    }
    Ok(())
}

pub(crate) fn key_policy_request(request: &CustodyMaterialRequest) -> Result<KeyPolicyRequest, BrokerMaterialError> {
    let operation = &request.operation;
    let acquisition_ref = operation
        .acquisition_ref
        .as_option()
        .cloned()
        .ok_or(BrokerMaterialError::Denied)?;
    let tenant_id = acquisition_ref
        .tenant_id
        .as_option()
        .cloned()
        .ok_or(BrokerMaterialError::Denied)?;
    let credential_operation_id = operation
        .credential_operation_id
        .as_option()
        .cloned()
        .ok_or(BrokerMaterialError::Denied)?;
    Ok(KeyPolicyRequest {
        tenant_id,
        acquisition_ref,
        credential_operation_id,
        credential_generation: request.credential_generation,
        correlation_id: request.correlation_id.clone(),
    })
}

pub(crate) async fn recheck<K: KeyPolicy>(
    key_policy: &K,
    request: &KeyPolicyRequest,
) -> Result<(), BrokerMaterialError> {
    match key_policy.recheck(request.clone()).await {
        Ok(KeyPolicyDecision::Eligible) => Ok(()),
        Ok(KeyPolicyDecision::Denied) => Err(BrokerMaterialError::KeyDenied),
        Err(_) => Err(BrokerMaterialError::Unavailable),
    }
}

fn map_open_error(error: super::TokenSetOpenError) -> BrokerMaterialError {
    match error {
        super::TokenSetOpenError::KeyDenied => BrokerMaterialError::KeyDenied,
        super::TokenSetOpenError::Unavailable => BrokerMaterialError::Unavailable,
        super::TokenSetOpenError::Integrity => BrokerMaterialError::IntegrityFailure,
        super::TokenSetOpenError::Malformed => BrokerMaterialError::MalformedMaterial,
    }
}

fn timestamp(time: SystemTime) -> Result<Timestamp, BrokerMaterialError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| BrokerMaterialError::IntegrityFailure)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| BrokerMaterialError::Internal)?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| BrokerMaterialError::Internal)?,
        ..Default::default()
    })
}
