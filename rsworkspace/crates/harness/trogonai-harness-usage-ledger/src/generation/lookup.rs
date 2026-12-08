//! Reading the gateway's authoritative account of a generation.
//!
//! What a failed lookup means to a caller is here too, because whether to ask
//! again is decided by the status and nothing else.

pub use crate::generation::constants::{LOOKUP_TIMEOUT, MAX_RESPONSE_BYTES};
use crate::generation::constants::{TEAM_HEADER, TRACE_SCOPE, USER_AGENT};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::Value;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpTransport, ResponseBody};
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_types::{
    GatewayTimestamp, GenerationCost, GenerationId, GenerationRecord, GenerationTokens, ModelId,
};

use crate::generation::provider::{GenerationUsageProvider, LookupError, LookupRequest};
use crate::report::is_reportable_model;
use trogonai_harness_gateway::GatewayEndpoint;
use trogonai_harness_types::HttpStatus;

/// What a usage lookup concluded.
#[derive(Debug, Clone, PartialEq)]
pub enum LookupOutcome {
    /// The gateway answered with an account of the generation.
    Found(Box<GenerationRecord>),
    /// Nothing is wrong; the answer is not ready. Ask again.
    Retry,
    /// The lookup could not be authorized, so the generation stays pending
    /// rather than being written off. Credentials change; the turn does not.
    PreservePending,
    /// The generation will never be accounted for. Stop asking.
    Reject,
}

/// Why a response could not be read as an account of a generation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    /// The body was not the shape a generation record has.
    #[error("response is not a generation record")]
    NotARecord,
    /// The response accounted for a different generation than the one asked for.
    #[error("response accounts for generation {found} and not {asked}")]
    IdentityMismatch {
        /// The generation the caller asked about.
        asked: String,
        /// The generation the gateway answered about.
        found: String,
    },
    /// The model name was empty, too long, or held something other than
    /// printable ASCII.
    #[error("response names a model trogonai will not repeat")]
    UnsafeModel,
}

/// What a caller should do about a status other than 200.
///
/// A missing record is a retry rather than a rejection: the gateway writes the
/// account after the generation finishes, so asking too early is normal.
#[must_use]
pub fn classify_status(status: HttpStatus) -> LookupOutcome {
    match status.code() {
        404 | 408 | 425 | 429 => LookupOutcome::Retry,
        401 | 403 => LookupOutcome::PreservePending,
        code if code >= 500 => LookupOutcome::Retry,
        _ => LookupOutcome::Reject,
    }
}

/// Reads a `GET /v1/generation` body as the account of `asked`.
///
/// Here that is unreachable: a [`GenerationId`] cannot be built from something the gateway
/// would not recognize.
///
/// # Errors
///
/// [`RecordError`] when the body is not a record, accounts for another generation, or names a
/// model the runtime will not repeat.
pub fn parse_generation_record(body: &str, asked: &GenerationId) -> Result<GenerationRecord, RecordError> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| RecordError::NotARecord)?;
    let data = parsed.get("data").ok_or(RecordError::NotARecord)?;
    if !data.is_object() {
        return Err(RecordError::NotARecord);
    }

    let id = string_field(data, "id")?;
    let id = GenerationId::parse(id).map_err(|_| RecordError::NotARecord)?;
    if &id != asked {
        return Err(RecordError::IdentityMismatch {
            asked: asked.as_str().to_owned(),
            found: id.as_str().to_owned(),
        });
    }

    let model = safe_model(string_field(data, "model")?)?;
    let created_at = GatewayTimestamp::parse(string_field(data, "created_at")?).map_err(|_| RecordError::NotARecord)?;
    let cost = GenerationCost::new(non_negative_number(data, "total_cost")?).ok_or(RecordError::NotARecord)?;

    let tokens = GenerationTokens::new(
        count(data, "native_tokens_prompt")?,
        count(data, "native_tokens_completion")?,
        count(data, "native_tokens_cached")?,
        count(data, "native_tokens_cache_creation")?,
        optional_count(data, "native_tokens_reasoning")?,
    )
    .ok_or(RecordError::NotARecord)?;

    Ok(GenerationRecord {
        id,
        created_at,
        model,
        cost,
        tokens,
        billable_web_search_calls: count(data, "billable_web_search_calls")?,
    })
}

/// Asks a gateway over `transport` what a generation actually cost.
///
/// The credential, the team and the origin come from the request rather than
/// from here, because a session that ran under one account can be reconciled
/// long after the runtime is configured for another, and the account that ran the
/// generation is the only one that can be asked about it.
#[derive(Debug)]
pub struct GatewayGenerationUsage<T> {
    transport: T,
    tracer: Tracer,
}

impl<T> GatewayGenerationUsage<T> {
    /// Builds a provider that asks over `transport`.
    #[must_use]
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            tracer: Tracer::disabled(),
        }
    }

    /// Reports what each lookup concluded.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }
}

#[async_trait]
impl<T: HttpTransport> GenerationUsageProvider for GatewayGenerationUsage<T> {
    async fn lookup(&self, request: LookupRequest<'_>) -> Result<LookupOutcome, LookupError> {
        let Some(endpoint) = GatewayEndpoint::from_trusted(request.origin) else {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "generation usage lookup refused reason=untrusted_origin"
            );
            return Ok(LookupOutcome::Reject);
        };

        let mut http = HttpRequest::get(endpoint.generation_url(request.generation))
            .header("user-agent", USER_AGENT)
            .header("authorization", format!("Bearer {}", request.credential.expose()));
        if let Some(team) = request.team {
            http = http.header(TEAM_HEADER, team.as_str());
        }

        let response = match self.transport.send(http).await {
            Ok(response) => response,
            Err(HttpError::Cancelled) => return Err(LookupError::Cancelled),
            Err(error) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "generation usage lookup failed reason={error}"
                );
                return Err(LookupError::Unavailable);
            }
        };

        let status = HttpStatus::new(response.status);
        if !status.is_ok() {
            let outcome = classify_status(status);
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "generation usage lookup status={} outcome={}",
                status.code(),
                outcome_label(&outcome)
            );
            return Ok(outcome);
        }

        let body = match read_body(response.body, MAX_RESPONSE_BYTES).await {
            Ok(body) => body,
            Err(HttpError::Cancelled) => return Err(LookupError::Cancelled),
            Err(error) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "generation usage lookup failed reason={error}"
                );
                return Err(LookupError::Unavailable);
            }
        };

        match parse_generation_record(&body, request.generation) {
            Ok(record) => Ok(LookupOutcome::Found(Box::new(record))),
            Err(error) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "generation usage response rejected reason={error}"
                );
                Ok(LookupOutcome::Reject)
            }
        }
    }
}

/// Reads a whole body, refusing one that will not fit.
async fn read_body(mut body: ResponseBody, limit: usize) -> Result<String, HttpError> {
    let mut collected: Vec<u8> = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if collected.len() + chunk.len() > limit {
            return Err(HttpError::Transport {
                message: "the gateway answered with more than trogonai will read".to_owned(),
                possibly_delivered: false,
            });
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

/// Names an outcome the way a trace line does.
const fn outcome_label(outcome: &LookupOutcome) -> &'static str {
    match outcome {
        LookupOutcome::Found(_) => "found",
        LookupOutcome::Retry => "retry",
        LookupOutcome::PreservePending => "preserve_pending",
        LookupOutcome::Reject => "reject",
    }
}

/// A model name the runtime is willing to repeat.
///
/// Printable ASCII only, which excludes the newlines and escape sequences a
/// response could otherwise smuggle into a terminal, and excludes a space so the
/// name cannot be read as two names.
fn safe_model(raw: &str) -> Result<ModelId, RecordError> {
    ModelId::new(raw)
        .ok()
        .filter(is_reportable_model)
        .ok_or(RecordError::UnsafeModel)
}

fn string_field<'a>(data: &'a Value, key: &str) -> Result<&'a str, RecordError> {
    data.get(key).and_then(Value::as_str).ok_or(RecordError::NotARecord)
}

fn non_negative_number(data: &Value, key: &str) -> Result<f64, RecordError> {
    data.get(key)
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
        .ok_or(RecordError::NotARecord)
}

fn count(data: &Value, key: &str) -> Result<u64, RecordError> {
    data.get(key).and_then(Value::as_u64).ok_or(RecordError::NotARecord)
}

fn optional_count(data: &Value, key: &str) -> Result<Option<u64>, RecordError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => count(data, key).map(Some),
    }
}

#[cfg(test)]
mod tests;
