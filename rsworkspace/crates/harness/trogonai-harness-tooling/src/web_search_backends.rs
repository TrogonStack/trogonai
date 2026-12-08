//! The search backends the AI gateway offers, and what to ask each for.
//!
//! Exa and Perplexity cap how many results they keep after the fact and Parallel
//! does it itself, which is the whole reason `result_bounds` distinguishes the
//! three rather than being a yes or a no.

use serde::Serialize;
use serde_json::Value;

use crate::web_search_contract::{BackendFeatureMode, SearchBackendId};
use crate::web_search_policy::{BackendPolicy, WebSearchPolicy};

mod constants;
pub use constants::{BACKEND_ENV, EXA_SEARCH, PARALLEL_SEARCH, PERPLEXITY_SEARCH, WEB_SEARCH_SYSTEM_PROMPT};

/// A backend nobody offers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a web search backend trogonai knows")]
pub struct UnknownSearchBackendError(pub String);
/// Former name of [`UnknownSearchBackendError`].
pub type UnknownSearchBackend = UnknownSearchBackendError;

/// Two domain filters that contradict each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a search cannot both be confined to some domains and kept out of others")]
pub struct ConflictingDomainFiltersError;
/// Former name of [`ConflictingDomainFiltersError`].
pub type ConflictingDomainFilters = ConflictingDomainFiltersError;

/// Exa's search, as the runtime knows it.
#[must_use]
pub fn exa_search() -> SearchBackendId {
    SearchBackendId::new(EXA_SEARCH)
}

/// Perplexity's search, as the runtime knows it.
#[must_use]
pub fn perplexity_search() -> SearchBackendId {
    SearchBackendId::new(PERPLEXITY_SEARCH)
}

/// Parallel's search, as the runtime knows it.
#[must_use]
pub fn parallel_search() -> SearchBackendId {
    SearchBackendId::new(PARALLEL_SEARCH)
}

/// The backends the runtime tries, in the order it tries them.
#[must_use]
pub fn default_backend_order() -> Vec<SearchBackendId> {
    vec![default_backend(), parallel_search()]
}

/// The backend the runtime tries first.
#[must_use]
pub fn default_backend() -> SearchBackendId {
    exa_search()
}

/// What each backend says it can do.
#[must_use]
pub fn default_backend_policies() -> Vec<BackendPolicy> {
    vec![
        BackendPolicy {
            id: exa_search(),
            features: crate::web_search_contract::BackendCapabilities {
                max_uses: BackendFeatureMode::BestEffort,
                allowed_domains: BackendFeatureMode::PassThrough,
                blocked_domains: BackendFeatureMode::PassThrough,
                ordered_sources: true,
                usage: true,
                terminal_incomplete: true,
                timeout: true,
                cancellation: true,
                result_bounds: BackendFeatureMode::PostFilter,
            },
        },
        BackendPolicy {
            id: perplexity_search(),
            features: crate::web_search_contract::BackendCapabilities {
                max_uses: BackendFeatureMode::BestEffort,
                allowed_domains: BackendFeatureMode::PassThrough,
                blocked_domains: BackendFeatureMode::PassThrough,
                ordered_sources: true,
                usage: true,
                terminal_incomplete: true,
                timeout: true,
                cancellation: true,
                result_bounds: BackendFeatureMode::PostFilter,
            },
        },
        BackendPolicy {
            id: parallel_search(),
            features: crate::web_search_contract::BackendCapabilities {
                max_uses: BackendFeatureMode::BestEffort,
                allowed_domains: BackendFeatureMode::PassThrough,
                blocked_domains: BackendFeatureMode::PassThrough,
                ordered_sources: true,
                usage: true,
                terminal_incomplete: true,
                timeout: true,
                cancellation: true,
                result_bounds: BackendFeatureMode::PassThrough,
            },
        },
    ]
}

/// The policy the runtime searches under when nothing overrides it.
#[must_use]
pub fn default_policy() -> WebSearchPolicy {
    WebSearchPolicy {
        preferred_backends: default_backend_order(),
        backend_policies: default_backend_policies(),
        ..WebSearchPolicy::default()
    }
}

/// The backends a pinned name asks for, if it pins one.
///
/// # Errors
///
/// Returns [`UnknownSearchBackendError`] when a name is set and names nothing,
/// rather than quietly falling back to the default order: somebody who pinned a
/// backend wants that backend.
pub fn preferred_backends_override(
    raw: Option<&str>,
) -> Result<Option<Vec<SearchBackendId>>, UnknownSearchBackendError> {
    let Some(value) = raw.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match value {
        EXA_SEARCH => Ok(Some(vec![exa_search()])),
        PERPLEXITY_SEARCH => Ok(Some(vec![perplexity_search()])),
        PARALLEL_SEARCH => Ok(Some(vec![parallel_search()])),
        _ => Err(UnknownSearchBackendError(value.to_owned())),
    }
}

/// The backend one search is put to.
///
/// # Errors
///
/// Returns [`UnknownSearchBackendError`] when the pinned name names nothing.
pub fn selected_backend(raw: Option<&str>) -> Result<SearchBackendId, UnknownSearchBackendError> {
    if let Some(pinned) = preferred_backends_override(raw)?
        && let Some(first) = pinned.into_iter().next()
    {
        return Ok(first);
    }
    Ok(default_backend())
}

/// What the gateway calls the tool that runs this backend's search.
///
/// # Errors
///
/// Returns [`UnknownSearchBackendError`] for a backend the runtime does not offer.
pub fn selected_tool_name(backend: &SearchBackendId) -> Result<&'static str, UnknownSearchBackendError> {
    match backend.as_str() {
        EXA_SEARCH => Ok("exa_search"),
        PERPLEXITY_SEARCH => Ok("perplexity_search"),
        PARALLEL_SEARCH => Ok("parallel_search"),
        other => Err(UnknownSearchBackendError(other.to_owned())),
    }
}

/// One search, as the backend that will run it is told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderToolInput {
    /// Which backend is being asked.
    pub backend: SearchBackendId,
    /// Search nowhere but these domains.
    pub allowed_domains: Vec<String>,
    /// Search anywhere but these domains.
    pub blocked_domains: Vec<String>,
    /// How many results to keep.
    pub max_results: u8,
    /// How much the answer may cost in tokens.
    pub max_output_tokens: u32,
    /// How much of the pages may be quoted back.
    pub max_output_chars: usize,
}

/// Why a search could not be described to a backend.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderToolError {
    /// Both domain filters were set.
    #[error(transparent)]
    Conflicting(#[from] ConflictingDomainFiltersError),
    /// The backend is not one the runtime offers.
    #[error(transparent)]
    Unknown(#[from] UnknownSearchBackendError),
}

/// The `tools` array that asks one backend to run one search.
///
/// # Errors
///
/// Returns [`ConflictingDomainFiltersError`] when both filters are set, and
/// [`UnknownSearchBackendError`] for a backend the runtime does not offer.
pub fn provider_tools_json(input: &ProviderToolInput) -> Result<String, ProviderToolError> {
    Ok(Value::Array(provider_tools(input)?).to_string())
}

/// The `tools` array that asks one backend to run one search, unencoded.
///
/// A caller that builds its body as a value needs the value, and the text is that value written
/// down.
///
/// # Errors
///
/// Returns [`ConflictingDomainFiltersError`] when both filters are set, and
/// [`UnknownSearchBackendError`] for a backend the runtime does not offer.
#[expect(
    clippy::expect_used,
    reason = "a provider tool of strings and numbers always serializes"
)]
pub fn provider_tools(input: &ProviderToolInput) -> Result<Vec<Value>, ProviderToolError> {
    if !input.allowed_domains.is_empty() && !input.blocked_domains.is_empty() {
        return Err(ProviderToolError::Conflicting(ConflictingDomainFiltersError));
    }
    let (id, args) = match input.backend.as_str() {
        EXA_SEARCH => {
            let (include_domains, exclude_domains) = if input.allowed_domains.is_empty() {
                (None, filtered(input))
            } else {
                (filtered(input), None)
            };
            (
                "gateway.exa_search",
                ProviderArgs::Exa(ExaArgs {
                    num_results: input.max_results,
                    include_domains,
                    exclude_domains,
                    contents: ExaContents { highlights: true },
                }),
            )
        }
        PERPLEXITY_SEARCH => (
            "gateway.perplexity_search",
            ProviderArgs::Perplexity(PerplexityArgs {
                max_results: input.max_results,
                max_tokens: input.max_output_tokens,
                search_domain_filter: filtered(input)
                    .map(|domains| perplexity_domains(domains, input.allowed_domains.is_empty())),
            }),
        ),
        PARALLEL_SEARCH => {
            let (include_domains, exclude_domains) = if input.allowed_domains.is_empty() {
                (None, filtered(input))
            } else {
                (filtered(input), None)
            };
            (
                "gateway.parallel_search",
                ProviderArgs::Parallel(ParallelArgs {
                    mode: "one-shot",
                    max_results: input.max_results,
                    source_policy: filtered(input).map(|_| SourcePolicy {
                        include_domains,
                        exclude_domains,
                    }),
                    excerpts: Excerpts {
                        max_chars_total: input.max_output_chars,
                    },
                }),
            )
        }
        other => {
            return Err(ProviderToolError::Unknown(UnknownSearchBackendError(other.to_owned())));
        }
    };
    let name = selected_tool_name(&input.backend).map_err(ProviderToolError::Unknown)?;
    let tool = ProviderTool {
        kind: "provider",
        id,
        name,
        args,
    };
    Ok(vec![
        serde_json::to_value(&tool).expect("a provider tool of strings and numbers always serializes"),
    ])
}

/// One provider tool, as the gateway reads it.
#[derive(Serialize)]
struct ProviderTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'static str,
    name: &'static str,
    args: ProviderArgs<'a>,
}

/// What each backend is told about the search.
#[derive(Serialize)]
#[serde(untagged)]
enum ProviderArgs<'a> {
    Exa(ExaArgs<'a>),
    Perplexity(PerplexityArgs),
    Parallel(ParallelArgs<'a>),
}

#[derive(Serialize)]
struct ExaArgs<'a> {
    #[serde(rename = "numResults")]
    num_results: u8,
    #[serde(rename = "includeDomains", skip_serializing_if = "Option::is_none")]
    include_domains: Option<&'a [String]>,
    #[serde(rename = "excludeDomains", skip_serializing_if = "Option::is_none")]
    exclude_domains: Option<&'a [String]>,
    contents: ExaContents,
}

#[derive(Serialize)]
struct ExaContents {
    highlights: bool,
}

#[derive(Serialize)]
struct PerplexityArgs {
    #[serde(rename = "maxResults")]
    max_results: u8,
    #[serde(rename = "maxTokens")]
    max_tokens: u32,
    #[serde(rename = "searchDomainFilter", skip_serializing_if = "Option::is_none")]
    search_domain_filter: Option<Vec<String>>,
}

#[derive(Serialize)]
struct ParallelArgs<'a> {
    mode: &'static str,
    #[serde(rename = "maxResults")]
    max_results: u8,
    #[serde(rename = "sourcePolicy", skip_serializing_if = "Option::is_none")]
    source_policy: Option<SourcePolicy<'a>>,
    excerpts: Excerpts,
}

#[derive(Serialize)]
struct SourcePolicy<'a> {
    #[serde(rename = "includeDomains", skip_serializing_if = "Option::is_none")]
    include_domains: Option<&'a [String]>,
    #[serde(rename = "excludeDomains", skip_serializing_if = "Option::is_none")]
    exclude_domains: Option<&'a [String]>,
}

#[derive(Serialize)]
struct Excerpts {
    #[serde(rename = "maxCharsTotal")]
    max_chars_total: usize,
}

/// Whichever filter was asked for, if either was.
fn filtered(input: &ProviderToolInput) -> Option<&[String]> {
    if !input.allowed_domains.is_empty() {
        return Some(&input.allowed_domains);
    }
    if !input.blocked_domains.is_empty() {
        return Some(&input.blocked_domains);
    }
    None
}

/// Perplexity takes one list and reads a leading `-` as "not this one".
fn perplexity_domains(domains: &[String], blocked: bool) -> Vec<String> {
    domains
        .iter()
        .map(|domain| if blocked { format!("-{domain}") } else { domain.clone() })
        .collect()
}

/// How the shipped `web_search` tool advertises itself to the gateway.
///
/// It guards that slice with an `InvalidGatewayAdvertisement` error for a rendering that is not
/// a bracketed array. Here the entries are values before they are text, so the bare span is
/// what gets rendered and there is no bracket to strip or to check: the error has no case left
/// to describe.
///
/// # Errors
///
/// Returns [`ProviderToolError::Unknown`] when `pinned` names a backend the runtime does
/// not offer.
pub fn web_search_gateway_advertisement(pinned: Option<&str>) -> Result<String, ProviderToolError> {
    let policy = WebSearchPolicy::default();
    let entries = provider_tools(&ProviderToolInput {
        backend: selected_backend(pinned)?,
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        max_results: policy.budget.max_results,
        max_output_tokens: policy.budget.max_output_tokens,
        max_output_chars: policy.budget.max_output_chars,
    })?;
    Ok(entries.iter().map(Value::to_string).collect::<Vec<_>>().join(","))
}

#[cfg(test)]
mod tests;
