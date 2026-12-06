//! The tool schemas and guidance one turn shows the provider, built once.

use trogonai_harness_permissions::projection::RuleProjection;
use trogonai_harness_tooling::Advertisement;
use trogonai_harness_tooling::registry::Registry;

use crate::prompt_seam::PromptHandles;

/// The tool schemas and guidance a turn's system preamble carries.
///
/// `RuntimeConfig::advertised_tools_json` (`trogonai_harness_agent::runtime_config`) stores
/// `gateway_tools_json` as an opaque, already-serialized string; this is the
/// one place that string gets produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatewayToolProjection {
    /// The tool schemas, serialized once, ready for the wire.
    pub gateway_tools_json: String,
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
    let advertisement = tool_advertisement(handles, registry);

    GatewayToolProjection {
        gateway_tools_json: trogonai_harness_gateway::tool_declarations_json(&advertisement.tools),
        custom_tool_guidance: advertisement.guidance,
    }
}

#[cfg(test)]
mod tests;
