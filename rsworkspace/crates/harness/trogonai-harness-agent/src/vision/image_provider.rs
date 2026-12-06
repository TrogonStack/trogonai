//! The turn that asks a model to look at images.

use trogonai_harness_contracts::{
    AttemptOwner, ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider,
    StructuredResponseFormat, ToolChoice, VerifiedImages,
};
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_images::VerifiedSnapshot;
use trogonai_harness_text::{Capped, Capping};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{ModelId, ReasoningEffort, ToolUsage};

use crate::gateway_step::{AttemptFailureError, GatewayStep, Watching, stream_gateway_completion};
use crate::observation::ModelPurpose;

pub use crate::vision::constants::IMAGE_MODEL;

/// One question about images, and the shape its answer has to take.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageInspection {
    /// What the model is told it is doing.
    pub system_prompt: String,
    /// What is being asked about the images.
    pub user_prompt: String,
    /// The bytes the prompt shows the model.
    pub images: Vec<VerifiedSnapshot>,
    /// The schema the answer is required to satisfy.
    pub response_format: StructuredResponseFormat,
    /// How much of the answer is worth keeping.
    pub answer_limit_bytes: usize,
}

/// What an inspection came back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    /// The answer, kept up to the limit the inspection set.
    pub answer: Capped,
    /// What the turn spent.
    pub usage: ToolUsage,
}

/// Why an inspection produced no answer.
#[derive(Debug, thiserror::Error)]
pub enum InspectionFailureError {
    /// The caller asked to stop.
    #[error("the inspection was stopped")]
    Cancelled,
    /// The model refused the turn or never answered it.
    #[error("the image model did not answer: {0}")]
    Unavailable(#[source] Box<AttemptFailureError>),
    /// The turn settled without producing anything to read.
    #[error("the image model settled the turn without answering")]
    NoAnswer,
}

/// Former name of [`InspectionFailureError`].
pub type InspectionFailure = InspectionFailureError;

impl InspectionFailureError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Cancelled => "Cancelled",
            Self::Unavailable(_) => "ImageProviderUnavailable",
            Self::NoAnswer => "InvalidProviderResponse",
        }
    }

    fn of(failure: AttemptFailureError) -> Self {
        match failure {
            AttemptFailureError::Cancelled
            | AttemptFailureError::Provider {
                error: ProviderError::Cancelled,
                ..
            } => Self::Cancelled,
            other => Self::Unavailable(Box::new(other)),
        }
    }
}

/// Asks [`IMAGE_MODEL`] what it sees.
///
/// `step` is asked for on behalf of the inspection rather than the conversation,
/// so its model is set to the one actually asked: a caller cannot record the
/// attempt against a model it did not make.
///
/// # Errors
///
/// [`InspectionFailureError`] when the caller stopped, when the model refused or
/// never answered, or when it settled the turn with nothing to read.
pub async fn inspect(
    provider: &dyn StreamProvider,
    inspection: ImageInspection,
    mut step: GatewayStep<'_>,
) -> Result<Inspection, InspectionFailureError> {
    let cancel = step.cancel;
    step.model = IMAGE_MODEL;
    step.purpose = ModelPurpose::Vision;

    let limit = inspection.answer_limit_bytes;
    let request = request_for(inspection);
    let mut streaming = Capping::to(limit);

    let settled = stream_gateway_completion(
        provider,
        request,
        step,
        &mut Watching(|event| {
            if let StreamEvent::Content(chunk) = event {
                streaming.push(&chunk);
            }
        }),
    )
    .await
    .map_err(InspectionFailureError::of)?;

    if cancel.is_cancelled() {
        return Err(InspectionFailureError::Cancelled);
    }

    let usage = ToolUsage {
        input_tokens: settled.completion.usage.input_tokens.unwrap_or(0),
        output_tokens: settled.completion.usage.output_tokens.unwrap_or(0),
        web_search_requests: 0,
    };

    let streamed = streaming.finish();
    if !streamed.is_empty() {
        return Ok(Inspection {
            answer: streamed,
            usage,
        });
    }
    match &settled.completion.content {
        Some(content) => Ok(Inspection {
            answer: Capped::new(content, limit),
            usage,
        }),
        None => Err(InspectionFailureError::NoAnswer),
    }
}

fn request_for(inspection: ImageInspection) -> ProviderRequest {
    let ImageInspection {
        system_prompt,
        user_prompt,
        images,
        response_format,
        ..
    } = inspection;
    let messages = vec![
        Message::System { content: system_prompt },
        Message::User {
            content: user_prompt,
            images: Vec::new(),
        },
    ];
    let prompt_index = messages.len() - 1;
    ProviderRequest {
        model: ModelId::new(IMAGE_MODEL).expect("the image model is a well-formed model id"),
        messages,
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::None,
        options: RequestOptions {
            response_format: Some(response_format),
            retries: AttemptOwner::Transport,
            provider: Capabilities::for_model(IMAGE_MODEL).provider_options(&ReasoningEffort::Auto, false),
            ..RequestOptions::default()
        },
        images: VerifiedImages::attached_to(prompt_index, images),
    }
}

#[cfg(test)]
mod tests;
