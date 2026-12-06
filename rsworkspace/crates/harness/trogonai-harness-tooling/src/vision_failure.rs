//! What a vision call reports when an approved path could not be read.

use trogonai_harness_contracts::failure::{Detail, ExecutionFailure};
use trogonai_harness_types::ToolName;

mod constants;
pub use constants::IMAGE_PREPARATION_FAILED_NOTICE;

/// Why an approved vision path could not be captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VisionPathCaptureError {
    /// The caller asked to stop.
    #[error("cancelled")]
    Cancelled,
    /// The operation timed out.
    #[error("timed out")]
    TimedOut,
    /// The image could not be prepared for upload.
    #[error("image preparation failed")]
    ImagePreparationFailed,
    /// The image is larger than a turn will carry.
    #[error("image too large")]
    ImageTooLarge,
    /// The path could not be read.
    #[error("image unreadable")]
    ImageUnreadable,
    /// What is at the path is no longer what permission decided about.
    #[error("image target changed")]
    ImageTargetChanged,
    /// Any other capture failure.
    #[error("vision path capture failed")]
    Other,
}

impl VisionPathCaptureError {
    /// The token this is reported to the model under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cancelled => "Cancelled",
            Self::TimedOut => "TimedOut",
            Self::ImagePreparationFailed => "ImagePreparationFailed",
            Self::ImageTooLarge => "ImageTooLarge",
            Self::ImageUnreadable => "ImageUnreadable",
            Self::ImageTargetChanged => "ImageTargetChanged",
            Self::Other => "VisionPathCaptureFailed",
        }
    }

    const fn is_operational(self) -> bool {
        matches!(self, Self::Cancelled | Self::TimedOut)
    }
}

/// JSON failure body for a path Vision could not load.
#[must_use]
pub fn vision_path_failure(error: VisionPathCaptureError) -> VisionPathFailureResult {
    let body = ExecutionFailure::new(
        ToolName::new("vision").expect("a static tool name"),
        "Vision could not load an approved image path.",
    )
    .with_detail(Detail::text("error", error.label()))
    .suggesting("Use an existing supported image under 20 MiB, or choose another image.")
    .to_json();
    VisionPathFailureResult {
        status_detail: error.label().to_owned(),
        model_output: body,
    }
}

/// JSON failure body for a path Vision could not prepare.
#[must_use]
pub fn vision_path_image_preparation_failure() -> VisionPathFailureResult {
    let body = ExecutionFailure::new(
        ToolName::new("vision").expect("a static tool name"),
        "Vision could not prepare an approved image path.",
    )
    .with_detail(Detail::text("error", "ImagePreparationFailed"))
    .suggesting(IMAGE_PREPARATION_FAILED_NOTICE)
    .to_json();
    VisionPathFailureResult {
        status_detail: "ImagePreparationFailed".to_owned(),
        model_output: body,
    }
}

/// What a vision path failure carries back to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionPathFailureResult {
    /// Token naming the failure for status rendering.
    pub status_detail: String,
    /// JSON body the model reads.
    pub model_output: String,
}

/// Operational errors propagate; semantic capture failures become model-facing bodies.
pub fn vision_path_preparation_failure(
    error: VisionPathCaptureError,
) -> Result<VisionPathFailureResult, VisionPathCaptureError> {
    if error.is_operational() {
        return Err(error);
    }
    Ok(if matches!(error, VisionPathCaptureError::ImagePreparationFailed) {
        vision_path_image_preparation_failure()
    } else {
        vision_path_failure(error)
    })
}

#[cfg(test)]
mod tests;
