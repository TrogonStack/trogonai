//! A Vision call run on the authority it was admitted under.
//!
//! A path never reaches the executor. Each authorized target is read into an
//! attachment first, and the call is rewritten to name those attachments by
//! catalog id, so the half of the system that talks to the image model only
//! ever sees ids.

use trogonai_harness_contracts::{Detail, ExecutionFailure, StreamProvider};
use trogonai_harness_tooling::command_admission::{ToolExecutionAuthority, VisionPathExecutionTarget};
use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::ImageAttachment;

use crate::gateway_step::TurnAccounting;
use crate::tool_contracts::ToolExecutionResult;
use crate::vision::executor::{VisionAbortedError, VisionRuntime, execute_request};
use crate::vision::request::{VisionRequest, VisionSource};

/// Why an authorized image path could not be read into an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BoundCaptureError {
    /// The caller asked to stop.
    #[error("the vision call was stopped")]
    Cancelled,
    /// What is at the path is no longer what permission was decided about.
    #[error("the image at the approved path is no longer the one that was approved")]
    TargetChanged,
    /// The path could not be read.
    #[error("the approved image path could not be read")]
    Unreadable,
    /// The image is larger than a turn will carry.
    #[error("the approved image is larger than a turn will carry")]
    TooLarge,
}

impl BoundCaptureError {
    /// The token this is reported to the model under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cancelled => "Cancelled",
            Self::TargetChanged => "ImageTargetChanged",
            Self::Unreadable => "ImageUnreadable",
            Self::TooLarge => "ImageTooLarge",
        }
    }
}

/// How an approved path becomes an image the turn can carry.
///
/// It is a seam here so a vision call that names paths can be run, and tested, without waiting
/// on it: where the snapshot of an approved file is kept is that unit's business, and nothing
/// above needs to know.
pub trait BoundImageCapture {
    /// Reads `target` into an attachment carrying catalog id `image_id`.
    ///
    /// # Errors
    ///
    /// [`BoundCaptureError`] when the file is not the one that was approved,
    /// cannot be read, or is too large, and when the caller asked to stop.
    fn capture(
        &self,
        target: &VisionPathExecutionTarget,
        image_id: usize,
    ) -> Result<ImageAttachment, BoundCaptureError>;

    /// Throws away everything read for a call that has ended.
    fn discard(&self, images: &[ImageAttachment]);
}

/// Where a Vision call's images come from.
pub struct VisionImages<'a> {
    /// The images this turn has already authorized, addressed by catalog id.
    pub authorized: &'a [ImageAttachment],
    /// How an approved path is read into one.
    pub capture: &'a dyn BoundImageCapture,
}

/// Why a Vision call produced no result.
#[derive(Debug, thiserror::Error)]
pub enum VisionCallError {
    /// The call asks for something the authority it was admitted under does not
    /// cover.
    #[error("the vision call is not covered by the authority it was admitted under")]
    Unauthorized,
    /// The call itself did not finish.
    #[error(transparent)]
    Aborted(#[from] VisionAbortedError),
}

/// Runs an admitted Vision call.
///
/// # Errors
///
/// [`VisionCallError`] when the request and the authority disagree, or when the
/// call was stopped. An image that could not be read is not an error: it comes
/// back as a failure the model is shown.
pub async fn run_vision_call(
    request: &VisionRequest,
    authority: &ToolExecutionAuthority<'_>,
    provider: &dyn StreamProvider,
    images: &VisionImages<'_>,
    runtime: &VisionRuntime<'_>,
    accounting: &mut TurnAccounting<'_>,
) -> Result<ToolExecutionResult, VisionCallError> {
    match &request.source {
        VisionSource::ImageIds(_) => {
            if !matches!(authority, ToolExecutionAuthority::Ordinary) {
                return Err(VisionCallError::Unauthorized);
            }
            Ok(execute_request(provider, request, images.authorized, runtime, accounting).await?)
        }
        VisionSource::Paths(paths) => {
            let ToolExecutionAuthority::VisionPaths(approved) = authority else {
                return Err(VisionCallError::Unauthorized);
            };
            if paths.len() != approved.targets.len() {
                return Err(VisionCallError::Unauthorized);
            }
            run_approved_paths(request, &approved.targets, provider, images, runtime, accounting).await
        }
    }
}

/// Everything read for one call, thrown away when the call ends.
struct Captured<'a> {
    images: Vec<ImageAttachment>,
    capture: &'a dyn BoundImageCapture,
}

impl Drop for Captured<'_> {
    fn drop(&mut self) {
        self.capture.discard(&self.images);
    }
}

/// Reads every approved path and runs the call against what was read.
async fn run_approved_paths(
    request: &VisionRequest,
    approved: &[VisionPathExecutionTarget],
    provider: &dyn StreamProvider,
    images: &VisionImages<'_>,
    runtime: &VisionRuntime<'_>,
    accounting: &mut TurnAccounting<'_>,
) -> Result<ToolExecutionResult, VisionCallError> {
    let mut captured = Captured {
        images: Vec::with_capacity(approved.len()),
        capture: images.capture,
    };
    for (index, target) in approved.iter().enumerate() {
        match images.capture.capture(target, index + 1) {
            Ok(image) => captured.images.push(image),
            Err(error) => return preparation_failure(error),
        }
    }

    let by_id = VisionRequest {
        source: VisionSource::ImageIds((1..=captured.images.len()).collect()),
        focus: request.focus.clone(),
    };
    Ok(execute_request(provider, &by_id, &captured.images, runtime, accounting).await?)
}

/// What a call reports when an approved path could not be read.
fn preparation_failure(error: BoundCaptureError) -> Result<ToolExecutionResult, VisionCallError> {
    match error {
        BoundCaptureError::Cancelled => Err(VisionCallError::Aborted(VisionAbortedError::Cancelled)),
        readable => Ok(path_failure(readable)),
    }
}

/// The failure body for an approved path Vision could not load.
///
/// The body names what went wrong and never the path it went wrong at.
fn path_failure(error: BoundCaptureError) -> ToolExecutionResult {
    let body = ExecutionFailure::new(
        const { ToolName::from_static(crate::constants::VISION_TOOL_NAME) },
        "Vision could not load an approved image path.",
    )
    .with_detail(Detail::text("error", error.label()))
    .suggesting("Use an existing supported image under 20 MiB, or choose another image.")
    .to_json();
    ToolExecutionResult {
        status_detail: Some(error.label().to_owned()),
        ..ToolExecutionResult::failure(body)
    }
}

#[cfg(test)]
mod tests;
