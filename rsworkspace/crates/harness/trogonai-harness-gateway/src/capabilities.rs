//! What a model can do, and which of those a request should ask for.
//!
//! The one thing a name does say is identity rather than a control: a model
//! whose name ends in `-fast` is the fast variant, which is worth showing
//! without claiming the model also takes a speed request.

use std::num::NonZeroU32;

pub use trogonai_harness_contracts::provider::ProviderOptions;
use trogonai_harness_types::{ModelId, ReasoningEffort};

mod constants;
pub use constants::MAX_REASONING_OPTIONS;

/// The effort levels a model offers, in the order the gateway listed them.
///
/// Non-empty by construction, and never longer than [`MAX_REASONING_OPTIONS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningEfforts(Vec<ReasoningEffort>);

impl ReasoningEfforts {
    /// Keeps the first [`MAX_REASONING_OPTIONS`] levels, or nothing at all.
    ///
    /// `None` rather than an empty list: a model that names no levels has
    /// nothing to pick between, which is [`Reasoning::Implicit`] or
    /// [`Reasoning::Unsupported`], not a picker with no entries in it.
    #[must_use]
    pub fn new(levels: impl IntoIterator<Item = ReasoningEffort>) -> Option<Self> {
        let levels: Vec<_> = levels.into_iter().take(MAX_REASONING_OPTIONS).collect();
        (!levels.is_empty()).then_some(Self(levels))
    }

    /// The levels, in the order the gateway listed them.
    #[must_use]
    pub fn levels(&self) -> &[ReasoningEffort] {
        &self.0
    }
}

/// Whether a model thinks before it answers, and whether that is adjustable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Reasoning {
    /// The gateway did not say the model reasons.
    #[default]
    Unsupported,
    /// The model reasons, at a depth nobody chooses.
    Implicit,
    /// The model reasons at one of these levels.
    Selectable(ReasoningEfforts),
}

impl Reasoning {
    /// What the gateway declared, where naming levels implies reasoning.
    #[must_use]
    pub fn declared(supports: bool, levels: Option<ReasoningEfforts>) -> Self {
        match levels {
            Some(levels) => Self::Selectable(levels),
            None if supports => Self::Implicit,
            None => Self::Unsupported,
        }
    }

    /// Whether the model reasons at all.
    #[must_use]
    pub fn is_supported(&self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    /// The levels a picker shows, the model's own default first.
    ///
    /// Empty when there is nothing to choose, so a model that reasons at one
    /// fixed depth gets no control rather than a control with one entry.
    #[must_use]
    pub fn options(&self) -> Vec<ReasoningEffort> {
        match self {
            Self::Selectable(levels) => std::iter::once(ReasoningEffort::Auto)
                .chain(levels.levels().iter().cloned())
                .collect(),
            Self::Unsupported | Self::Implicit => Vec::new(),
        }
    }

    /// Whether a request may ask for this level.
    #[must_use]
    pub fn allows(&self, effort: &ReasoningEffort) -> bool {
        if effort.is_default() {
            return true;
        }
        matches!(self, Self::Selectable(levels) if levels.levels().contains(effort))
    }

    /// The level at a picker position, the default when that position is not offered.
    #[must_use]
    pub fn option_at(&self, index: usize) -> ReasoningEffort {
        self.options().get(index).cloned().unwrap_or(ReasoningEffort::Auto)
    }

    /// Where a level sits in [`Self::options`], falling back to the default.
    ///
    /// A level the model no longer offers answers 0 rather than an error: the
    /// saved choice is stale, and the picker still has to open on something.
    #[must_use]
    pub fn selected_index(&self, effort: &ReasoningEffort) -> usize {
        self.options().iter().position(|option| option == effort).unwrap_or(0)
    }
}

/// Abilities a model either has or lacks, as the gateway declared them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelFeatures {
    /// A lower-latency variant of the same model.
    pub fast_mode: bool,
    /// Premium latency support established by the catalog.
    pub premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability,
    /// Calling tools.
    pub tool_use: bool,
    /// Reading images.
    pub vision: bool,
    /// Reading uploaded documents.
    pub file_input: bool,
    /// Searching the web on the provider's side.
    pub web_search: bool,
    /// Cache points the runtime places itself.
    pub explicit_caching: bool,
    /// Caching the provider does without being asked.
    pub implicit_caching: bool,
}

/// How a model takes an image, when that is known at all.
///
/// Three states rather than a flag, because "the catalog has not been read
/// yet" and "the catalog says this model cannot read images" send a turn
/// carrying images down different paths: the first waits for an answer, the
/// second routes the image through the Vision tool instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageInputSupport {
    /// Nothing has said either way.
    #[default]
    Unknown,
    /// The model needs its images described to it by something else.
    NonNative,
    /// The model reads image bytes in the request itself.
    Native,
}

/// What the gateway's catalog says about one model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatewayMetadata {
    /// Whether and how the model thinks first.
    pub reasoning: Reasoning,
    /// Everything else it can do.
    pub features: ModelFeatures,
    /// How much the model will read, when the catalog says.
    pub context_window: Option<NonZeroU32>,
    /// How much it will write, when the catalog says.
    pub max_output_tokens: Option<NonZeroU32>,
}

/// Everything the runtime knows about a model, the catalog's answer over a route's fallback.
///
/// Derived rather than declared: the only way to one is [`Capabilities::resolve`],
/// [`Capabilities::for_model`] or a route's fallback policy asserting what it
/// knows by name, so a value cannot claim effort levels for a model that reasons
/// at one depth, nor a control the catalog did not name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    reasoning: Reasoning,
    features: ModelFeatures,
    intrinsic_fast: bool,
    image_input_support: ImageInputSupport,
    parallel_tool_calls: Option<bool>,
    context_window: Option<NonZeroU32>,
    max_output_tokens: Option<NonZeroU32>,
}

impl Capabilities {
    /// What is known from the model's name alone, which is only its identity.
    ///
    /// Blind to reasoning and to fast mode on purpose. Reading either off a slug
    /// is how a request comes to ask for a control the model does not expose,
    /// and the provider refuses the whole request rather than the one field. The
    /// `-fast` suffix is the exception that proves it: it says the model already
    /// is the fast variant, not that it will accept being asked to hurry.
    #[must_use]
    pub fn for_model(model: &str) -> Self {
        Self {
            intrinsic_fast: model.ends_with("-fast"),
            ..Self::default()
        }
    }

    /// A route's fallback for `model`, overridden by whatever its catalog declared.
    #[must_use]
    pub fn resolve(model: &str, metadata: Option<&GatewayMetadata>) -> Self {
        Self::for_model(model).merge(metadata)
    }

    /// This fallback with the catalog's answer laid over it.
    ///
    /// Everything the catalog speaks to it wins outright, because it is
    /// describing the model it is serving; the two windows are the exception,
    /// where a catalog silent about a size leaves the fallback's guess standing
    /// rather than erasing it.
    #[must_use]
    pub fn merge(mut self, metadata: Option<&GatewayMetadata>) -> Self {
        let Some(metadata) = metadata else {
            return self;
        };
        self.reasoning = metadata.reasoning.clone();
        self.features = metadata.features;
        self.image_input_support = if metadata.features.vision {
            ImageInputSupport::Native
        } else {
            ImageInputSupport::NonNative
        };
        self.context_window = metadata.context_window.or(self.context_window);
        self.max_output_tokens = metadata.max_output_tokens.or(self.max_output_tokens);
        self
    }

    /// Asserts the parallel-tool-call answer a route knows for this family.
    #[must_use]
    pub const fn with_parallel_tool_calls(mut self, parallel: bool) -> Self {
        self.parallel_tool_calls = Some(parallel);
        self
    }

    /// Asserts whether a route's protocol places cache points.
    #[must_use]
    pub const fn with_explicit_caching(mut self, explicit: bool) -> Self {
        self.features.explicit_caching = explicit;
        self
    }

    /// Asserts the context window a route knows for this family.
    #[must_use]
    pub const fn with_context_window(mut self, window: Option<NonZeroU32>) -> Self {
        self.context_window = window;
        self
    }

    /// Whether and how the model thinks first.
    #[must_use]
    pub fn reasoning(&self) -> &Reasoning {
        &self.reasoning
    }

    /// Everything else the model can do.
    #[must_use]
    pub fn features(&self) -> ModelFeatures {
        self.features
    }

    /// Whether this model is itself the fast variant of its family.
    #[must_use]
    pub const fn intrinsic_fast(&self) -> bool {
        self.intrinsic_fast
    }

    /// How the model takes an image, when anything has said.
    #[must_use]
    pub const fn image_input_support(&self) -> ImageInputSupport {
        self.image_input_support
    }

    /// Whether the runtime has an opinion on parallel tool calls, and which one.
    #[must_use]
    pub fn parallel_tool_calls(&self) -> Option<bool> {
        self.parallel_tool_calls
    }

    /// How much the model will read, when anything says.
    #[must_use]
    pub fn context_window(&self) -> Option<NonZeroU32> {
        self.context_window
    }

    /// How much the model will write, when the catalog says.
    #[must_use]
    pub fn max_output_tokens(&self) -> Option<NonZeroU32> {
        self.max_output_tokens
    }

    /// What a request should actually ask for.
    ///
    /// Fail-closed on both controls: an effort the model does not offer and a
    /// fast-mode request it cannot serve are dropped here rather than sent and
    /// refused.
    ///
    /// Caching is not among them. Whether a prompt is worth caching is a
    /// property of the request being built rather than of the model building
    /// it, so the caller asks for it on the options this returns.
    #[must_use]
    pub fn provider_options(&self, effort: &ReasoningEffort, fast_mode: bool) -> ProviderOptions {
        ProviderOptions {
            responses: Default::default(),
            prompt_cache_key: None,
            tool_errors: Default::default(),
            tool_descriptions: Default::default(),
            imported_calls: Vec::new(),
            statuses: Default::default(),
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            reasoning: match effort {
                ReasoningEffort::Named(name) if self.reasoning.allows(effort) => Some(name.clone()),
                _ => None,
            },
            fast: fast_mode && self.features.fast_mode,
            parallel_tool_calls: self.parallel_tool_calls,
            prompt_caching: false,
            routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        }
    }
}

/// The caller stopped waiting for the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("capability lookup was cancelled")]
pub struct CancelledError;
/// Former name of [`CancelledError`].
pub type Cancelled = CancelledError;

/// Answers what a model can do, from whatever catalog the caller has.
///
/// Two questions, because a turn asks them at different moments. Most turns
/// only need what is already known and cannot afford to wait for a catalog; a
/// turn carrying images, or asking for an effort or a speed not every model
/// offers, has to know for certain before it builds a request it cannot send.
pub trait CapabilityResolver {
    /// What `model` can do, going only by what has already been fetched.
    ///
    /// Never waits, so a caller that cannot wait gets the local reading rather
    /// than a lookup it did not ask for.
    fn available(&self, model: &ModelId) -> Capabilities;

    /// Resolves one model, or reports that the caller asked to stop.
    fn resolve(&self, model: &ModelId) -> Result<Capabilities, CancelledError>;

    /// Resolves an ordinary request while allowing a bounded catalog retry wait.
    ///
    /// Resolvers without an asynchronous retry answer from their current snapshot.
    fn resolve_for_request(
        &self,
        model: &ModelId,
        _cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Capabilities, CancelledError> {
        Ok(self.available(model))
    }

    /// Whether the catalog fetch failed and fallback answers are in use.
    fn catalog_unavailable(&self) -> bool {
        false
    }

    /// Every ID the catalog currently knows, when there is a catalog.
    ///
    /// A resolver with no catalog of its own (a configured-provider bundle,
    /// a fixture) answers [`None`]; a subagent model override then passes
    /// through unchecked rather than being rejected against an empty list.
    fn catalog_ids(&self) -> Option<Vec<ModelId>> {
        None
    }

    /// Notes that a turn carrying images resolved `support` for `model`.
    ///
    /// Only a resolver that keeps a catalog trail does anything with it.
    fn note_image_admission(&self, _model: &ModelId, _support: ImageInputSupport) {}
}

#[cfg(test)]
mod tests;
