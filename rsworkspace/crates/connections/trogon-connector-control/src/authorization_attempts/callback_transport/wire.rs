use buffa::Message as _;
use trogonai_proto::connections::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;
use zeroize::Zeroizing;

use crate::authorization_attempts::callback_gateway::CallbackIngressReply;
use crate::authorization_attempts::{CallbackOutcome, ClaimedCallback};

use super::keys::{
    CallbackKeyError, CallbackReceiverKeyPin, CallbackReceiverXkey, GatewayCallbackXkey, GatewayCallbackXkeyPin,
};

pub const MAX_HANDOFF_QUERY_BYTES: usize = 8 * 1024;
pub const MAX_HANDOFF_COOKIE_HEADER_BYTES: usize = 8 * 1024;
pub const MAX_HANDOFF_REQUEST_PLAINTEXT_BYTES: usize = 24 * 1024;
pub const MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES: usize = 32 * 1024;
pub const MAX_HANDOFF_REPLY_PLAINTEXT_BYTES: usize = 4 * 1024;
pub const MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES: usize = 8 * 1024;
pub const MAX_DELIVER_CALLBACK_REQUEST_BYTES: usize = MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES + 1024;
pub const MAX_DELIVER_CALLBACK_RESPONSE_BYTES: usize = MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES + 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WireError {
    #[error("callback handoff envelope is invalid")]
    Envelope,
    #[error("callback handoff payload is too large")]
    TooLarge,
    #[error("callback handoff payload is invalid")]
    Invalid,
    #[error(transparent)]
    Key(#[from] CallbackKeyError),
}

pub(crate) fn seal_request(
    request: &attempts_v1::CallbackHandoffRequest,
    sender: &GatewayCallbackXkey,
    recipient: &CallbackReceiverKeyPin,
) -> Result<Vec<u8>, WireError> {
    let plaintext = Zeroizing::new(request.encode_to_vec());
    if plaintext.len() > MAX_HANDOFF_REQUEST_PLAINTEXT_BYTES {
        return Err(WireError::TooLarge);
    }
    let sealed = sender.seal(plaintext.as_slice(), recipient)?;
    if sealed.is_empty() || sealed.len() > MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES {
        return Err(WireError::TooLarge);
    }
    Ok(sealed)
}

pub(crate) fn open_request(
    sealed: &[u8],
    recipient: &CallbackReceiverXkey,
    sender: &GatewayCallbackXkeyPin,
) -> Result<attempts_v1::CallbackHandoffRequest, WireError> {
    if sealed.is_empty() || sealed.len() > MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES {
        return Err(WireError::Envelope);
    }
    let plaintext = Zeroizing::new(recipient.open(sealed, sender)?);
    if plaintext.len() > MAX_HANDOFF_REQUEST_PLAINTEXT_BYTES {
        return Err(WireError::TooLarge);
    }
    let request =
        attempts_v1::CallbackHandoffRequest::decode_from_slice(plaintext.as_slice()).map_err(|_| WireError::Invalid)?;
    validate_request(&request)?;
    Ok(request)
}

pub(crate) fn seal_reply(
    reply: &CallbackIngressReply,
    sender: &CallbackReceiverXkey,
    recipient: &GatewayCallbackXkeyPin,
) -> Result<Vec<u8>, WireError> {
    let wire = to_wire_reply(reply)?;
    let plaintext = Zeroizing::new(wire.encode_to_vec());
    if plaintext.len() > MAX_HANDOFF_REPLY_PLAINTEXT_BYTES {
        return Err(WireError::TooLarge);
    }
    let sealed = sender.seal(plaintext.as_slice(), recipient)?;
    if sealed.is_empty() || sealed.len() > MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES {
        return Err(WireError::TooLarge);
    }
    Ok(sealed)
}

pub(crate) fn open_reply(
    sealed: &[u8],
    recipient: &GatewayCallbackXkey,
    sender: &CallbackReceiverKeyPin,
) -> Result<CallbackIngressReply, WireError> {
    if sealed.is_empty() || sealed.len() > MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES {
        return Err(WireError::Envelope);
    }
    let plaintext = Zeroizing::new(recipient.open(sealed, sender)?);
    if plaintext.len() > MAX_HANDOFF_REPLY_PLAINTEXT_BYTES {
        return Err(WireError::TooLarge);
    }
    let wire =
        attempts_v1::CallbackHandoffReply::decode_from_slice(plaintext.as_slice()).map_err(|_| WireError::Invalid)?;
    from_wire_reply(wire)
}

fn validate_request(request: &attempts_v1::CallbackHandoffRequest) -> Result<(), WireError> {
    valid_component(&request.tenant_account_id, 256)?;
    valid_component(&request.principal_id, 256)?;
    if request.raw_query.is_empty()
        || request.raw_query.len() > MAX_HANDOFF_QUERY_BYTES
        || has_control(&request.raw_query)
    {
        return Err(WireError::Invalid);
    }
    if request.cookie_header.is_empty()
        || request.cookie_header.len() > MAX_HANDOFF_COOKIE_HEADER_BYTES
        || has_control(&request.cookie_header)
    {
        return Err(WireError::Invalid);
    }
    Ok(())
}

fn valid_component(value: &str, max: usize) -> Result<(), WireError> {
    if value.is_empty() || value.len() > max || has_control(value) {
        return Err(WireError::Invalid);
    }
    Ok(())
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn to_wire_reply(reply: &CallbackIngressReply) -> Result<attempts_v1::CallbackHandoffReply, WireError> {
    use attempts_v1::__buffa::oneof::callback_handoff_reply::Result as WireResult;

    let result = match reply {
        CallbackIngressReply::Neutral => WireResult::Neutral(Box::default()),
        CallbackIngressReply::Claimed(claimed) => {
            if claimed.stream_revision == 0 {
                return Err(WireError::Invalid);
            }
            valid_component(&claimed.attempt_id.value, 256)?;
            valid_component(&claimed.connection_id.value, 256)?;
            let outcome = match &claimed.outcome {
                CallbackOutcome::ExchangeStaged { staged_bundle_ref } => {
                    validate_secret_ref(staged_bundle_ref)?;
                    attempts_v1::__buffa::oneof::claimed_callback_handoff::Outcome::ExchangeStaged(Box::new(
                        attempts_v1::CallbackExchangeStaged {
                            staged_bundle_ref: staged_bundle_ref.clone().into(),
                        },
                    ))
                }
                CallbackOutcome::Failed { reason, provider_error } => {
                    let provider_error = *provider_error;
                    validate_failure(*reason, provider_error)?;
                    attempts_v1::__buffa::oneof::claimed_callback_handoff::Outcome::Failed(Box::new(
                        attempts_v1::CallbackFailed {
                            reason: (*reason).into(),
                            provider_error: provider_error.map(Into::into),
                        },
                    ))
                }
                CallbackOutcome::OutcomeUnknown => {
                    attempts_v1::__buffa::oneof::claimed_callback_handoff::Outcome::OutcomeUnknown(Box::default())
                }
            };
            WireResult::Claimed(Box::new(attempts_v1::ClaimedCallbackHandoff {
                attempt_id: claimed.attempt_id.clone().into(),
                connection_id: claimed.connection_id.clone().into(),
                stream_revision: claimed.stream_revision,
                outcome: Some(outcome),
            }))
        }
    };
    Ok(attempts_v1::CallbackHandoffReply { result: Some(result) })
}

pub(super) fn from_wire_reply(wire: attempts_v1::CallbackHandoffReply) -> Result<CallbackIngressReply, WireError> {
    use attempts_v1::__buffa::oneof::callback_handoff_reply::Result as WireResult;
    use attempts_v1::__buffa::oneof::claimed_callback_handoff::Outcome;

    match wire.result {
        Some(WireResult::Neutral(_)) => Ok(CallbackIngressReply::Neutral),
        Some(WireResult::Claimed(claimed)) => {
            let claimed = *claimed;
            if claimed.stream_revision == 0 {
                return Err(WireError::Invalid);
            }
            let attempt_id = claimed.attempt_id.as_option().cloned().ok_or(WireError::Invalid)?;
            valid_component(&attempt_id.value, 256)?;
            let connection_id = claimed.connection_id.as_option().cloned().ok_or(WireError::Invalid)?;
            valid_component(&connection_id.value, 256)?;
            let outcome = match claimed.outcome {
                Some(Outcome::ExchangeStaged(staged)) => {
                    let staged_bundle_ref = staged
                        .staged_bundle_ref
                        .as_option()
                        .cloned()
                        .ok_or(WireError::Invalid)?;
                    validate_secret_ref(&staged_bundle_ref)?;
                    CallbackOutcome::ExchangeStaged { staged_bundle_ref }
                }
                Some(Outcome::Failed(failed)) => {
                    let reason = failed.reason.as_known().ok_or(WireError::Invalid)?;
                    if reason == attempts_v1::AuthorizationFailureReason::Unspecified {
                        return Err(WireError::Invalid);
                    }
                    let provider_error = match failed.provider_error {
                        Some(value) => {
                            let error = value.as_known().ok_or(WireError::Invalid)?;
                            if error == attempts_v1::ProviderOauthError::Unspecified {
                                return Err(WireError::Invalid);
                            }
                            Some(error)
                        }
                        None => None,
                    };
                    validate_failure(reason, provider_error)?;
                    CallbackOutcome::Failed { reason, provider_error }
                }
                Some(Outcome::OutcomeUnknown(_)) => CallbackOutcome::OutcomeUnknown,
                None => return Err(WireError::Invalid),
            };
            Ok(CallbackIngressReply::Claimed(ClaimedCallback {
                attempt_id,
                connection_id,
                stream_revision: claimed.stream_revision,
                outcome,
            }))
        }
        None => Err(WireError::Invalid),
    }
}

fn validate_secret_ref(reference: &SecretVersionRef) -> Result<(), WireError> {
    let secret = reference.secret.as_option().ok_or(WireError::Invalid)?;
    if secret.id.len() != 43
        || !secret
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        || reference.version == 0
    {
        return Err(WireError::Invalid);
    }
    Ok(())
}

fn validate_failure(
    reason: attempts_v1::AuthorizationFailureReason,
    provider_error: Option<attempts_v1::ProviderOauthError>,
) -> Result<(), WireError> {
    if reason == attempts_v1::AuthorizationFailureReason::Unspecified {
        return Err(WireError::Invalid);
    }
    let provider_reason = matches!(
        reason,
        attempts_v1::AuthorizationFailureReason::ProviderAuthorizationError
            | attempts_v1::AuthorizationFailureReason::ProviderExchangeRejected
    );
    if provider_reason != provider_error.is_some() {
        return Err(WireError::Invalid);
    }
    Ok(())
}
