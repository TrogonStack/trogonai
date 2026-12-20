//! Production custody clients for post-exchange authority.
//!
//! These adapters use the shared `SecretExchangeService` wire contract. The
//! caller is the registered connections service; tenant and runtime service
//! are trusted construction-time route configuration. Stage metadata and
//! identity receipts are authoritative reads, while protection, promotion and
//! closure are custody operations. No credential material crosses this
//! boundary.

use std::time::Duration;

use grpc_nats_micro::client::{self, RequestError};
use grpc_nats_micro::status_codec::ReplyError;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput,
    SubjectPrefix, SubjectPrefixInput,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use trogon_nats::NatsToken;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

use super::{
    AccountIdentity, IdentityError, IdentityProbeRequest, ProbedIdentity, StageCustody, StageError, StagedBundleFacts,
};

pub use super::constants::DEFAULT_CUSTODY_TIMEOUT;
use super::constants::{SERVICE_NAME, SUBJECT_DOMAIN};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CustodyRouteError {
    #[error("tenant account is not a valid NATS subject token: {0}")]
    Tenant(String),
    #[error("runtime service id is not a valid NATS subject token: {0}")]
    RuntimeService(String),
    #[error("invalid custody route: {0}")]
    Route(String),
}

#[derive(Debug, thiserror::Error)]
enum CustodyClientError {
    #[error("custody is unavailable: {0}")]
    Unavailable(String),
    #[error("custody refused the request: {0}")]
    Refused(String),
    #[error("custody returned an invalid response: {0}")]
    InvalidResponse(String),
}

/// Typed NATS transport for the `SecretExchangeService` post-exchange routes.
#[derive(Clone)]
pub struct NatsSecretExchangeClient {
    client: async_nats::Client,
    tenant: NatsToken,
    prefix: SubjectPrefix,
    service: ServiceName,
    timeout: Duration,
}

impl NatsSecretExchangeClient {
    /// Binds to `{tenant}.secrets.v1.service.{runtime_service}`.
    ///
    /// The underlying connection must use the scoped inbox prefix
    /// `_INBOX.{tenant}.service.{runtime_service}` so replies stay inside the
    /// admitted caller's namespace.
    pub fn new(client: async_nats::Client, tenant: &str, runtime_service: &str) -> Result<Self, CustodyRouteError> {
        let tenant = NatsToken::new(tenant).map_err(|error| CustodyRouteError::Tenant(error.to_string()))?;
        let runtime_service =
            NatsToken::new(runtime_service).map_err(|error| CustodyRouteError::RuntimeService(error.to_string()))?;
        let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(format!(
            "{tenant}.{SUBJECT_DOMAIN}.service.{runtime_service}"
        )))
        .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        let service = ServiceName::from_input(&ServiceNameInput::new(SERVICE_NAME))
            .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        Ok(Self {
            client,
            tenant,
            prefix,
            service,
            timeout: DEFAULT_CUSTODY_TIMEOUT,
        })
    }

    pub fn tenant(&self) -> &str {
        self.tenant.as_str()
    }

    fn endpoint(&self, method: &str) -> Result<EndpointBinding, CustodyRouteError> {
        let method = MethodName::from_input(&MethodNameInput::new(method))
            .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        EndpointBinding::new(&self.prefix, &self.service, method, DiscoveryMetadata::default())
            .map_err(|error| CustodyRouteError::Route(error.to_string()))
    }

    async fn call<Req, Resp>(&self, method: &str, request: &Req) -> Result<Resp, CustodyClientError>
    where
        Req: buffa::Message + Serialize,
        Resp: buffa::Message + DeserializeOwned,
    {
        let endpoint = self
            .endpoint(method)
            .map_err(|error| CustodyClientError::InvalidResponse(error.to_string()))?;
        client::request(&self.client, &endpoint, ContentType::Protobuf, request, self.timeout)
            .await
            .map_err(map_request_error)
    }

    /// Reads the authoritative staged metadata. `None` is custody's admitted
    /// absence answer, not an inferred missing payload.
    pub async fn staged(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: Option<&SecretVersionRef>,
    ) -> Result<Option<StagedBundleFacts>, StageError> {
        let request = exchange_v1::GetStagedTokenBundleRequest {
            attempt_ref: attempt_ref.clone().into(),
            staged_bundle_ref: staged_bundle_ref.cloned().into(),
        };
        let response: exchange_v1::GetStagedTokenBundleResponse = self
            .call("GetStagedTokenBundle", &request)
            .await
            .map_err(stage_transport)?;
        match response.result {
            Some(exchange_v1::get_staged_token_bundle_response::Result::Stage(stage)) => {
                validate_staged(*stage, attempt_ref, staged_bundle_ref).map(Some)
            }
            Some(exchange_v1::get_staged_token_bundle_response::Result::Absent(_)) => Ok(None),
            Some(exchange_v1::get_staged_token_bundle_response::Result::Failure(failure)) => {
                Err(stage_failure(*failure))
            }
            None => Err(StageError::Invalid(
                "GetStagedTokenBundleResponse carried no result".to_owned(),
            )),
        }
    }

    pub async fn protect(
        &self,
        binding: types::StagePromotionBinding,
    ) -> Result<types::StagePromotionProtection, StageError> {
        let request = exchange_v1::ProtectStagePromotionRequest {
            binding: binding.clone().into(),
        };
        let response: exchange_v1::ProtectStagePromotionResponse = self
            .call("ProtectStagePromotion", &request)
            .await
            .map_err(stage_transport)?;
        match response.result {
            Some(exchange_v1::protect_stage_promotion_response::Result::Protection(protection)) => {
                validate_protection(*protection, &binding)
            }
            Some(exchange_v1::protect_stage_promotion_response::Result::Failure(failure)) => {
                Err(stage_failure(*failure))
            }
            None => Err(StageError::Invalid(
                "ProtectStagePromotionResponse carried no result".to_owned(),
            )),
        }
    }

    /// Promotes from the authoritative protection receipt. The caller never
    /// supplies the live SecretRef, bundle or generation.
    pub async fn promote(
        &self,
        protection: &types::StagePromotionProtection,
    ) -> Result<exchange_v1::TokenBundlePromotion, StageError> {
        let request = exchange_v1::PromoteTokenBundleRequest {
            protection: protection.clone().into(),
        };
        let response: exchange_v1::PromoteTokenBundleResponse = self
            .call("PromoteTokenBundle", &request)
            .await
            .map_err(stage_transport)?;
        match response.result {
            Some(exchange_v1::promote_token_bundle_response::Result::Promotion(promotion)) => {
                validate_promotion(*promotion, protection)
            }
            Some(exchange_v1::promote_token_bundle_response::Result::Failure(failure)) => Err(stage_failure(*failure)),
            None => Err(StageError::Invalid(
                "PromoteTokenBundleResponse carried no result".to_owned(),
            )),
        }
    }

    pub async fn close_promoted(
        &self,
        protection: &types::StagePromotionProtection,
    ) -> Result<exchange_v1::StageClosure, StageError> {
        let stage = exchange_v1::AttemptRef {
            attempt: protection
                .binding
                .as_option()
                .and_then(|binding| binding.attempt_ref.as_option())
                .cloned()
                .ok_or_else(|| StageError::Invalid("protection has no attempt ref".to_owned()))?
                .into(),
            staged_bundle_ref: protection
                .binding
                .as_option()
                .and_then(|binding| binding.staged_bundle_ref.as_option())
                .cloned()
                .ok_or_else(|| StageError::Invalid("protection has no staged ref".to_owned()))?
                .into(),
        };
        let request = exchange_v1::CloseStageRequest {
            stage: stage.clone().into(),
            evidence: Some(exchange_v1::close_stage_request::Evidence::Promotion(Box::new(
                protection.clone(),
            ))),
        };
        let response: exchange_v1::CloseStageResponse =
            self.call("CloseStage", &request).await.map_err(stage_transport)?;
        match response.result {
            Some(exchange_v1::close_stage_response::Result::Closure(closure)) => validate_closure(*closure, &stage),
            Some(exchange_v1::close_stage_response::Result::Failure(failure)) => Err(stage_failure(*failure)),
            None => Err(StageError::Invalid("CloseStageResponse carried no result".to_owned())),
        }
    }

    pub async fn close_discard(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        terminal_attempt_revision: u64,
        terminal_outcome: types::StageDiscardTerminalOutcome,
    ) -> Result<exchange_v1::StageClosure, StageError> {
        let stage = exchange_v1::AttemptRef {
            attempt: attempt_ref.clone().into(),
            staged_bundle_ref: staged_bundle_ref.clone().into(),
        };
        let discard = types::StageDiscardEvidence {
            attempt_ref: attempt_ref.clone().into(),
            terminal_attempt_revision,
            terminal_outcome: terminal_outcome.into(),
        };
        let request = exchange_v1::CloseStageRequest {
            stage: stage.clone().into(),
            evidence: Some(exchange_v1::close_stage_request::Evidence::Discard(Box::new(discard))),
        };
        let response: exchange_v1::CloseStageResponse =
            self.call("CloseStage", &request).await.map_err(stage_transport)?;
        match response.result {
            Some(exchange_v1::close_stage_response::Result::Closure(closure)) => validate_closure(*closure, &stage),
            Some(exchange_v1::close_stage_response::Result::Failure(failure)) => Err(stage_failure(*failure)),
            None => Err(StageError::Invalid("CloseStageResponse carried no result".to_owned())),
        }
    }

    /// Reads custody's authoritative identity receipt by exact attempt, stage
    /// and audit correlation. `None` is an admitted absence answer.
    pub async fn identity_receipt(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &types::AuditCorrelationId,
    ) -> Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError> {
        let request = exchange_v1::GetAccountIdentityReceiptRequest {
            attempt_ref: exchange_v1::AttemptRef {
                attempt: attempt_ref.clone().into(),
                staged_bundle_ref: staged_bundle_ref.clone().into(),
            }
            .into(),
            correlation_id: correlation_id.clone().into(),
        };
        let response: exchange_v1::GetAccountIdentityReceiptResponse = self
            .call("GetAccountIdentityReceipt", &request)
            .await
            .map_err(identity_transport)?;
        match response.result {
            Some(exchange_v1::get_account_identity_receipt_response::Result::Receipt(receipt)) => Ok(Some(*receipt)),
            Some(exchange_v1::get_account_identity_receipt_response::Result::Absent(_)) => Ok(None),
            Some(exchange_v1::get_account_identity_receipt_response::Result::Failure(failure)) => {
                Err(identity_failure(*failure))
            }
            None => Err(IdentityError::Invalid(
                "GetAccountIdentityReceiptResponse carried no result".to_owned(),
            )),
        }
    }
}

/// Production `StageCustody` adapter. A successful promotion ack already
/// includes custody's durable stage closure.
#[derive(Clone)]
pub struct NatsStageCustody {
    exchange: NatsSecretExchangeClient,
}

impl NatsStageCustody {
    pub fn new(exchange: NatsSecretExchangeClient) -> Self {
        Self { exchange }
    }
}

impl StageCustody for NatsStageCustody {
    async fn staged(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: Option<&SecretVersionRef>,
    ) -> Result<Option<StagedBundleFacts>, StageError> {
        self.exchange.staged(attempt_ref, staged_bundle_ref).await
    }

    async fn protect(
        &self,
        binding: types::StagePromotionBinding,
    ) -> Result<types::StagePromotionProtection, StageError> {
        self.exchange.protect(binding).await
    }

    async fn promote(&self, protection: types::StagePromotionProtection) -> Result<(), StageError> {
        self.exchange.promote(&protection).await?;
        Ok(())
    }

    async fn discard(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        terminal_attempt_revision: u64,
        terminal_outcome: types::StageDiscardTerminalOutcome,
    ) -> Result<(), StageError> {
        self.exchange
            .close_discard(
                attempt_ref,
                staged_bundle_ref,
                terminal_attempt_revision,
                terminal_outcome,
            )
            .await?;
        Ok(())
    }
}

/// Production identity-receipt reader. The probe itself belongs to the
/// registered identity-probe executor and remains a separate typed port.
#[derive(Clone)]
pub struct NatsAccountIdentityReceipts {
    exchange: NatsSecretExchangeClient,
}

impl NatsAccountIdentityReceipts {
    pub fn new(exchange: NatsSecretExchangeClient) -> Self {
        Self { exchange }
    }
}

impl AccountIdentity for NatsAccountIdentityReceipts {
    async fn probe(&self, _request: IdentityProbeRequest) -> Result<ProbedIdentity, IdentityError> {
        Err(IdentityError::Missing("registered identity-probe executor".to_owned()))
    }

    async fn receipt(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &types::AuditCorrelationId,
    ) -> Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError> {
        self.exchange
            .identity_receipt(attempt_ref, staged_bundle_ref, correlation_id)
            .await
    }
}

fn validate_staged(
    stage: exchange_v1::StagedTokenBundle,
    expected_attempt: &types::AuthorizationAttemptRef,
    expected_staged: Option<&SecretVersionRef>,
) -> Result<StagedBundleFacts, StageError> {
    let stage_ref = stage
        .stage
        .as_option()
        .ok_or_else(|| StageError::Invalid("staged metadata has no attempt ref".to_owned()))?;
    if stage_ref.attempt.as_option() != Some(expected_attempt) {
        return Err(StageError::Invalid(
            "staged metadata belongs to another attempt".to_owned(),
        ));
    }
    let staged_bundle_ref = stage_ref
        .staged_bundle_ref
        .as_option()
        .ok_or_else(|| StageError::Invalid("staged metadata has no staged ref".to_owned()))?;
    if expected_staged.is_some_and(|expected| expected != staged_bundle_ref) {
        return Err(StageError::Invalid(
            "staged metadata names a different stage version".to_owned(),
        ));
    }
    validate_secret_version(staged_bundle_ref)?;
    let bundle = stage
        .bundle
        .as_option()
        .cloned()
        .ok_or_else(|| StageError::Invalid("staged metadata has no token bundle".to_owned()))?;
    if bundle.secret_version_ref.as_option() != Some(staged_bundle_ref) {
        return Err(StageError::Invalid(
            "staged token bundle names a different stage version".to_owned(),
        ));
    }
    let live_secret_ref = stage
        .live_secret_ref
        .as_option()
        .cloned()
        .ok_or_else(|| StageError::Invalid("staged metadata has no live token-set ref".to_owned()))?;
    if live_secret_ref.id.len() != 43 || stage.live_bundle_generation == 0 {
        return Err(StageError::Invalid(
            "staged metadata has an invalid promotion target".to_owned(),
        ));
    }
    let recorded_at = stage
        .recorded_at
        .as_option()
        .cloned()
        .map(std::time::SystemTime::try_from)
        .transpose()
        .map_err(|_| StageError::Invalid("staged metadata recorded_at is invalid".to_owned()))?;
    Ok(StagedBundleFacts {
        recorded_at,
        staged_bundle_ref: staged_bundle_ref.clone(),
        bundle,
        live_secret_ref,
        live_bundle_generation: stage.live_bundle_generation,
    })
}

fn validate_secret_version(reference: &SecretVersionRef) -> Result<(), StageError> {
    if reference.secret.as_option().is_none_or(|secret| secret.id.len() != 43) || reference.version == 0 {
        return Err(StageError::Invalid(
            "staged metadata has an invalid staged ref".to_owned(),
        ));
    }
    Ok(())
}

fn validate_protection(
    protection: types::StagePromotionProtection,
    expected_binding: &types::StagePromotionBinding,
) -> Result<types::StagePromotionProtection, StageError> {
    if protection.binding.as_option() != Some(expected_binding) || protection.stage_stream_revision == 0 {
        return Err(StageError::Invalid(
            "stage protection does not match the requested binding".to_owned(),
        ));
    }
    Ok(protection)
}

fn validate_promotion(
    promotion: exchange_v1::TokenBundlePromotion,
    expected_protection: &types::StagePromotionProtection,
) -> Result<exchange_v1::TokenBundlePromotion, StageError> {
    if promotion.protection.as_option() != Some(expected_protection)
        || promotion.live_bundle_ref.as_option().is_none_or(|reference| {
            reference.secret.as_option().is_none_or(|secret| secret.id.len() != 43) || reference.version == 0
        })
        || promotion.live_bundle_generation == 0
        || promotion.live_stream_revision == 0
    {
        return Err(StageError::Invalid(
            "custody returned an invalid live promotion".to_owned(),
        ));
    }
    Ok(promotion)
}

fn validate_closure(
    closure: exchange_v1::StageClosure,
    expected_stage: &exchange_v1::AttemptRef,
) -> Result<exchange_v1::StageClosure, StageError> {
    if closure.stage.as_option() != Some(expected_stage) || closure.stage_stream_revision == 0 {
        return Err(StageError::Invalid(
            "custody returned an invalid stage closure".to_owned(),
        ));
    }
    Ok(closure)
}

fn stage_failure(failure: exchange_v1::ResolveFailure) -> StageError {
    let category = failure.category.as_known();
    let label = category.map_or_else(
        || format!("unknown category {}", failure.category.to_i32()),
        |category| format!("{category:?}"),
    );
    match category {
        Some(
            exchange_v1::ResolveFailureCategory::Unavailable
            | exchange_v1::ResolveFailureCategory::Throttled
            | exchange_v1::ResolveFailureCategory::RefreshPending,
        ) => StageError::Unavailable(label),
        Some(
            exchange_v1::ResolveFailureCategory::IntegrityFailure | exchange_v1::ResolveFailureCategory::Unspecified,
        )
        | None => StageError::Invalid(label),
        Some(_) => StageError::Refused(label),
    }
}

fn identity_failure(failure: exchange_v1::AccountIdentityFailure) -> IdentityError {
    let reason = failure.reason.as_known();
    let label = reason.map_or_else(
        || format!("unknown reason {}", failure.reason.to_i32()),
        |reason| format!("{reason:?}"),
    );
    match reason {
        Some(
            exchange_v1::AccountIdentityFailureReason::Unavailable
            | exchange_v1::AccountIdentityFailureReason::Throttled
            | exchange_v1::AccountIdentityFailureReason::KeyDenied
            | exchange_v1::AccountIdentityFailureReason::RegistryFenced
            | exchange_v1::AccountIdentityFailureReason::KeyCompromised,
        ) => IdentityError::Unavailable(label),
        _ => IdentityError::Invalid(label),
    }
}

fn stage_transport(error: CustodyClientError) -> StageError {
    match error {
        CustodyClientError::Unavailable(message) => StageError::Unavailable(message),
        CustodyClientError::Refused(message) => StageError::Refused(message),
        CustodyClientError::InvalidResponse(message) => StageError::Invalid(message),
    }
}

fn identity_transport(error: CustodyClientError) -> IdentityError {
    match error {
        CustodyClientError::Unavailable(message) => IdentityError::Unavailable(message),
        CustodyClientError::Refused(message) => IdentityError::Invalid(message),
        CustodyClientError::InvalidResponse(message) => IdentityError::Invalid(message),
    }
}

fn map_request_error(error: RequestError<async_nats::client::RequestError>) -> CustodyClientError {
    match error {
        RequestError::Encode(error) => CustodyClientError::InvalidResponse(format!("request encoding failed: {error}")),
        RequestError::Timeout { subject } => CustodyClientError::Unavailable(format!("request to {subject} timed out")),
        RequestError::Transport { subject, error } => {
            CustodyClientError::Unavailable(format!("request to {subject} failed: {error}"))
        }
        RequestError::Reply(ReplyError::Service(service)) => {
            CustodyClientError::Refused(format!("{} ({})", service.message(), service.code()))
        }
        RequestError::Reply(error) => CustodyClientError::InvalidResponse(error.to_string()),
    }
}

#[cfg(test)]
mod tests;
