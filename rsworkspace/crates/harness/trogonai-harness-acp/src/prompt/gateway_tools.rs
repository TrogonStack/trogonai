//! The tools one turn shows the provider, and the guidance they contribute.

use trogonai_harness_permissions::projection::RuleProjection;
use trogonai_harness_tooling::Advertisement;
use trogonai_harness_tooling::registry::Registry;

use crate::prompt_seam::PromptHandles;

/// The tool guidance a turn's system preamble carries.
///
/// The tool schemas themselves are not carried here: each provider request
/// draws its tool list from [`tool_advertisement`] when it is built.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatewayToolProjection {
    /// Prose the advertised tools contributed, already joined.
    pub custom_tool_guidance: String,
}

/// What this session's host and permission policy let `registry` offer.
///
/// The one projection both the preamble and the request's tool list are drawn
/// from, so the two cannot disagree about what the model may call.
#[must_use]
pub fn tool_advertisement<Transport>(handles: &PromptHandles<Transport>, registry: &Registry) -> Advertisement {
    let settings = handles.session.settings();
    let policy = RuleProjection::new(settings.permission_rules.clone());
    registry.advertise(&handles.host.platform, &policy, settings.permission_mode)
}

/// Builds the projection this turn's active tool set advertises.
#[must_use]
pub fn build_gateway_tool_projection<Transport>(
    handles: &PromptHandles<Transport>,
    registry: &Registry,
) -> GatewayToolProjection {
    GatewayToolProjection {
        custom_tool_guidance: tool_advertisement(handles, registry).guidance,
    }
}

#[cfg(test)]
mod tests;
