//! Per-vendor image admission limits.
//!
//! [`crate::badge::MAX_IMAGE_BYTES`] is a single flat gate on what the runtime will
//! capture into a turn at all, and it does not know which model the turn is
//! headed for. This module is the table a capture surface that *does* know
//! the destination provider can consult, so a Grok turn is not held to
//! Anthropic's narrower per-image budget, and vice versa.

use trogonai_harness_types::provider::ProviderId;

use crate::image_data::MAX_TOOL_IMAGES;

/// One vendor family's documented (or honestly-undocumented) image limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderImageLimits {
    /// Largest single image, as encoded bytes, this vendor will accept.
    pub max_encoded_bytes: usize,
    /// Largest width or height this vendor documents accepting, in pixels.
    ///
    /// `None` when the vendor does not document a pixel bound.
    pub max_dimension_px: Option<u32>,
    /// Most images this vendor documents accepting in a single request.
    pub max_images_per_request: usize,
    /// Where the numbers above came from, for whoever audits this table next.
    pub source: &'static str,
}

/// Which vendor's limits apply to a turn's destination provider.
///
/// [`ProviderId`] only ever names a route (`gateway`, `codex`, `grok`, or a
/// user-configured identifier); it has no closed notion of "this is an
/// Anthropic-shaped vendor". This is that notion, kept local to image
/// admission because nothing else in the workspace needs it yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProviderFamily {
    /// Anthropic's Claude models, reached directly or through a configured
    /// provider whose label says so.
    Anthropic,
    /// OpenAI's models, reached through the Codex route or a configured
    /// provider whose label says so.
    OpenAi,
    /// Google's Gemini models, reached through a configured provider whose
    /// label says so.
    Gemini,
    /// xAI's Grok models, reached through the Grok route or a configured
    /// provider whose label says so.
    Grok,
    /// Z.AI's models, reached through a configured provider whose label
    /// says so.
    Zai,
    /// The gateway's default route, or a configured provider whose label
    /// does not say which vendor it fronts.
    Unknown,
}

impl ProviderImageLimits {
    /// The documented limits for `family`, or the conservative fallback when
    /// the vendor does not document a number this table needs.
    #[must_use]
    pub fn for_family(family: ImageProviderFamily) -> Self {
        match family {
            // https://platform.claude.com/docs/en/build-with-claude/vision
            // The direct API documents 10MB per image; this uses the
            // stricter 5MB bound shared by the Bedrock and Vertex routes,
            // since a turn does not know in advance which backend a
            // configured Anthropic provider actually reaches.
            ImageProviderFamily::Anthropic => Self {
                max_encoded_bytes: 5 * 1024 * 1024,
                max_dimension_px: Some(8000),
                max_images_per_request: 100,
                source: "https://platform.claude.com/docs/en/build-with-claude/vision",
            },
            // https://developers.openai.com/api/docs/guides/images-vision
            // OpenAI does not document a per-image byte or pixel ceiling, so
            // both fall back to the conservative default honestly rather
            // than inventing a number; only the documented per-request image
            // count is real here.
            ImageProviderFamily::OpenAi => Self {
                max_encoded_bytes: Self::conservative_fallback().max_encoded_bytes,
                max_dimension_px: None,
                max_images_per_request: 1500,
                source: "https://developers.openai.com/api/docs/guides/images-vision",
            },
            // https://ai.google.dev/gemini-api/docs/image-understanding
            // Gemini does not document a per-image byte or pixel ceiling
            // either; the byte value is the same fallback as above, kept
            // explicit here rather than deferring to OpenAi's arm.
            ImageProviderFamily::Gemini => Self {
                max_encoded_bytes: 5 * 1024 * 1024,
                max_dimension_px: None,
                max_images_per_request: 3600,
                source: "https://ai.google.dev/gemini-api/docs/image-understanding",
            },
            // https://docs.x.ai/docs/guides/image-understanding
            // Grok documents a 20MB per-image ceiling and no documented
            // pixel or per-request image count, so the count falls back to
            // the conservative default's image count.
            ImageProviderFamily::Grok => Self {
                max_encoded_bytes: 20 * 1024 * 1024,
                max_dimension_px: None,
                max_images_per_request: Self::conservative_fallback().max_images_per_request,
                source: "https://docs.x.ai/docs/guides/image-understanding",
            },
            // https://docs.z.ai/api-reference/llm/chat-completion
            ImageProviderFamily::Zai => Self {
                max_encoded_bytes: 5 * 1024 * 1024,
                max_dimension_px: Some(6000),
                max_images_per_request: 50,
                source: "https://docs.z.ai/api-reference/llm/chat-completion",
            },
            ImageProviderFamily::Unknown => Self::conservative_fallback(),
        }
    }

    /// The floor of every known vendor's documented limits above, used when
    /// the destination vendor family cannot be determined.
    #[must_use]
    pub fn conservative_fallback() -> Self {
        Self {
            max_encoded_bytes: 5 * 1024 * 1024,
            max_dimension_px: Some(2000),
            max_images_per_request: MAX_TOOL_IMAGES,
            source: "fallback: floor of every known provider limit above, used when the target vendor family cannot be determined (not a live URL)",
        }
    }
}

/// Which vendor family a turn's destination provider belongs to.
#[must_use]
pub fn family_for_provider(provider: &ProviderId) -> ImageProviderFamily {
    match provider {
        ProviderId::Gateway => ImageProviderFamily::Unknown,
        ProviderId::Codex => ImageProviderFamily::OpenAi,
        ProviderId::Grok => ImageProviderFamily::Grok,
        ProviderId::Configured(_) => family_for_label(provider.label()),
    }
}

/// Which vendor family a destination model slug belongs to.
///
/// [`ModelId`] is documented as a "provider-qualified model slug, such as
/// `anthropic/claude-opus-4`", so the vendor a request is headed to is
/// already written into the model it names; a request does not need its
/// [`ProviderId`] route resolved to know which image limits apply; the slug
/// itself names the vendor just as reliably as a configured provider's label
/// does, and through the same case-insensitive substring match.
///
/// [`ModelId`]: trogonai_harness_types::ModelId
#[must_use]
pub fn family_for_model(model: &str) -> ImageProviderFamily {
    family_for_label(model)
}

/// Which vendor family a configured provider's label names, by
/// case-insensitive substring match.
fn family_for_label(label: &str) -> ImageProviderFamily {
    let lowered = label.to_ascii_lowercase();
    // The Anthropic API's own model ids name the family, not the vendor.
    if lowered.contains("anthropic") || lowered.contains("claude") {
        ImageProviderFamily::Anthropic
    } else if lowered.contains("openai") || lowered.contains("codex") {
        ImageProviderFamily::OpenAi
    } else if lowered.contains("gemini") || lowered.contains("google") {
        ImageProviderFamily::Gemini
    } else if lowered.contains("grok") || lowered.contains("xai") {
        ImageProviderFamily::Grok
    } else if lowered.contains("zai") || lowered.contains("z.ai") || lowered.contains("z-ai") {
        ImageProviderFamily::Zai
    } else {
        ImageProviderFamily::Unknown
    }
}

#[cfg(test)]
mod tests;
