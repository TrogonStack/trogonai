use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use buffa::MessageField;
use buffa_types::google::protobuf::Duration as ProtoDuration;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use trogonai_proto::secrets::exchange::v1alpha1::{
    ExchangeAuthorizationCodeRequest, ExchangeAuthorizationCodeResponse, ExchangeFailure as WireFailure, ExchangeStaged,
};

use super::admission::{AdmissionDenial, ExchangeCaller, ExchangeCallerError};
use super::custody::{AuthorizationCodeCustody, ExchangeFailure, ExchangeOutcome};
use super::ports::StagedAuthorizationCode;

/// The protected subject the connections service publishes to.
pub const EXCHANGE_AUTHORIZATION_CODE_SUBSCRIPTION: &str =
    "*.secrets.v1.service.*.SecretExchangeService.ExchangeAuthorizationCode";

/// How long one exchange call may run before the caller sees an unknown
/// outcome. The provider effect's own timeout is shorter; this only bounds
/// queueing and staging.
pub const EXCHANGE_DEADLINE: Duration = Duration::from_secs(30);

pub struct ExchangeAuthorizationCodeReply(ExchangeAuthorizationCodeResponse);

impl ExchangeAuthorizationCodeReply {
    pub fn of(result: Result<StagedAuthorizationCode, ExchangeFailure>) -> Self {
        let result = match result {
            Ok(staged) => ExchangeStaged {
                staged_secret_ref: MessageField::some(staged.staged_secret_ref),
                bundle: MessageField::some(staged.bundle),
            }
            .into(),
            Err(failure) => wire_failure(failure).into(),
        };
        Self(ExchangeAuthorizationCodeResponse { result })
    }

    pub fn encode(&self, content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        content_type.encode(&self.0).map_err(|error| {
            ServiceFault::internal(format!("authorization-code exchange reply did not encode: {error}"))
        })
    }
}

fn wire_failure(failure: ExchangeFailure) -> WireFailure {
    WireFailure {
        reason: failure.reason.into(),
        provider_error: failure.provider_error.map(Into::into),
        retry_after: failure
            .retry_after
            .map(|retry_after| {
                MessageField::some(ProtoDuration {
                    seconds: i64::try_from(retry_after.as_secs()).unwrap_or(i64::MAX),
                    nanos: i32::try_from(retry_after.subsec_nanos()).unwrap_or(i32::MAX),
                    ..Default::default()
                })
            })
            .unwrap_or_else(MessageField::none),
    }
}

/// Answers one `SecretExchangeService.ExchangeAuthorizationCode` call.
pub struct ExchangeAuthorizationCodeAnswer<'a, A, J, C, O, V, B, E, S> {
    subject: &'a str,
    custody: &'a AuthorizationCodeCustody<A, J, C, O, V, B, E, S>,
}

impl<'a, A, J, C, O, V, B, E, S> ExchangeAuthorizationCodeAnswer<'a, A, J, C, O, V, B, E, S> {
    pub fn new(subject: &'a str, custody: &'a AuthorizationCodeCustody<A, J, C, O, V, B, E, S>) -> Self {
        Self { subject, custody }
    }
}

impl<A, J, C, O, V, B, E, S> ExchangeAuthorizationCodeAnswer<'_, A, J, C, O, V, B, E, S>
where
    A: super::admission::AuthorizationCodeAdmission,
    J: super::ports::ExchangeJournal,
    C: super::ports::PkceCapsuleConsumer,
    O: super::ports::SealedAuthorizationCodeOpener,
    V: super::ports::SealedVerifierOpener,
    B: super::ports::ExchangeStateBinder,
    E: super::ports::AuthorizationCodeEffect,
    S: super::ports::AuthorizationCodeStage,
{
    async fn reply(
        &self,
        request_bytes: &[u8],
        content_type: ContentType,
    ) -> Result<ExchangeAuthorizationCodeReply, ServiceFault> {
        let caller = match ExchangeCaller::from_subject(self.subject) {
            Ok(caller) => caller,
            Err(ExchangeCallerError::OutsideEndpoint | ExchangeCallerError::Caller(_)) => {
                return Ok(ExchangeAuthorizationCodeReply::of(Err(ExchangeFailure::denied())));
            }
        };
        let request: ExchangeAuthorizationCodeRequest = content_type.decode(request_bytes).map_err(|error| {
            tracing::warn!(subject = self.subject, error = %error, "authorization-code exchange payload does not decode");
            ServiceFault::invalid_argument(format!(
                "authorization-code exchange payload does not decode: {error}"
            ))
        })?;
        let outcome = tokio::time::timeout(EXCHANGE_DEADLINE, self.custody.exchange(&caller, request))
            .await
            .unwrap_or(ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown()));
        let result = match outcome {
            ExchangeOutcome::Staged(staged) => Ok(staged),
            ExchangeOutcome::Failed(failure) => Err(failure),
        };
        Ok(ExchangeAuthorizationCodeReply::of(result))
    }
}

impl<A, J, C, O, V, B, E, S> EndpointHandler for ExchangeAuthorizationCodeAnswer<'_, A, J, C, O, V, B, E, S>
where
    A: super::admission::AuthorizationCodeAdmission,
    J: super::ports::ExchangeJournal,
    C: super::ports::PkceCapsuleConsumer,
    O: super::ports::SealedAuthorizationCodeOpener,
    V: super::ports::SealedVerifierOpener,
    B: super::ports::ExchangeStateBinder,
    E: super::ports::AuthorizationCodeEffect,
    S: super::ports::AuthorizationCodeStage,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await?.encode(content_type) })
    }
}

impl From<AdmissionDenial> for ExchangeFailure {
    fn from(value: AdmissionDenial) -> Self {
        match value {
            AdmissionDenial::Denied => Self::denied(),
            AdmissionDenial::Unavailable => Self::unavailable(),
        }
    }
}
