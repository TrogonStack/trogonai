//! Reading a vision call the model made, to see which images it settled.
//!
//! A turn that is waiting on images needs to know which of them the model has
//! actually looked at. Only a call the runtime itself will run counts, and only for ids
//! the turn's own catalog authorizes: a call naming paths, or naming an image
//! the catalog does not hold, settles nothing.

use trogonai_harness_contracts::VisionMode;
use trogonai_harness_contracts::failure::ExecutionFailure;
use trogonai_harness_images::resolve_authorized_images;
use trogonai_harness_types::{ImageAttachment, Provenance, ToolCall};

use super::pending::VisionRoute;
use super::request::parse_vision_request;
use super::result::NATIVE_ROUTE_UNAVAILABLE_MESSAGE;
use crate::lifecycle::{PreparedToolBlockKind, PreparedToolCall};

use crate::vision::constants::VISION_TOOL_NAME;

/// Records the ids a vision call settled, reporting whether it was one.
///
/// Ids already recorded are not recorded twice, so a model that asks about the
/// same image in two calls does not make the turn think it is waiting on fewer
/// images than it is.
pub fn append_authorized_vision_attempt_ids(
    settled_ids: &mut Vec<usize>,
    call: &ToolCall,
    catalog: &[ImageAttachment],
) -> bool {
    if call.name.as_str() != VISION_TOOL_NAME
        || !call.arguments_are_wellformed()
        || call.provenance != Provenance::Local
    {
        return false;
    }
    let Ok(request) = parse_vision_request(&call.arguments_json) else {
        return false;
    };
    let Some(image_ids) = request.image_ids() else {
        return false;
    };
    if resolve_authorized_images(catalog, image_ids).is_err() {
        return false;
    }

    for image_id in image_ids {
        if !settled_ids.contains(image_id) {
            settled_ids.push(*image_id);
        }
    }
    true
}

/// Whether a vision call names paths rather than catalog ids.
#[must_use]
pub fn vision_call_uses_paths(call: &ToolCall) -> bool {
    parse_vision_request(&call.arguments_json).is_ok_and(|request| request.paths().is_some())
}

/// Why a call is refused for a reason about images, before it reaches a handler.
///
/// Both refusals are decided from the turn's own vision state rather than from
/// anything the call carries, so they are settled together here and the
/// lifecycle is never asked about a call that was never going to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionRefusal {
    /// Something other than Vision was called while images were still pending.
    OnlyVisionMayRun,
    /// Vision was called by path on a route that hands the provider the bytes.
    RouteCannotAnswer,
}

impl VisionRefusal {
    /// Whether this turn refuses the call before running it.
    #[must_use]
    pub fn of(call: &ToolCall, mode: VisionMode, route: VisionRoute) -> Option<Self> {
        let is_vision = call.name.as_str() == VISION_TOOL_NAME;
        if mode == VisionMode::Required && !is_vision {
            return Some(Self::OnlyVisionMayRun);
        }
        (is_vision && route != VisionRoute::TextOnly && !vision_call_uses_paths(call))
            .then_some(Self::RouteCannotAnswer)
    }

    /// The kind the turn loop branches on.
    #[must_use]
    pub const fn kind(self) -> PreparedToolBlockKind {
        match self {
            Self::OnlyVisionMayRun => PreparedToolBlockKind::RequiredVision,
            Self::RouteCannotAnswer => PreparedToolBlockKind::RouteUnavailable,
        }
    }

    /// The refused call, carrying the body the model is shown in place of output.
    #[must_use]
    pub fn refusing(self, call: ToolCall) -> PreparedToolCall {
        let (message, suggestion) = match self {
            Self::OnlyVisionMayRun => (
                "Only Vision can be called while attached images are pending.",
                "Call Vision for the pending images before using other tools.",
            ),
            Self::RouteCannotAnswer => (
                NATIVE_ROUTE_UNAVAILABLE_MESSAGE,
                "Continue using the model's native image input without Vision.",
            ),
        };
        let model_output = ExecutionFailure::new(call.name.clone(), message)
            .suggesting(suggestion)
            .to_json();
        PreparedToolCall::blocked(call, self.kind(), model_output)
    }
}

#[cfg(test)]
mod tests;
