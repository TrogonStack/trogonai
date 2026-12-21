//! The contract a Vision call is held to, on both sides of the provider.
//!
//! A Vision call names images and a focus; a Vision result carries evidence
//! and nothing else. What holds the two apart is that neither side is allowed
//! to carry a filesystem path back to the model: text refers to an image by
//! its catalog id, and the id is only meaningful inside the turn that assigned
//! it. Everything here exists to keep a path from leaking through that seam,
//! and to keep a provider's answer from being trusted further than it was
//! checked.

pub mod attempt;
pub mod call;
mod constants;
pub mod executor;
pub mod image_provider;
pub mod pending;
pub mod projection;
pub mod result;
pub mod tool;

pub use trogonai_harness_tooling::vision_request as request;

pub use attempt::{VisionRefusal, append_authorized_vision_attempt_ids, vision_call_uses_paths};
pub use call::{BoundCaptureError, BoundImageCapture, VisionCallError, VisionImages, run_vision_call};
pub use executor::{OUTAGE_SYSTEM_NOTICE, OUTAGE_TIP, VisionAbortedError, VisionRuntime, execute, execute_request};
pub use image_provider::{IMAGE_MODEL, ImageInspection, Inspection, InspectionFailureError, inspect};
pub use pending::{
    PendingImageTransition, PendingTransitionDisposition, VisionAttempt, VisionBatches, VisionGate, VisionRoute,
    transition_pending_images,
};
pub use projection::{
    ProjectTextOnlyError, ProjectedRequest, ProjectionError, RequestProjectionError, RequestProjectionInput,
    project_image_references, project_native_messages, project_request, project_text_only_messages,
};
pub use result::{
    FailureCode, ImageEvidence, ImageOutcome, MAX_PROVIDER_IMAGES_PER_BATCH, NATIVE_ROUTE_UNAVAILABLE_MESSAGE,
    OutputLimit, PROVIDER_RESPONSE_FORMAT_DESCRIPTION, PROVIDER_RESPONSE_FORMAT_NAME, VisionFailure, VisionImageResult,
    VisionResult, VisionResultError, VisionSchemaError, build_provider_response_schema, merge_vision_results,
    parse_vision_provider_result, stringify_vision_result,
};
pub use tool::{NO_VISION_RUNTIME, VisionProvider, VisionTool};
pub use trogonai_harness_tooling::vision_request::{
    MAX_FOCUS_BYTES, VisionRequest, VisionRequestError, VisionSource, parse_vision_request,
};
