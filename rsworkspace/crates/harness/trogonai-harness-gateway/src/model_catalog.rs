//! The models a person can choose from, and what it means when the list is short.
//!
//! The second is the order. A raw catalog is hundreds of entries in whatever
//! order the gateway returns them, and the picker shows a handful at the top.
//! Which handful is a product decision, but the model filling each slot is
//! always whatever the live catalog currently has for that family, never a
//! pinned identifier, so the picker does not go stale when a family ships a new
//! version.
//!
//! No allocator plumbing and no I/O of its own, so this compiles for
//! `wasm32-unknown-unknown` with the rest of the core.

use async_trait::async_trait;
use std::num::NonZeroU32;
use std::time::Duration;
use trogonai_harness_auth::{CatalogAccess, CatalogPublicOnlyReason};
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_host::{Tracer, trace_event};
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_types::{CredentialSource, ModelId, ProviderId, ReasoningEffort};

use crate::capabilities::{GatewayMetadata, ModelFeatures, Reasoning, ReasoningEfforts};
use trogonai_harness_types::HttpStatus;

mod constants;
use constants::{EXTENDED_PICKER_PROVIDER_LIMIT, FEATURED_FAMILIES, PICKER_PROVIDER_LIMIT, TRACE_SCOPE};

/// A family the picker highlights, and how many of it to show.
struct FeaturedFamily {
    /// The family prefix, as [`picker_family`] computes it.
    family: &'static str,
    /// How many of that family to put in the highlights.
    count: usize,
}

/// Which list a request is asking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CatalogView {
    /// Everything the gateway offers.
    #[default]
    Full,
    /// What the model picker shows.
    Picker,
}

/// One request for the catalog.
#[derive(Debug, Clone, Copy)]
pub struct CatalogRequest<'a> {
    /// What this request is allowed to ask for.
    pub access: CatalogAccess<'a>,
    /// Where to ask.
    pub endpoint: &'a str,
    /// Which list is wanted.
    pub view: CatalogView,
}

/// What kind of thing went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCategory {
    /// The credential was refused.
    Authentication,
    /// Too many requests were made.
    RateLimited,
    /// The gateway itself is not answering.
    GatewayUnavailable,
    /// The caller gave up before an answer arrived.
    Cancellation,
    /// The request never reached the gateway.
    Transport,
    /// What came back is not a catalog.
    MalformedResponse,
    /// The gateway answered with a status nothing else here classifies.
    HttpStatus,
    /// There was not enough memory to hold the answer.
    ResourceExhausted,
    /// Something else failed while fetching.
    Runtime,
}

impl FailureCategory {
    /// The name this category is traced and reported under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Authentication => "authentication",
            Self::RateLimited => "rate_limited",
            Self::GatewayUnavailable => "gateway_unavailable",
            Self::Cancellation => "cancellation",
            Self::Transport => "transport",
            Self::MalformedResponse => "malformed_response",
            Self::HttpStatus => "http_status",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Runtime => "runtime",
        }
    }
}

impl std::fmt::Display for FailureCategory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Why the catalog could not be fetched, and what may be done about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the model catalog could not be loaded: {category}")]
pub struct CatalogFailureError {
    /// What kind of thing went wrong.
    pub category: FailureCategory,
    /// The status the gateway answered with, when it answered.
    pub http_status: Option<HttpStatus>,
    /// Whether asking again could plausibly work.
    pub retryable: bool,
}

/// The name this type had before it carried the `Error` suffix.
pub type CatalogFailure = CatalogFailureError;

impl CatalogFailureError {
    /// A failure of this kind, with nothing else known about it.
    #[must_use]
    pub const fn new(category: FailureCategory) -> Self {
        Self {
            category,
            http_status: None,
            retryable: false,
        }
    }

    /// Whether this is the kind of refusal the public catalog can answer.
    ///
    /// Only a credential that was sent and refused: anything else either has
    /// nothing to drop or would fail the same way a second time.
    #[must_use]
    pub const fn allows_public_fallback(self) -> bool {
        if !matches!(self.category, FailureCategory::Authentication) {
            return false;
        }
        match self.http_status {
            Some(status) => status.denies_access(),
            None => false,
        }
    }
}

/// What a status code means for a catalog request.
#[must_use]
pub const fn failure_for_http_status(status: HttpStatus) -> CatalogFailureError {
    if status.denies_access() {
        return CatalogFailureError {
            category: FailureCategory::Authentication,
            http_status: Some(status),
            retryable: false,
        };
    }
    if status.code() == 429 {
        return CatalogFailureError {
            category: FailureCategory::RateLimited,
            http_status: Some(status),
            retryable: true,
        };
    }
    if status.code() >= 500 && status.code() < 600 {
        return CatalogFailureError {
            category: FailureCategory::GatewayUnavailable,
            http_status: Some(status),
            retryable: matches!(status.code(), 500 | 502 | 503 | 504),
        };
    }
    CatalogFailureError {
        category: FailureCategory::HttpStatus,
        http_status: Some(status),
        retryable: false,
    }
}

/// Whether a request asked as somebody or as nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessLevel {
    /// A credential was sent.
    Authenticated,
    /// Only what is public was asked for.
    PublicOnly,
}

impl AccessLevel {
    /// The name this level is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Authenticated => "authenticated",
            Self::PublicOnly => "public_only",
        }
    }
}

/// What a catalog was asked for as, kept beside what came back.
///
/// [`AccessMetadata::private_models_may_be_hidden`] is the part a person needs:
/// a public-only answer is a shorter list, and a shorter list that does not say
/// why reads as the whole catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessMetadata {
    /// Whether a credential was sent.
    pub level: AccessLevel,
    /// Which credential decided this, when one did.
    pub source: Option<CredentialSource>,
    /// Why only public models were asked for, when that is what happened.
    pub public_only_reason: Option<CatalogPublicOnlyReason>,
    /// Whether the answer may be missing models this person can use.
    pub private_models_may_be_hidden: bool,
}

impl AccessMetadata {
    /// What one access decision means for the answer it produces.
    #[must_use]
    pub const fn of(access: CatalogAccess<'_>) -> Self {
        let public_only_reason = access.public_only_reason();
        Self {
            level: match public_only_reason {
                None => AccessLevel::Authenticated,
                Some(_) => AccessLevel::PublicOnly,
            },
            source: access.credential_source(),
            public_only_reason,
            private_models_may_be_hidden: public_only_reason.is_some(),
        }
    }
}

/// Where a loaded catalog came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provenance {
    /// What it was fetched as.
    pub access: AccessMetadata,
    /// Whether the credential was dropped to get it.
    pub anonymous_fallback_used: bool,
    /// The refusal that made dropping it necessary.
    pub fallback_failure: Option<CatalogFailureError>,
}

/// A catalog that could not be loaded, and what was tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailedOutcome {
    /// What the last attempt was made as.
    pub access: AccessMetadata,
    /// Whether the credential was dropped along the way.
    pub anonymous_fallback_used: bool,
    /// Why the last attempt failed.
    pub failure: CatalogFailureError,
}

/// What a catalog load turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum CatalogOutcome {
    /// The models, and what had to be given up to see them.
    Loaded {
        /// The catalog, in the order the gateway returned it.
        catalog: Vec<CatalogEntry>,
        /// What it was fetched as.
        provenance: Provenance,
    },
    /// Nothing, and why.
    Failed(FailedOutcome),
}

/// Whoever can fetch a catalog.
#[async_trait]
pub trait CatalogSource: Send + Sync {
    /// Asks for the catalog, as this request is allowed to ask.
    ///
    /// # Errors
    ///
    /// [`CatalogFailureError`] describing what stopped the answer arriving.
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError>;

    /// Which route this catalog describes.
    ///
    /// Two routes answer with different models under the same ids, so whoever
    /// caches a catalog has to know a switch of route invalidates it. The
    /// default is the route every embedder has.
    fn provider_id(&self) -> ProviderId {
        ProviderId::Gateway
    }

    /// How long an answer stays good for, when it goes stale at all.
    ///
    /// A source that publishes models continuously wants asking again; one
    /// whose list is fixed for the life of a session does not, and answers
    /// `None` so nothing schedules a refetch it has no use for.
    fn refresh_interval(&self) -> Option<Duration> {
        None
    }
}

/// A catalog fetch that falls back to the public list when refused.
pub struct CatalogLoader<'a> {
    source: &'a dyn CatalogSource,
    tracer: Tracer,
}

impl<'a> CatalogLoader<'a> {
    /// Fetches through `source`.
    #[must_use]
    pub fn new(source: &'a dyn CatalogSource) -> Self {
        Self {
            source,
            tracer: Tracer::disabled(),
        }
    }

    /// Reports what each load settled as.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Which route the source behind this loader describes.
    #[must_use]
    pub fn provider_id(&self) -> ProviderId {
        self.source.provider_id()
    }

    /// How long the source's answers stay good for, when they go stale.
    #[must_use]
    pub fn refresh_interval(&self) -> Option<Duration> {
        self.source.refresh_interval()
    }

    /// Loads the catalog, dropping the credential rather than the person's list.
    ///
    /// A refused credential is asked about once more without it. That second
    /// answer is a shorter list, and the [`Provenance`] beside it is what makes
    /// the shortness visible instead of silent.
    pub async fn load(&self, request: &CatalogRequest<'_>) -> CatalogOutcome {
        let requested = AccessMetadata::of(request.access);
        let outcome = self.load_untraced(request).await;
        self.trace_load(requested, &outcome);
        outcome
    }

    /// The same, without saying anything about it.
    async fn load_untraced(&self, request: &CatalogRequest<'_>) -> CatalogOutcome {
        let failure = match self.source.fetch(request).await {
            Ok(catalog) => {
                return CatalogOutcome::Loaded {
                    catalog,
                    provenance: Provenance {
                        access: AccessMetadata::of(request.access),
                        anonymous_fallback_used: false,
                        fallback_failure: None,
                    },
                };
            }
            Err(failure) => failure,
        };

        if !failure.allows_public_fallback() {
            return failed(request.access, false, failure);
        }
        let Some(public) = request.access.public_fallback_after_rejection() else {
            return failed(request.access, false, failure);
        };

        let mut retry = *request;
        retry.access = public;
        match self.source.fetch(&retry).await {
            Ok(catalog) => CatalogOutcome::Loaded {
                catalog,
                provenance: Provenance {
                    access: AccessMetadata::of(public),
                    anonymous_fallback_used: true,
                    fallback_failure: Some(failure),
                },
            },
            Err(fallback_failure) => failed(public, true, fallback_failure),
        }
    }

    /// Says what was asked for, what was actually asked, and what came back.
    fn trace_load(&self, requested: AccessMetadata, outcome: &CatalogOutcome) {
        let (effective, anonymous_fallback_used, label, failure) = match outcome {
            CatalogOutcome::Loaded { provenance, catalog: _ } => (
                provenance.access,
                provenance.anonymous_fallback_used,
                "loaded",
                provenance.fallback_failure,
            ),
            CatalogOutcome::Failed(failed) => (
                failed.access,
                failed.anonymous_fallback_used,
                "failed",
                Some(failed.failure),
            ),
        };

        let credential_source = match requested.source {
            Some(source) => source.label(),
            None => "none",
        };
        let public_only_reason = match effective.public_only_reason {
            Some(reason) => public_only_reason_label(reason),
            None => "none",
        };
        let failure_category = match failure {
            Some(failure) => failure.category.label(),
            None => "none",
        };
        let retryable = match failure {
            Some(failure) => {
                if failure.retryable {
                    "true"
                } else {
                    "false"
                }
            }
            None => "none",
        };
        let http_status = match failure.and_then(|failure| failure.http_status) {
            Some(status) => status.code().to_string(),
            None => "none".to_owned(),
        };
        let anonymous_fallback = if anonymous_fallback_used { "true" } else { "false" };

        trace_event!(
            self.tracer,
            TRACE_SCOPE,
            "model_catalog_load",
            TraceContext::new(),
            "requested_access={} credential_source={credential_source} \
             effective_access={} public_only_reason={public_only_reason} \
             anonymous_fallback={anonymous_fallback} outcome={label} \
             failure_category={failure_category} http_status={http_status} retryable={retryable}",
            requested.level.label(),
            effective.level.label()
        );
    }
}

impl std::fmt::Debug for CatalogLoader<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("CatalogLoader").finish_non_exhaustive()
    }
}

/// A load that produced nothing.
const fn failed(
    access: CatalogAccess<'_>,
    anonymous_fallback_used: bool,
    failure: CatalogFailureError,
) -> CatalogOutcome {
    CatalogOutcome::Failed(FailedOutcome {
        access: AccessMetadata::of(access),
        anonymous_fallback_used,
        failure,
    })
}

/// The name a public-only reason is traced under.
const fn public_only_reason_label(reason: CatalogPublicOnlyReason) -> &'static str {
    match reason {
        CatalogPublicOnlyReason::NoCredential => "no_credential",
        CatalogPublicOnlyReason::TrogonaiLoginTeamRequired => "trogonai_login_team_required",
        CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired => "trogonai_login_refresh_required",
        CatalogPublicOnlyReason::CredentialRefreshRequired => "credential_refresh_required",
        CatalogPublicOnlyReason::CredentialRefreshFailed => "credential_refresh_failed",
        CatalogPublicOnlyReason::AuthenticatedCredentialRejected => "authenticated_credential_rejected",
        CatalogPublicOnlyReason::ChatgptSubscription => "chatgpt_subscription",
        CatalogPublicOnlyReason::GrokSubscription => "grok_subscription",
    }
}

/// A nonempty catalog display name with surrounding whitespace removed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub struct ModelDisplayName(String);

impl ModelDisplayName {
    /// Keeps a usable display name without manufacturing one from its id.
    #[must_use]
    pub fn new(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| Self(trimmed.to_owned()))
    }

    /// The trimmed catalog name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One model the gateway offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    /// The catalog's optional display name.
    pub name: Option<ModelDisplayName>,
    /// What to ask for it by.
    pub id: ModelId,
    /// What kind of model the gateway says it is.
    pub model_type: String,
    /// When it was released, as the gateway dates it.
    pub released: i64,
    /// Whether it can call tools.
    pub has_tool_use: bool,
    /// Whether it reasons before answering.
    pub has_reasoning: bool,
    /// The effort levels it accepts.
    pub reasoning_efforts: Vec<ReasoningEffort>,
    /// Whether it has a faster variant.
    pub supports_fast_mode: bool,
    /// Premium latency support established by this catalog entry.
    pub premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability,
    /// Whether it can read images.
    pub has_vision: bool,
    /// Whether it can read files.
    pub has_file_input: bool,
    /// Whether it can search the web.
    pub has_web_search: bool,
    /// Whether a prompt prefix can be cached on request.
    pub has_explicit_caching: bool,
    /// Whether the provider caches prefixes without being asked.
    pub has_implicit_caching: bool,
    /// How much it can be told at once.
    pub context_window: u32,
    /// How much it will answer with at once.
    pub max_tokens: u32,
    /// What a web search costs, when the gateway prices it.
    pub web_search_price: Option<String>,
}

impl CatalogEntry {
    /// What this entry says the model can do.
    ///
    /// A limit of zero is the catalog saying nothing rather than a model that
    /// will read nothing, so it becomes an absent limit rather than a present
    /// one of zero.
    #[must_use]
    pub fn gateway_metadata(&self) -> GatewayMetadata {
        GatewayMetadata {
            reasoning: Reasoning::declared(
                self.has_reasoning,
                ReasoningEfforts::new(self.reasoning_efforts.iter().cloned()),
            ),
            features: ModelFeatures {
                fast_mode: self.supports_fast_mode,
                premium_latency: self.premium_latency,
                tool_use: self.has_tool_use,
                vision: self.has_vision,
                file_input: self.has_file_input,
                web_search: self.has_web_search,
                explicit_caching: self.has_explicit_caching,
                implicit_caching: self.has_implicit_caching,
            },
            context_window: NonZeroU32::new(self.context_window),
            max_output_tokens: NonZeroU32::new(self.max_tokens),
        }
    }
}

impl From<&CatalogEntry> for GatewayMetadata {
    fn from(entry: &CatalogEntry) -> Self {
        entry.gateway_metadata()
    }
}

/// The identifiers of these entries, in the order they are in.
#[must_use]
pub fn model_ids(candidates: &[CatalogEntry]) -> Vec<ModelId> {
    candidates.iter().map(|entry| entry.id.clone()).collect()
}

/// Which of two entries a full catalog listing shows first.
///
/// Tool use comes before everything, because a model that cannot call tools
/// cannot do most of what the runtime does with one. After that it is capability tier,
/// then a fixed provider order, then newest first, then the identifier, so the
/// order is total and two runs of the same catalog agree.
#[must_use]
pub fn catalog_order(a: &CatalogEntry, b: &CatalogEntry) -> std::cmp::Ordering {
    b.has_tool_use
        .cmp(&a.has_tool_use)
        .then_with(|| tier_rank(a.id.as_str()).cmp(&tier_rank(b.id.as_str())))
        .then_with(|| provider_rank(a.id.as_str()).cmp(&provider_rank(b.id.as_str())))
        .then_with(|| b.released.cmp(&a.released))
        .then_with(|| a.id.as_str().cmp(b.id.as_str()))
}

/// Puts a catalog in the order a full listing shows it.
pub fn sort_catalog(catalog: &mut [CatalogEntry]) {
    catalog.sort_by(catalog_order);
}

/// Where a provider sits in the fixed order a listing walks.
fn provider_rank(id: &str) -> u8 {
    const ORDER: [&str; 8] = [
        "anthropic/",
        "openai/",
        "google/",
        "xai/",
        "deepseek/",
        "meta/",
        "mistral/",
        "alibaba/",
    ];
    for (rank, prefix) in ORDER.iter().enumerate() {
        if id.starts_with(prefix) {
            #[expect(clippy::cast_possible_truncation, reason = "eight fixed prefixes")]
            return rank as u8;
        }
    }
    8
}

/// Roughly what a model is for, read out of its name.
fn tier_rank(id: &str) -> u8 {
    if contains_ignore_case(id, "preview") || contains_ignore_case(id, "beta") {
        return 4;
    }
    if contains_ignore_case(id, "haiku") || contains_ignore_case(id, "mini") || contains_ignore_case(id, "lite") {
        return 3;
    }
    if contains_ignore_case(id, "flash") {
        return 2;
    }
    const FLAGSHIPS: [&str; 8] = ["opus", "sonnet", "gpt-5", "o1", "o3", "o4", "pro", "grok-4"];
    if FLAGSHIPS.iter().any(|marker| contains_ignore_case(id, marker)) {
        return 0;
    }
    1
}

/// The list the model picker shows, highlights first.
///
/// Three passes, each of which may add nothing. The featured families lead,
/// because those are the models most people want and each slot holds whatever
/// the live catalog currently has for it. Then the remaining providers, walked
/// alphabetically so no provider inherits the gateway's own ranking. Then
/// everything else, because a picker that cannot reach a model a person is
/// entitled to is a picker that lies about what they have.
#[must_use]
pub fn picker_catalog(candidates: &[CatalogEntry]) -> Vec<CatalogEntry> {
    let mut selected: Vec<CatalogEntry> = Vec::with_capacity(candidates.len());

    for featured in &FEATURED_FAMILIES {
        for _ in 0..featured.count {
            let Some(entry) = newest_unselected_in_family(candidates, featured.family, &selected) else {
                break;
            };
            selected.push(entry.clone());
        }
    }

    let mut providers: Vec<&str> = Vec::new();
    for candidate in candidates {
        if !is_picker_candidate(candidate) {
            continue;
        }
        let provider = picker_provider(candidate.id.as_str());
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    providers.sort_unstable();

    for provider in providers {
        while provider_selection_count(&selected, provider) < provider_limit(provider) {
            let Some(entry) = newest_unselected_for_provider(candidates, provider, &selected) else {
                break;
            };
            selected.push(entry.clone());
        }
    }

    for candidate in candidates {
        if contains_id(&selected, candidate.id.as_str()) {
            continue;
        }
        selected.push(candidate.clone());
    }

    selected
}

/// The newest unselected model in one family.
fn newest_unselected_in_family<'a>(
    candidates: &'a [CatalogEntry],
    family: &str,
    selected: &[CatalogEntry],
) -> Option<&'a CatalogEntry> {
    let mut newest: Option<&CatalogEntry> = None;
    for candidate in candidates {
        if !is_picker_candidate(candidate) {
            continue;
        }
        if picker_family(candidate.id.as_str()) != family {
            continue;
        }
        if contains_id(selected, candidate.id.as_str()) {
            continue;
        }
        if newest.is_none_or(|current| featured_is_newer(family, candidate, current)) {
            newest = Some(candidate);
        }
    }
    newest
}

/// The newest unselected model one provider still has room to offer.
fn newest_unselected_for_provider<'a>(
    candidates: &'a [CatalogEntry],
    provider: &str,
    selected: &[CatalogEntry],
) -> Option<&'a CatalogEntry> {
    let mut newest: Option<&CatalogEntry> = None;
    for candidate in candidates {
        if !is_picker_candidate(candidate) {
            continue;
        }
        if picker_provider(candidate.id.as_str()) != provider {
            continue;
        }
        if !is_provider_candidate(provider, candidate, candidates) {
            continue;
        }
        if contains_id(selected, candidate.id.as_str()) {
            continue;
        }
        if newest.is_none_or(|current| is_newer(candidate, current)) {
            newest = Some(candidate);
        }
    }
    newest
}

/// Whether the picker highlights this model at all.
///
/// The excluded variants are the smaller siblings of a model already shown: the
/// picker leads with the one a person means when they name the family.
fn is_picker_candidate(candidate: &CatalogEntry) -> bool {
    let id = candidate.id.as_str();
    if contains_ignore_case(id, "claude-sonnet") {
        return false;
    }
    if is_glm_fast_variant(id) {
        return false;
    }
    const EXCLUDED: [&str; 4] = ["-mini", "-nano", "-oss", "-safeguard"];
    !EXCLUDED.iter().any(|variant| contains_ignore_case(id, variant))
}

/// Whether this is the faster sibling of a model already highlighted.
fn is_glm_fast_variant(id: &str) -> bool {
    id.starts_with("zai/glm-") && id.ends_with("-fast")
}

/// Whether a family has already shown as many newer models as it may.
fn within_family_limit(candidate: &CatalogEntry, candidates: &[CatalogEntry]) -> bool {
    if !is_picker_candidate(candidate) {
        return false;
    }
    let family = picker_family(candidate.id.as_str());
    let limit = family_limit(family);
    let mut newer = 0;
    for other in candidates {
        if !is_picker_candidate(other) {
            continue;
        }
        if picker_family(other.id.as_str()) != family {
            continue;
        }
        if !is_newer(other, candidate) {
            continue;
        }
        newer += 1;
        if newer >= limit {
            return false;
        }
    }
    true
}

/// The family an identifier belongs to.
///
/// Three families are named outright because their identifiers do not follow the
/// shape the general rule reads. Otherwise the family is everything up to the
/// first version number, so `openai/gpt-5` and `openai/gpt-6` are one family and
/// only the newer one leads.
fn picker_family(id: &str) -> &str {
    if id.starts_with("openai/gpt-") && contains_ignore_case(id, "-codex") {
        return "openai/gpt-codex";
    }
    if id.starts_with("deepseek/deepseek-") {
        return "deepseek/deepseek";
    }
    if id.starts_with("minimax/minimax-") {
        return "minimax/minimax";
    }

    let Some(slash) = id.find('/') else {
        return id;
    };
    let bytes = id.as_bytes();
    let mut index = slash + 1;
    while index + 1 < bytes.len() {
        if bytes[index] == b'-' && bytes[index + 1].is_ascii_digit() {
            return &id[..index];
        }
        index += 1;
    }
    id
}

/// The provider half of an identifier.
fn picker_provider(id: &str) -> &str {
    match id.find('/') {
        Some(slash) => &id[..slash],
        None => id,
    }
}

/// How many models one provider contributes to the highlights.
fn provider_limit(provider: &str) -> usize {
    if provider == "anthropic" || provider == "openai" {
        EXTENDED_PICKER_PROVIDER_LIMIT
    } else {
        PICKER_PROVIDER_LIMIT
    }
}

/// How many of this provider's models are already highlighted.
fn provider_selection_count(entries: &[CatalogEntry], provider: &str) -> usize {
    entries
        .iter()
        .filter(|entry| picker_provider(entry.id.as_str()) == provider)
        .count()
}

/// Whether this model is one its provider may contribute.
///
/// The two largest providers are narrowed to the families a person is actually
/// choosing between; every other provider offers whatever it has.
fn is_provider_candidate(provider: &str, candidate: &CatalogEntry, candidates: &[CatalogEntry]) -> bool {
    let family = picker_family(candidate.id.as_str());
    if provider == "anthropic" {
        return family == "anthropic/claude-opus" && within_family_limit(candidate, candidates);
    }
    if provider == "openai" {
        let named = family == "openai/gpt" || family == "openai/gpt-codex";
        return named && within_family_limit(candidate, candidates);
    }
    true
}

/// How many of one family the picker will show.
fn family_limit(family: &str) -> usize {
    // Two general models next to one coding-focused one.
    match family {
        "openai/gpt" => 2,
        "openai/gpt-codex" => 1,
        _ => EXTENDED_PICKER_PROVIDER_LIMIT,
    }
}

/// Which of two models the picker treats as the newer.
///
/// Release date first; then the shorter identifier, because a longer one is
/// almost always a variant of the shorter; then the identifier itself, so two
/// models released the same day still have a settled order.
fn is_newer(a: &CatalogEntry, b: &CatalogEntry) -> bool {
    if a.released != b.released {
        return a.released > b.released;
    }
    let (a, b) = (a.id.as_str(), b.id.as_str());
    if a.len() != b.len() {
        return a.len() < b.len();
    }
    a < b
}

/// The same, for a family whose slot has its own idea of better.
fn featured_is_newer(family: &str, a: &CatalogEntry, b: &CatalogEntry) -> bool {
    if a.released != b.released {
        return a.released > b.released;
    }
    if family == "deepseek/deepseek" {
        let a_rank = deepseek_quality_rank(a.id.as_str());
        let b_rank = deepseek_quality_rank(b.id.as_str());
        if a_rank != b_rank {
            return a_rank < b_rank;
        }
    }
    is_newer(a, b)
}

/// Which of one family's same-day releases is the better one to lead with.
fn deepseek_quality_rank(id: &str) -> u8 {
    if id.ends_with("-pro") {
        return 0;
    }
    if contains_ignore_case(id, "-thinking") || contains_ignore_case(id, "-reasoning") {
        return 1;
    }
    if contains_ignore_case(id, "-flash") {
        return 3;
    }
    2
}

/// Whether these entries already hold this identifier.
fn contains_id(entries: &[CatalogEntry], needle: &str) -> bool {
    entries.iter().any(|entry| entry.id.as_str() == needle)
}

#[cfg(test)]
mod tests;
