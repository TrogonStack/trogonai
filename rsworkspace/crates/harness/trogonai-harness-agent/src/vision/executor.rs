//! A Vision call, from arguments to evidence.

use serde_json::Value;
use trogonai_harness_config::{EMERGENCY_CEILING_BYTES, Resolved};
use trogonai_harness_contracts::{StreamProvider, StructuredResponseFormat};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_images::{SnapshotLoader, VerifiedSnapshot, resolve_authorized_images};
use trogonai_harness_types::ToolUsage;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};

use crate::gateway_step::TurnAccounting;
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use crate::vision::image_provider::{IMAGE_MODEL, ImageInspection, InspectionFailureError, inspect};
use crate::vision::pending::VisionBatches;
use crate::vision::request::{VisionRequest, VisionRequestError, parse_vision_request};
use crate::vision::result::{
    FailureCode, ImageOutcome, OutputLimit, PROVIDER_RESPONSE_FORMAT_DESCRIPTION, PROVIDER_RESPONSE_FORMAT_NAME,
    VisionFailure, VisionImageResult, VisionResult, VisionResultError, build_provider_response_schema,
    merge_vision_results, parse_vision_provider_result, stringify_vision_result,
};

pub use crate::vision::constants::{OUTAGE_SYSTEM_NOTICE, OUTAGE_TIP};
use crate::vision::constants::{SYSTEM_PROMPT, VISION_TRACE_SCOPE};
use std::fmt::Write as _;

/// Why a Vision call produced no result at all.
///
/// Every other way a Vision call can go wrong is a verdict about an image, and
/// travels back as a record. These two are the call itself failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VisionAbortedError {
    /// The caller asked to stop.
    #[error("the vision call was stopped")]
    Cancelled,
    /// The records could not be assembled into a result.
    #[error("the vision result could not be assembled: {0}")]
    Unassembled(#[from] VisionResultError),
}

/// Former name of [`VisionAbortedError`].
pub type VisionAborted = VisionAbortedError;

/// What a Vision call reads images and writes traces through.
pub struct VisionRuntime<'a> {
    /// Where a verified snapshot is read from.
    pub loader: &'a dyn SnapshotLoader,
    /// Where the call's traces go.
    pub tracer: &'a Tracer,
    /// Which turn and step the traces belong to.
    pub trace_context: TraceContext,
    /// How much evidence the turn is willing to carry.
    pub output_limit: Resolved,
}

/// Runs a Vision call written as tool arguments.
///
/// # Errors
///
/// [`VisionAbortedError`] when the caller stopped the call, or when the records it
/// gathered do not assemble into a result.
pub async fn execute(
    provider: &dyn StreamProvider,
    args_json: &str,
    authorized_catalog: &[ImageAttachment],
    runtime: &VisionRuntime<'_>,
    accounting: &mut TurnAccounting<'_>,
) -> Result<ToolExecutionResult, VisionAbortedError> {
    match parse_vision_request(args_json) {
        Ok(request) => execute_request(provider, &request, authorized_catalog, runtime, accounting).await,
        Err(error) => Ok(rejected(error)),
    }
}

/// Runs a Vision call that has already been read.
///
/// # Errors
///
/// [`VisionAbortedError`] when the caller stopped the call, or when the records it
/// gathered do not assemble into a result.
pub async fn execute_request(
    provider: &dyn StreamProvider,
    request: &VisionRequest,
    authorized_catalog: &[ImageAttachment],
    runtime: &VisionRuntime<'_>,
    accounting: &mut TurnAccounting<'_>,
) -> Result<ToolExecutionResult, VisionAbortedError> {
    let Some(image_ids) = request.image_ids() else {
        return Ok(rejected(VisionRequestError::InvalidVisionRequest));
    };
    let authorized = match resolve_authorized_images(authorized_catalog, image_ids) {
        Ok(authorized) => authorized,
        Err(error) => return Ok(rejected_by(error.label())),
    };

    let mut records: Vec<VisionImageResult> = Vec::with_capacity(image_ids.len());
    let mut total_usage = ToolUsage::default();
    let mut batch_start = 0;

    for ids in VisionBatches::new(image_ids) {
        if accounting.cancel.is_cancelled() {
            return Err(VisionAbortedError::Cancelled);
        }
        let pointers = &authorized[batch_start..batch_start + ids.len()];
        batch_start += ids.len();

        let mut healthy = Vec::with_capacity(ids.len());
        for (&image_id, image) in ids.iter().zip(pointers) {
            if accounting.cancel.is_cancelled() {
                return Err(VisionAbortedError::Cancelled);
            }
            match runtime.loader.load(image) {
                Ok(snapshot) => healthy.push(HealthyImage {
                    image_id,
                    media_type: image.media_type.clone(),
                    snapshot,
                }),
                Err(unreadable) => {
                    let reason = unreadable.label();
                    trace_event!(
                        runtime.tracer,
                        VISION_TRACE_SCOPE,
                        "vision_image_unavailable",
                        runtime.trace_context,
                        "image_id={image_id} reason={reason}"
                    );
                    records.push(failed(image_id, VisionFailure::ImageUnavailable));
                }
            }
        }
        if healthy.is_empty() {
            continue;
        }

        let batch = Batch::of(&request.focus, &healthy);
        let mut attempt = run_batch_attempt(provider, &batch, runtime, accounting, &mut total_usage).await?;
        if attempt.retryable() {
            let reason = attempt.label();
            let batch_ids = &batch.ids;
            trace_event!(
                runtime.tracer,
                VISION_TRACE_SCOPE,
                "vision_provider_retry",
                runtime.trace_context,
                "reason={reason} attempt=2 batch_ids={batch_ids:?}"
            );
            attempt = run_batch_attempt(provider, &batch, runtime, accounting, &mut total_usage).await?;
        }
        match attempt {
            BatchAttempt::Parsed(parsed) => records.extend(parsed.images),
            BatchAttempt::InvalidResponse => {
                append_batch_failures(&mut records, &batch.ids, VisionFailure::ProviderResponseInvalid);
            }
            BatchAttempt::OutputLimitExceeded(limit) => {
                append_batch_failures(&mut records, &batch.ids, VisionFailure::OutputLimitExceeded(limit));
            }
            BatchAttempt::Unavailable => {
                append_batch_failures(&mut records, &batch.ids, VisionFailure::VisionUnavailable);
            }
        }
    }

    let merged = merge_vision_results(image_ids, &records)?;
    let model_output = stringify_vision_result(&merged)?;
    let any_success = has_success(&merged.images);
    let unavailable = !any_success && all_unavailable(&merged.images);
    Ok(ToolExecutionResult {
        status: if any_success {
            ToolExecutionStatus::Success
        } else {
            ToolExecutionStatus::Failure
        },
        status_detail: total_failure_status_detail(&merged.images).map(str::to_owned),
        system_notice: unavailable.then(|| OUTAGE_SYSTEM_NOTICE.to_owned()),
        interactive_notice: unavailable.then(|| SemanticNotice::new("vision", NoticeTone::Error, OUTAGE_TIP)),
        inner_usage: (total_usage.input_tokens > 0 || total_usage.output_tokens > 0).then_some(total_usage),
        ..ToolExecutionResult::success(model_output)
    })
}

/// One image that was read, with what the prompt says about it.
struct HealthyImage {
    image_id: usize,
    media_type: String,
    snapshot: VerifiedSnapshot,
}

/// One batch, as every attempt at it is sent.
///
/// An attempt sends what was verified rather than what was named, so a retry
/// never reopens a path and never re-authorizes an image.
struct Batch {
    ids: Vec<usize>,
    user_prompt: String,
    schema: Value,
    snapshots: Vec<VerifiedSnapshot>,
}

impl Batch {
    fn of(focus: &str, healthy: &[HealthyImage]) -> Self {
        let mut user_prompt = format!("Focus:\n{focus}\n\nRequested images:\n");
        for image in healthy {
            let (image_id, media_type) = (image.image_id, &image.media_type);
            let _ = writeln!(user_prompt, "- image_id={image_id} media_type={media_type}");
        }
        #[expect(
            clippy::expect_used,
            reason = "a batch holds between one image and the batch maximum"
        )]
        let schema = build_provider_response_schema(healthy.len())
            .expect("a batch holds between one image and the batch maximum");
        Self {
            ids: healthy.iter().map(|image| image.image_id).collect(),
            user_prompt,
            schema,
            snapshots: healthy.iter().map(|image| image.snapshot.clone()).collect(),
        }
    }
}

/// What came of one round trip for one batch.
enum BatchAttempt {
    /// The provider answered with a Vision result about this batch.
    Parsed(VisionResult),
    /// The provider answered, and the answer was not one.
    InvalidResponse,
    /// The provider did not answer.
    Unavailable,
    /// The answer came to more than the turn's budget.
    OutputLimitExceeded(OutputLimit),
}

impl BatchAttempt {
    /// Only a structurally invalid answer earns the one retry.
    ///
    /// An outage and an over-budget answer are the provider's final word, and a
    /// parsed result is already final even when its records report failures.
    const fn retryable(&self) -> bool {
        matches!(self, Self::InvalidResponse)
    }

    const fn label(&self) -> &'static str {
        match self {
            Self::Parsed(_) => "parsed",
            Self::InvalidResponse => "invalid_response",
            Self::Unavailable => "unavailable",
            Self::OutputLimitExceeded(_) => "output_limit_exceeded",
        }
    }
}

async fn run_batch_attempt(
    provider: &dyn StreamProvider,
    batch: &Batch,
    runtime: &VisionRuntime<'_>,
    accounting: &mut TurnAccounting<'_>,
    total_usage: &mut ToolUsage,
) -> Result<BatchAttempt, VisionAbortedError> {
    let output_limit_bytes = runtime.output_limit.effective_bytes();
    let batch_ids = &batch.ids;
    let inspection = ImageInspection {
        system_prompt: SYSTEM_PROMPT.to_owned(),
        user_prompt: batch.user_prompt.clone(),
        images: batch.snapshots.clone(),
        response_format: StructuredResponseFormat {
            name: PROVIDER_RESPONSE_FORMAT_NAME.to_owned(),
            description: PROVIDER_RESPONSE_FORMAT_DESCRIPTION.to_owned(),
            schema: batch.schema.clone(),
        },
        answer_limit_bytes: output_limit_bytes.saturating_add(1).min(EMERGENCY_CEILING_BYTES),
    };

    let step = accounting.step(IMAGE_MODEL);
    let inspected = match inspect(provider, inspection, step).await {
        Ok(inspected) => inspected,
        Err(InspectionFailureError::Cancelled) => return Err(VisionAbortedError::Cancelled),
        Err(failure) => {
            let reason = failure.label();
            let (event, attempt) = match failure {
                InspectionFailureError::NoAnswer => ("vision_provider_response_invalid", BatchAttempt::InvalidResponse),
                _ => ("vision_provider_unavailable", BatchAttempt::Unavailable),
            };
            trace_event!(
                runtime.tracer,
                VISION_TRACE_SCOPE,
                event,
                runtime.trace_context,
                "reason={reason} batch_ids={batch_ids:?}"
            );
            return Ok(attempt);
        }
    };
    *total_usage = total_usage.saturating_add(inspected.usage);

    let observed_bytes = inspected.answer.total_bytes();
    if observed_bytes > output_limit_bytes {
        trace_event!(
            runtime.tracer,
            VISION_TRACE_SCOPE,
            "vision_output_limit_exceeded",
            runtime.trace_context,
            "observed_bytes={observed_bytes} configured_bytes={output_limit_bytes} batch_ids={batch_ids:?}"
        );
        return Ok(BatchAttempt::OutputLimitExceeded(OutputLimit {
            observed_bytes,
            configured_bytes: output_limit_bytes,
        }));
    }

    let reason = match parse_vision_provider_result(inspected.answer.text(), output_limit_bytes) {
        Ok(parsed) if provider_records_authorized_for_batch(&parsed.images, batch_ids) => {
            return Ok(BatchAttempt::Parsed(parsed));
        }
        Ok(_) => "unauthorized_image_id",
        Err(error) => error.label(),
    };
    trace_event!(
        runtime.tracer,
        VISION_TRACE_SCOPE,
        "vision_provider_response_invalid",
        runtime.trace_context,
        "reason={reason} batch_ids={batch_ids:?}"
    );
    Ok(BatchAttempt::InvalidResponse)
}

fn rejected(error: VisionRequestError) -> ToolExecutionResult {
    rejected_by(&format!("{}. {}", error.label(), error.correction()))
}

fn rejected_by(reason: &str) -> ToolExecutionResult {
    ToolExecutionResult::failure(format!("Vision request rejected before image access: {reason}"))
}

const fn failed(image_id: usize, failure: VisionFailure) -> VisionImageResult {
    VisionImageResult {
        image_id,
        outcome: ImageOutcome::Failed(failure),
    }
}

fn append_batch_failures(records: &mut Vec<VisionImageResult>, image_ids: &[usize], failure: VisionFailure) {
    records.extend(image_ids.iter().map(|&image_id| failed(image_id, failure)));
}

fn provider_records_authorized_for_batch(records: &[VisionImageResult], image_ids: &[usize]) -> bool {
    records.iter().all(|record| image_ids.contains(&record.image_id))
}

fn has_success(records: &[VisionImageResult]) -> bool {
    records
        .iter()
        .any(|record| matches!(record.outcome, ImageOutcome::Ok(_)))
}

fn all_unavailable(records: &[VisionImageResult]) -> bool {
    !records.is_empty()
        && records.iter().all(|record| match record.outcome {
            ImageOutcome::Ok(_) => false,
            ImageOutcome::Failed(failure) => failure.code() == FailureCode::VisionUnavailable,
        })
}

fn total_failure_status_detail(records: &[VisionImageResult]) -> Option<&'static str> {
    if records.is_empty() {
        return Some("Vision produced no image results");
    }
    let mut uniform_code: Option<FailureCode> = None;
    for record in records {
        let ImageOutcome::Failed(failure) = record.outcome else {
            return None;
        };
        let code = failure.code();
        match uniform_code {
            Some(expected) if code != expected => {
                return Some("some images were unavailable and the remaining Vision requests failed");
            }
            Some(_) => {}
            None => uniform_code = Some(code),
        }
    }
    Some(match uniform_code? {
        FailureCode::ImageUnavailable => "requested images were unavailable or failed verification",
        FailureCode::ProviderResponseInvalid => "provider response stayed invalid after one retry",
        FailureCode::OutputLimitExceeded => "response exceeded the configured output budget",
        FailureCode::VisionUnavailable => "Vision is unavailable right now",
        FailureCode::MissingProviderRecord => "provider omitted every requested image",
    })
}

#[cfg(test)]
mod tests;
