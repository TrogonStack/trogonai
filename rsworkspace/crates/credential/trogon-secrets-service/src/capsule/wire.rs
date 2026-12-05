use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime};

use buffa::MessageField;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use trogonai_proto::connections::types::v1alpha1::AuthorizationAttemptRef;
use trogonai_proto::secrets::exchange::v1alpha1::{
    ConsumeTransactionCapsuleRequest, ConsumeTransactionCapsuleResponse, ConsumedCapsule as WireConsumedCapsule,
    OpenTransactionCapsuleRequest, OpenTransactionCapsuleResponse, ResolveFailure, ResolveFailureCategory,
    TransactionCapsule,
};
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::{
    CapsuleAdmission, CapsuleCaller, CapsuleConsumeRequest, CapsuleCustody, CapsuleError, CapsuleOpenRequest,
    CapsuleScope, CapsuleStore, ConsumedCapsule, OpenedCapsule,
};
use trogon_std::EpochClock;

use crate::{RequesterXkey, Sealer};

/// How long one capsule call may run before it answers `UNAVAILABLE`.
pub const CAPSULE_DEADLINE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum WireError {
    #[error("attempt reference is missing")]
    MissingAttempt,
    #[error("custody project is missing")]
    MissingProject,
    #[error("expiry is missing or invalid")]
    Expiry,
    #[error("capsule reference is missing or invalid")]
    CapsuleRef,
    #[error("requester xkey is missing or invalid")]
    RequesterXkey,
    #[error("attempt scope is invalid")]
    Scope(#[from] super::CapsuleScopeError),
}

pub(crate) fn open_request(
    caller: &CapsuleCaller,
    wire: OpenTransactionCapsuleRequest,
) -> Result<CapsuleOpenRequest, WireError> {
    let attempt = wire.attempt_ref.into_option().ok_or(WireError::MissingAttempt)?;
    let scope = scope(caller, attempt)?;
    let expires_at = wire.expires_at.into_option().ok_or(WireError::Expiry)?;
    let expires_at = SystemTime::try_from(expires_at).map_err(|_| WireError::Expiry)?;
    Ok(CapsuleOpenRequest::new(scope, expires_at))
}

pub(crate) fn consume_request(
    caller: &CapsuleCaller,
    wire: ConsumeTransactionCapsuleRequest,
) -> Result<CapsuleConsumeRequest, WireError> {
    let capsule_ref = wire.capsule_ref.into_option().ok_or(WireError::CapsuleRef)?.id;
    let attempt = wire.attempt_ref.into_option().ok_or(WireError::MissingAttempt)?;
    let scope = scope(caller, attempt)?;
    let presented = wire.requester_xkey.into_option().ok_or(WireError::RequesterXkey)?;
    let presented = RequesterXkey::parse(&presented.public_key).map_err(|_| WireError::RequesterXkey)?;
    CapsuleConsumeRequest::new(capsule_ref, scope, presented).map_err(|_| WireError::CapsuleRef)
}

fn scope(caller: &CapsuleCaller, attempt: AuthorizationAttemptRef) -> Result<CapsuleScope, WireError> {
    let attempt_id = attempt.attempt_id.into_option().ok_or(WireError::MissingAttempt)?.value;
    let project = attempt
        .resource_parent
        .into_option()
        .and_then(|parent| parent.project_id.into_option())
        .ok_or(WireError::MissingProject)?
        .value;
    CapsuleScope::new(caller.tenant().clone(), project, attempt_id).map_err(WireError::Scope)
}

pub(crate) struct CapsuleOpenReply(OpenTransactionCapsuleResponse);

impl CapsuleOpenReply {
    pub(crate) fn of(result: Result<OpenedCapsule, CapsuleError>) -> Self {
        let result = match result {
            Ok(opened) => TransactionCapsule {
                capsule_ref: MessageField::some(SecretRef {
                    id: opened.capsule_ref().to_owned(),
                }),
                code_challenge: opened.code_challenge().to_owned(),
                code_challenge_method: opened.code_challenge_method().to_owned(),
            }
            .into(),
            Err(error) => failure(error).into(),
        };
        Self(OpenTransactionCapsuleResponse { result })
    }

    pub(crate) fn encode(&self, content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        content_type
            .encode(&self.0)
            .map_err(|error| ServiceFault::internal(format!("capsule open reply did not encode: {error}")))
    }
}

pub(crate) struct CapsuleConsumeReply(ConsumeTransactionCapsuleResponse);

impl CapsuleConsumeReply {
    pub(crate) fn of(result: Result<ConsumedCapsule, CapsuleError>) -> Self {
        let result = match result {
            Ok(consumed) => WireConsumedCapsule {
                xkey_sealed_verifier: consumed.sealed_verifier().as_bytes().to_vec(),
            }
            .into(),
            Err(error) => failure(error).into(),
        };
        Self(ConsumeTransactionCapsuleResponse { result })
    }

    pub(crate) fn encode(&self, content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        content_type
            .encode(&self.0)
            .map_err(|error| ServiceFault::internal(format!("capsule consume reply did not encode: {error}")))
    }
}

fn failure(error: CapsuleError) -> ResolveFailure {
    let category = match error {
        CapsuleError::Denied => ResolveFailureCategory::RESOLVE_FAILURE_CATEGORY_DENIED,
        CapsuleError::Unavailable => ResolveFailureCategory::RESOLVE_FAILURE_CATEGORY_UNAVAILABLE,
        CapsuleError::Integrity => ResolveFailureCategory::RESOLVE_FAILURE_CATEGORY_INTEGRITY_FAILURE,
        CapsuleError::Internal => ResolveFailureCategory::RESOLVE_FAILURE_CATEGORY_INTERNAL,
    };
    ResolveFailure {
        category: category.into(),
        retry_after: MessageField::none(),
    }
}

/// Answers one `SecretExchangeService.OpenTransactionCapsule` call.
///
/// [`CapsuleServer`](super::CapsuleServer) serves it under the exact exchange
/// subject with a non-permissive [`CapsuleAdmission`].
pub struct CapsuleOpenAnswer<'a, S, A, X, K> {
    subject: &'a str,
    custody: &'a CapsuleCustody<S, A, X, K>,
}

impl<'a, S, A, X, K> CapsuleOpenAnswer<'a, S, A, X, K> {
    pub fn new(subject: &'a str, custody: &'a CapsuleCustody<S, A, X, K>) -> Self {
        Self { subject, custody }
    }
}

impl<S, A, X, K> CapsuleOpenAnswer<'_, S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer,
    K: EpochClock,
{
    async fn reply(&self, request_bytes: &[u8], content_type: ContentType) -> Result<CapsuleOpenReply, ServiceFault> {
        let caller = match CapsuleCaller::from_open_subject(self.subject) {
            Ok(caller) => caller,
            Err(error) => {
                tracing::warn!(subject = self.subject, error = %error, "capsule open subject names no caller; denied");
                return Ok(CapsuleOpenReply::of(Err(CapsuleError::Denied)));
            }
        };
        let wire: OpenTransactionCapsuleRequest = content_type.decode(request_bytes).map_err(|error| {
            tracing::warn!(subject = self.subject, error = %error, "capsule open payload does not decode");
            ServiceFault::invalid_argument(format!("capsule open payload does not decode: {error}"))
        })?;
        let request = open_request(&caller, wire).map_err(|error| {
            tracing::warn!(subject = self.subject, error = %error, "capsule open request is invalid");
            ServiceFault::invalid_argument(error.to_string())
        })?;
        let result = tokio::time::timeout(CAPSULE_DEADLINE, self.custody.open(&caller, request))
            .await
            .unwrap_or(Err(CapsuleError::Unavailable));
        Ok(CapsuleOpenReply::of(result))
    }
}

impl<S, A, X, K> EndpointHandler for CapsuleOpenAnswer<'_, S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer,
    K: EpochClock,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await?.encode(content_type) })
    }
}

/// Answers one `SecretExchangeService.ConsumeTransactionCapsule` call.
///
/// [`CapsuleServer`](super::CapsuleServer) serves it under the exact exchange
/// subject with a non-permissive [`CapsuleAdmission`].
pub struct CapsuleConsumeAnswer<'a, S, A, X, K> {
    subject: &'a str,
    custody: &'a CapsuleCustody<S, A, X, K>,
}

impl<'a, S, A, X, K> CapsuleConsumeAnswer<'a, S, A, X, K> {
    pub fn new(subject: &'a str, custody: &'a CapsuleCustody<S, A, X, K>) -> Self {
        Self { subject, custody }
    }
}

impl<S, A, X, K> CapsuleConsumeAnswer<'_, S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer,
    K: EpochClock,
{
    async fn reply(
        &self,
        request_bytes: &[u8],
        content_type: ContentType,
    ) -> Result<CapsuleConsumeReply, ServiceFault> {
        let caller = match CapsuleCaller::from_consume_subject(self.subject) {
            Ok(caller) => caller,
            Err(error) => {
                tracing::warn!(subject = self.subject, error = %error, "capsule consume subject names no caller; denied");
                return Ok(CapsuleConsumeReply::of(Err(CapsuleError::Denied)));
            }
        };
        let wire: ConsumeTransactionCapsuleRequest = content_type.decode(request_bytes).map_err(|error| {
            tracing::warn!(subject = self.subject, error = %error, "capsule consume payload does not decode");
            ServiceFault::invalid_argument(format!("capsule consume payload does not decode: {error}"))
        })?;
        let request = consume_request(&caller, wire).map_err(|error| {
            tracing::warn!(subject = self.subject, error = %error, "capsule consume request is invalid");
            ServiceFault::invalid_argument(error.to_string())
        })?;
        let result = tokio::time::timeout(CAPSULE_DEADLINE, self.custody.consume(&caller, request))
            .await
            .unwrap_or(Err(CapsuleError::Unavailable));
        Ok(CapsuleConsumeReply::of(result))
    }
}

impl<S, A, X, K> EndpointHandler for CapsuleConsumeAnswer<'_, S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer,
    K: EpochClock,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await?.encode(content_type) })
    }
}
