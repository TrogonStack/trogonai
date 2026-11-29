//! Which route and Vision-tool mode a turn should use for its images.

/// Whether the model reads image bytes itself or needs them described.
///
/// Matches [`trogonai_harness_gateway::capabilities::ImageInputSupport`] at the call boundary.
/// It lives here because `trogonai-harness-gateway` already depends on this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageInputSupport {
    /// Nothing has said either way.
    #[default]
    Unknown,
    /// The model needs its images described to it by something else.
    NonNative,
    /// The model reads image bytes in the request itself.
    Native,
}

/// How this turn will show images to the model, before projection runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRoute {
    /// The provider is handed image bytes.
    Native,
    /// The provider is handed ids only, and Vision does the looking.
    Fallback,
    /// Images cannot be shown on this route at all.
    Unavailable,
}

/// Whether the Vision tool may appear on the request.
///
/// Matches [`trogonai_harness_contracts::provider::VisionMode`] at the call boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisionToolMode {
    /// The tool is not offered.
    #[default]
    Unavailable,
    /// The tool may be called when the model chooses.
    Optional,
    /// The turn still owes a Vision call before it can answer.
    Required,
}

/// The route and Vision-tool mode settled together for one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisionPolicy {
    /// How images reach the model.
    pub route: ImageRoute,
    /// What the request asks of the Vision tool.
    pub mode: VisionToolMode,
}

/// Decides the image route and Vision-tool mode for one provider attempt.
///
/// Native support always routes bytes to the provider and never advertises
/// Vision. Unknown support refuses both. Non-native support falls back to
/// Vision only when a fallback provider and the tool itself are both available.
#[must_use]
pub const fn vision_policy(
    image_input_support: ImageInputSupport,
    fallback_available: bool,
    tool_registered: bool,
    pending_images: bool,
) -> VisionPolicy {
    match image_input_support {
        ImageInputSupport::Native => VisionPolicy {
            route: ImageRoute::Native,
            mode: VisionToolMode::Unavailable,
        },
        ImageInputSupport::Unknown => VisionPolicy {
            route: ImageRoute::Unavailable,
            mode: VisionToolMode::Unavailable,
        },
        ImageInputSupport::NonNative => {
            if !fallback_available || !tool_registered {
                VisionPolicy {
                    route: ImageRoute::Unavailable,
                    mode: VisionToolMode::Unavailable,
                }
            } else {
                VisionPolicy {
                    route: ImageRoute::Fallback,
                    mode: if pending_images {
                        VisionToolMode::Required
                    } else {
                        VisionToolMode::Optional
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
