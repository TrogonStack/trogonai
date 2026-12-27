use std::future::Future;
use std::pin::Pin;

use buffa::MessageField;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use trogonai_proto::secrets::exchange::v1alpha1::{
    AttemptRef, CloseStageRequest, CloseStageResponse, GetStagedTokenBundleRequest, GetStagedTokenBundleResponse,
    PromoteTokenBundleRequest, PromoteTokenBundleResponse, ProtectStagePromotionRequest, ProtectStagePromotionResponse,
    ResolveFailure, ResolveFailureCategory, StageClosure, StagedTokenBundle, TokenBundlePromotion, close_stage_request,
    get_staged_token_bundle_response, promote_token_bundle_response, protect_stage_promotion_response,
};

use super::error::StageError;
use super::ports::{StageCaller, StageMethod};
use super::service::{CloseEvidence, PromotionAck, StageClosureAck, StageCustodyService, StagedBundleMetadata};
use trogon_decider_runtime::{StreamAppend, StreamRead};

/// Answers one staged exchange call. The subject selects the method and the
/// caller; the payload supplies only the typed request.
pub struct StageAnswer<'a, S, A, M> {
    subject: &'a str,
    service: &'a StageCustodyService<S, A, M>,
}

impl<'a, S, A, M> StageAnswer<'a, S, A, M> {
    pub fn new(subject: &'a str, service: &'a StageCustodyService<S, A, M>) -> Self {
        Self { subject, service }
    }
}

impl<S, A, M> StageAnswer<'_, S, A, M>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: super::ports::StageAuthority,
    M: super::ports::StageMaterial,
{
    async fn reply(&self, request_bytes: &[u8], content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let method = self
            .subject
            .rsplit('.')
            .next()
            .and_then(StageMethod::from_name)
            .ok_or_else(|| ServiceFault::invalid_argument("staged exchange method is unknown"))?;
        let caller = StageCaller::from_subject(self.subject, method)
            .map_err(|_| ServiceFault::invalid_argument("staged exchange caller is not admitted"))?;
        match method {
            StageMethod::GetStagedTokenBundle => {
                let request = decode::<GetStagedTokenBundleRequest>(content_type, request_bytes)?;
                encode(content_type, &get_staged(self.service, &caller, request).await)
            }
            StageMethod::ProtectStagePromotion => {
                let request = decode::<ProtectStagePromotionRequest>(content_type, request_bytes)?;
                encode(content_type, &protect(self.service, &caller, request).await)
            }
            StageMethod::PromoteTokenBundle => {
                let request = decode::<PromoteTokenBundleRequest>(content_type, request_bytes)?;
                encode(content_type, &promote(self.service, &caller, request).await)
            }
            StageMethod::CloseStage => {
                let request = decode::<CloseStageRequest>(content_type, request_bytes)?;
                encode(content_type, &close(self.service, &caller, request).await)
            }
        }
    }
}

impl<S, A, M> EndpointHandler for StageAnswer<'_, S, A, M>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: super::ports::StageAuthority,
    M: super::ports::StageMaterial,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await })
    }
}

fn decode<T>(content_type: ContentType, bytes: &[u8]) -> Result<T, ServiceFault>
where
    T: buffa::Message + serde::de::DeserializeOwned,
{
    content_type
        .decode(bytes)
        .map_err(|error| ServiceFault::invalid_argument(format!("staged exchange request is invalid: {error}")))
}

fn encode<T>(content_type: ContentType, message: &T) -> Result<Vec<u8>, ServiceFault>
where
    T: buffa::Message + serde::Serialize,
{
    content_type
        .encode(message)
        .map_err(|error| ServiceFault::internal(format!("staged exchange reply did not encode: {error}")))
}

/// Maps a staged custody failure to the closed exchange failure taxonomy.
pub fn resolve_failure(error: &StageError) -> ResolveFailure {
    let category = match error {
        StageError::Denied | StageError::NotFound | StageError::Refused(_) | StageError::Invalid(_) => {
            ResolveFailureCategory::Denied
        }
        StageError::Conflict | StageError::Unavailable(_) | StageError::OutcomeUnknown(_) => {
            ResolveFailureCategory::Unavailable
        }
        StageError::KeyDenied => ResolveFailureCategory::KeyDenied,
        StageError::Integrity => ResolveFailureCategory::IntegrityFailure,
        StageError::Throttled => ResolveFailureCategory::Throttled,
    };
    ResolveFailure {
        category: category.into(),
        retry_after: MessageField::none(),
    }
}

pub async fn get_staged<S, A, M>(
    service: &StageCustodyService<S, A, M>,
    caller: &StageCaller,
    request: GetStagedTokenBundleRequest,
) -> GetStagedTokenBundleResponse
where
    S: StreamRead<str> + StreamAppend<str>,
    A: super::ports::StageAuthority,
    M: super::ports::StageMaterial,
{
    let result = match request.attempt_ref.into_option() {
        Some(attempt_ref) => match service
            .staged(caller, &attempt_ref, request.staged_bundle_ref.as_option())
            .await
        {
            Ok(Some(metadata)) => staged_result(metadata),
            Ok(None) => get_staged_token_bundle_response::Result::Absent(Box::default()),
            Err(error) => get_staged_token_bundle_response::Result::Failure(Box::new(resolve_failure(&error))),
        },
        None => get_staged_token_bundle_response::Result::Failure(Box::new(resolve_failure(&StageError::Invalid(
            "attempt_ref is required".to_owned(),
        )))),
    };
    GetStagedTokenBundleResponse { result: Some(result) }
}

fn staged_result(metadata: StagedBundleMetadata) -> get_staged_token_bundle_response::Result {
    get_staged_token_bundle_response::Result::Stage(Box::new(StagedTokenBundle {
        stage: MessageField::some(AttemptRef {
            attempt: MessageField::some(metadata.attempt_ref),
            staged_bundle_ref: MessageField::some(metadata.staged_bundle_ref),
        }),
        bundle: MessageField::some(metadata.bundle),
        live_secret_ref: MessageField::some(metadata.live_secret_ref),
        live_bundle_generation: metadata.live_bundle_generation,
        recorded_at: MessageField::some(buffa_types::google::protobuf::Timestamp::from(metadata.recorded_at)),
    }))
}

pub async fn protect<S, A, M>(
    service: &StageCustodyService<S, A, M>,
    caller: &StageCaller,
    request: ProtectStagePromotionRequest,
) -> ProtectStagePromotionResponse
where
    S: StreamRead<str> + StreamAppend<str>,
    A: super::ports::StageAuthority,
    M: super::ports::StageMaterial,
{
    let result = match request.binding.into_option() {
        Some(binding) => match service.protect(caller, binding).await {
            Ok(protection) => protect_stage_promotion_response::Result::Protection(Box::new(protection)),
            Err(error) => protect_stage_promotion_response::Result::Failure(Box::new(resolve_failure(&error))),
        },
        None => protect_stage_promotion_response::Result::Failure(Box::new(resolve_failure(&StageError::Invalid(
            "binding is required".to_owned(),
        )))),
    };
    ProtectStagePromotionResponse { result: Some(result) }
}

pub async fn promote<S, A, M>(
    service: &StageCustodyService<S, A, M>,
    caller: &StageCaller,
    request: PromoteTokenBundleRequest,
) -> PromoteTokenBundleResponse
where
    S: StreamRead<str> + StreamAppend<str>,
    A: super::ports::StageAuthority,
    M: super::ports::StageMaterial,
{
    let result = match request.protection.into_option() {
        Some(protection) => match service.promote(caller, protection).await {
            Ok(ack) => promote_token_bundle_response::Result::Promotion(Box::new(promotion(ack))),
            Err(error) => promote_token_bundle_response::Result::Failure(Box::new(resolve_failure(&error))),
        },
        None => promote_token_bundle_response::Result::Failure(Box::new(resolve_failure(&StageError::Invalid(
            "protection is required".to_owned(),
        )))),
    };
    PromoteTokenBundleResponse { result: Some(result) }
}

fn promotion(ack: PromotionAck) -> TokenBundlePromotion {
    TokenBundlePromotion {
        protection: MessageField::some(ack.protection),
        live_bundle_ref: MessageField::some(ack.live_bundle_ref),
        live_bundle_generation: ack.live_bundle_generation,
        live_stream_revision: ack.live_stream_revision,
    }
}

pub async fn close<S, A, M>(
    service: &StageCustodyService<S, A, M>,
    caller: &StageCaller,
    request: CloseStageRequest,
) -> CloseStageResponse
where
    S: StreamRead<str> + StreamAppend<str>,
    A: super::ports::StageAuthority,
    M: super::ports::StageMaterial,
{
    let result = match close_request(request) {
        Ok((attempt_ref, staged_bundle_ref, evidence)) => {
            match service.close(caller, &attempt_ref, &staged_bundle_ref, evidence).await {
                Ok(closure) => close_stage_response_result(closure),
                Err(error) => close_stage_response::Result::Failure(Box::new(resolve_failure(&error))),
            }
        }
        Err(error) => close_stage_response::Result::Failure(Box::new(resolve_failure(&error))),
    };
    CloseStageResponse { result: Some(result) }
}

type CloseRequest = (
    trogonai_proto::connections::types::v1alpha1::AuthorizationAttemptRef,
    trogonai_proto::secrets::v1alpha1::SecretVersionRef,
    CloseEvidence,
);

fn close_request(request: CloseStageRequest) -> Result<CloseRequest, StageError> {
    let stage = request
        .stage
        .into_option()
        .ok_or_else(|| StageError::Invalid("stage is required".to_owned()))?;
    let attempt_ref = stage
        .attempt
        .into_option()
        .ok_or_else(|| StageError::Invalid("stage attempt is required".to_owned()))?;
    let staged_bundle_ref = stage
        .staged_bundle_ref
        .into_option()
        .ok_or_else(|| StageError::Invalid("staged_bundle_ref is required".to_owned()))?;
    let evidence = match request.evidence {
        Some(close_stage_request::Evidence::Promotion(protection)) => CloseEvidence::Promotion(*protection),
        Some(close_stage_request::Evidence::Discard(discard)) => CloseEvidence::Discard(*discard),
        None => return Err(StageError::Invalid("close evidence is required".to_owned())),
    };
    Ok((attempt_ref, staged_bundle_ref, evidence))
}

fn close_stage_response_result(closure: StageClosureAck) -> close_stage_response::Result {
    close_stage_response::Result::Closure(Box::new(StageClosure {
        stage: MessageField::some(AttemptRef {
            attempt: MessageField::some(closure.attempt_ref),
            staged_bundle_ref: MessageField::some(closure.staged_bundle_ref),
        }),
        stage_stream_revision: closure.stage_stream_revision,
    }))
}

use trogonai_proto::secrets::exchange::v1alpha1::close_stage_response;
