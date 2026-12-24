//! What the harness does differently for one model, resolved in one place.
//!
//! A [`ModelProfile`] is the resolved view of a (provider, model) pair: which
//! vendor family the model belongs to, the image limits that family
//! documents, and the wire quirks its adapter switches on. It is built from
//! built-in rows keyed by family and, for the rare quirk one model alone has,
//! by exact model id. Nothing outside this module matches on a model name to
//! decide behaviour; callers read the profile instead.

use crate::id::ModelId;
use crate::provider::ProviderId;

mod constants;
use constants::{
    DEFAULT_PROFILE_ID, FALLBACK_MAX_IMAGES_PER_REQUEST, REQUEST_USER_AGENT_MODEL, REQUEST_USER_AGENT_PROFILE_ID,
};

/// Which vendor family a model belongs to.
///
/// [`ProviderId`] only ever names a route (`gateway`, `codex`, `grok`, or a
/// user-configured identifier), and [`ModelId`] is a free-form slug; this is
/// the closed notion of "this is an Anthropic-shaped vendor" both are read
/// into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFamily {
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
    /// The gateway's default route, or a model or configured provider whose
    /// name does not say which vendor it fronts.
    Unknown,
}

impl ModelFamily {
    /// Every family, the unknown one last.
    pub const ALL: [Self; 6] = [
        Self::Anthropic,
        Self::OpenAi,
        Self::Gemini,
        Self::Grok,
        Self::Zai,
        Self::Unknown,
    ];

    /// The family's short name, such as `anthropic` or `unknown`, as
    /// configuration keyed by family spells it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Grok => "grok",
            Self::Zai => "zai",
            Self::Unknown => "unknown",
        }
    }

    /// The family a provider-qualified model slug names.
    ///
    /// [`ModelId`] is documented as a "provider-qualified model slug, such as
    /// `anthropic/claude-opus-4`", so the vendor a request is headed to is
    /// already written into the model it names, through the same
    /// case-insensitive substring match a configured provider's label gets.
    fn of_model(model: &ModelId) -> Self {
        Self::of_label(model.as_str())
    }

    /// The family a turn's destination route belongs to.
    fn of_provider(provider: &ProviderId) -> Self {
        match provider {
            ProviderId::Gateway => Self::Unknown,
            ProviderId::Codex => Self::OpenAi,
            ProviderId::Grok => Self::Grok,
            ProviderId::Configured(_) => Self::of_label(provider.label()),
        }
    }

    /// The family a model slug or configured provider label names, by
    /// case-insensitive substring match.
    fn of_label(label: &str) -> Self {
        let lowered = label.to_ascii_lowercase();
        // The Anthropic API's own model ids name the family, not the vendor.
        if lowered.contains("anthropic") || lowered.contains("claude") {
            Self::Anthropic
        } else if lowered.contains("openai") || lowered.contains("codex") {
            Self::OpenAi
        } else if lowered.contains("gemini") || lowered.contains("google") {
            Self::Gemini
        } else if lowered.contains("grok") || lowered.contains("xai") {
            Self::Grok
        } else if lowered.contains("zai") || lowered.contains("z.ai") || lowered.contains("z-ai") {
            Self::Zai
        } else {
            Self::Unknown
        }
    }

    /// The id of this family's built-in profile.
    const fn profile_id(self) -> &'static str {
        match self {
            Self::Anthropic => "family/anthropic",
            Self::OpenAi => "family/openai",
            Self::Gemini => "family/gemini",
            Self::Grok => "family/grok",
            Self::Zai => "family/zai",
            Self::Unknown => DEFAULT_PROFILE_ID,
        }
    }
}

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

impl ProviderImageLimits {
    /// The documented limits for `family`, or the conservative fallback when
    /// the vendor does not document a number this table needs.
    #[must_use]
    pub const fn for_family(family: ModelFamily) -> Self {
        match family {
            // https://platform.claude.com/docs/en/build-with-claude/vision
            // The direct API documents 10MB per image; this uses the
            // stricter 5MB bound shared by the Bedrock and Vertex routes,
            // since a turn does not know in advance which backend a
            // configured Anthropic provider actually reaches.
            ModelFamily::Anthropic => Self {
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
            ModelFamily::OpenAi => Self {
                max_encoded_bytes: Self::conservative_fallback().max_encoded_bytes,
                max_dimension_px: None,
                max_images_per_request: 1500,
                source: "https://developers.openai.com/api/docs/guides/images-vision",
            },
            // https://ai.google.dev/gemini-api/docs/image-understanding
            // Gemini does not document a per-image byte or pixel ceiling
            // either; the byte value is the same fallback as above, kept
            // explicit here rather than deferring to OpenAi's arm.
            ModelFamily::Gemini => Self {
                max_encoded_bytes: 5 * 1024 * 1024,
                max_dimension_px: None,
                max_images_per_request: 3600,
                source: "https://ai.google.dev/gemini-api/docs/image-understanding",
            },
            // https://docs.x.ai/docs/guides/image-understanding
            // Grok documents a 20MB per-image ceiling and no documented
            // pixel or per-request image count, so the count falls back to
            // the conservative default's image count.
            ModelFamily::Grok => Self {
                max_encoded_bytes: 20 * 1024 * 1024,
                max_dimension_px: None,
                max_images_per_request: Self::conservative_fallback().max_images_per_request,
                source: "https://docs.x.ai/docs/guides/image-understanding",
            },
            // https://docs.z.ai/api-reference/llm/chat-completion
            ModelFamily::Zai => Self {
                max_encoded_bytes: 5 * 1024 * 1024,
                max_dimension_px: Some(6000),
                max_images_per_request: 50,
                source: "https://docs.z.ai/api-reference/llm/chat-completion",
            },
            ModelFamily::Unknown => Self::conservative_fallback(),
        }
    }

    /// The floor of every known vendor's documented limits above, used when
    /// the destination vendor family cannot be determined.
    #[must_use]
    pub const fn conservative_fallback() -> Self {
        Self {
            max_encoded_bytes: 5 * 1024 * 1024,
            max_dimension_px: Some(2000),
            max_images_per_request: FALLBACK_MAX_IMAGES_PER_REQUEST,
            source: "fallback: floor of every known provider limit above, used when the target vendor family cannot be determined (not a live URL)",
        }
    }
}

/// What the harness does differently for one model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelProfile {
    /// Which built-in row this profile came from, such as `family/zai`,
    /// `model/zai/glm-5.2` or `default`.
    pub id: &'static str,
    /// The vendor family the model belongs to.
    pub family: ModelFamily,
    /// What one image, and one request, may carry to this model.
    pub image_limits: ProviderImageLimits,
    /// Whether the request body names the program asking, for a provider
    /// that reads it there.
    pub sends_request_user_agent: bool,
}

impl ModelProfile {
    /// The profile for `model`, read from its slug alone.
    #[must_use]
    pub fn for_model(model: &ModelId) -> Self {
        Self::resolve(model, ModelFamily::of_model(model))
    }

    /// The profile for `model` reached through `provider`.
    ///
    /// The model slug names its vendor more often than the route does, so it
    /// is asked first; the route decides only when the slug names no family.
    #[must_use]
    pub fn for_route(provider: &ProviderId, model: &ModelId) -> Self {
        let family = match ModelFamily::of_model(model) {
            ModelFamily::Unknown => ModelFamily::of_provider(provider),
            family => family,
        };
        Self::resolve(model, family)
    }

    fn resolve(model: &ModelId, family: ModelFamily) -> Self {
        let family_profile = Self {
            id: family.profile_id(),
            family,
            image_limits: ProviderImageLimits::for_family(family),
            sends_request_user_agent: false,
        };
        if model.as_str() == REQUEST_USER_AGENT_MODEL {
            return Self {
                id: REQUEST_USER_AGENT_PROFILE_ID,
                sends_request_user_agent: true,
                ..family_profile
            };
        }
        family_profile
    }
}

#[cfg(test)]
mod tests;
