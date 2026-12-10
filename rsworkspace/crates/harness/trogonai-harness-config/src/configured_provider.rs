//! Named provider connections parsed from settings, in any of the configured
//! wire protocols.

use std::collections::HashSet;
use std::net::Ipv6Addr;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use trogonai_harness_auth::configured_credentials::{ConfiguredCredentialSlot, ConfiguredProviderCredentials};
use trogonai_harness_gateway::chat_completions_protocol::{
    SystemMessages as WireSystemMessages, ToolChoiceMode as Wire,
};
use trogonai_harness_gateway::{
    AnthropicVersion, CacheTtl, RefusalFallback, SessionHeader, ThinkingBinding, ThinkingMode, UnknownOutcome,
};
use trogonai_harness_types::provider::ConfiguredProviderRegistry;
use trogonai_harness_types::{EffortName, ModelId};

mod constants;
pub use constants::{
    ANTHROPIC_API_KEY_ENV, ANTHROPIC_PROVIDER_ID, MAX_ID_BYTES, MAX_MODEL_BYTES, OPENCODE_API_KEY_ENV,
    OPENCODE_GO_PROVIDER_ID, OPENCODE_PROVIDER_ID, OPENROUTER_API_KEY_ENV, OPENROUTER_FREE_MODEL,
    OPENROUTER_PROVIDER_ID,
};
use constants::{
    ANTHROPIC_PROTOCOL, CHAT_PROTOCOL, MAX_ENV_BYTES, MAX_FALLBACK_MODELS, MAX_JSON_BYTES, MAX_MODELS, MAX_PROVIDERS,
    MAX_REASONING_EFFORTS, MAX_REQUEST_INTERVAL, MAX_URL_BYTES, OPENCODE_SESSION_HEADER, RESPONSES_PROTOCOL,
};

/// Why a providers object did not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// The input is not JSON.
    #[error("invalid json")]
    InvalidJson,
    /// The JSON names the same key twice.
    #[error("duplicate field")]
    DuplicateField,
    /// A bounded limit was exceeded.
    #[error("limit exceeded")]
    LimitExceeded,
    /// A value is not an object where one is required.
    #[error("invalid object")]
    InvalidObject,
    /// A field is not one the schema allows.
    #[error("unknown field")]
    UnknownField,
    /// A required field is absent.
    #[error("missing field")]
    MissingField,
    /// A provider id is malformed.
    #[error("invalid provider id")]
    InvalidProviderId,
    /// A provider id is reserved for a built-in route.
    #[error("reserved provider id")]
    ReservedProviderId,
    /// The protocol is not one the runtime supports.
    #[error("invalid protocol")]
    InvalidProtocol,
    /// A base URL is malformed.
    #[error("invalid base url")]
    InvalidBaseUrl,
    /// A base URL uses HTTP outside localhost.
    #[error("insecure base url")]
    InsecureBaseUrl,
    /// An auth block is malformed.
    #[error("invalid auth")]
    InvalidAuth,
    /// An environment variable name is malformed.
    #[error("invalid environment name")]
    InvalidEnvironmentName,
    /// A tool-choice mode is not omit or send.
    #[error("invalid tool choice mode")]
    InvalidToolChoiceMode,
    /// A system-messages layout is not separate or single.
    #[error("invalid system messages")]
    InvalidSystemMessages,
    /// `reasoning_effort` is not a provider's effort word.
    #[error("invalid reasoning effort")]
    InvalidReasoningEffort,
    /// A model id is malformed.
    #[error("invalid model id")]
    InvalidModelId,
    /// Model metadata is malformed.
    #[error("invalid model metadata")]
    InvalidModelMetadata,
    /// An API version is not a `YYYY-MM-DD` date.
    #[error("invalid anthropic version")]
    InvalidAnthropicVersion,
    /// A thinking-binding mode is not drop or off.
    #[error("invalid thinking binding")]
    InvalidThinkingBinding,
    /// A cache lifetime is not `5m` or `1h`.
    #[error("invalid cache ttl")]
    InvalidCacheTtl,
    /// The auth type is one the provider's protocol does not use.
    #[error("auth type not supported by protocol")]
    AuthNotSupportedByProtocol,
    /// `fallback_models` was not a list of distinct model ids.
    #[error("invalid fallback models")]
    InvalidFallbackModels,
    /// `min_request_interval_ms` was not a positive whole number.
    #[error("invalid request interval")]
    InvalidRequestInterval,
    /// `unknown_outcome` is not `retry` or `stop`.
    #[error("invalid unknown outcome")]
    InvalidUnknownOutcome,
    /// `plan_usage` names no plan-usage format the runtime reads.
    #[error("invalid plan usage")]
    InvalidPlanUsage,
    /// `list_models` was not `true` or `false`.
    #[error("invalid list models")]
    InvalidListModels,
    /// `session_header` was not a lowercase header name.
    #[error("invalid session header")]
    InvalidSessionHeader,
    /// `session_header` names a header the runtime already sends, such as
    /// the one that carries the credential.
    #[error("session header names a header the runtime already sends")]
    OwnedSessionHeader,
}

/// The wire protocol a configured provider speaks.
///
/// Each variant carries the settings only that protocol has, so a definition
/// cannot hold a chat-completions option on an Anthropic provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protocol {
    /// OpenAI-compatible chat completions.
    OpenaiChatCompletions {
        /// How tool choice is forwarded.
        tool_choice_mode: ToolChoiceMode,
        /// How instructions are laid out as system messages.
        system_messages: SystemMessages,
        /// The `reasoning_effort` every request carries, when the definition
        /// names one.
        reasoning_effort: Option<EffortName>,
        /// Models a router may answer with, in order, when the selected one
        /// fails.
        fallback_models: Vec<ModelId>,
        /// Whether the provider is asked what it serves at
        /// `GET {base_url}/models`.
        list_models: bool,
    },
    /// The Anthropic Messages API.
    AnthropicMessages {
        /// The `anthropic-version` header value.
        anthropic_version: AnthropicVersion,
        /// What to ask about thinking the API can no longer verify.
        thinking_binding: ThinkingBinding,
        /// How long the cache entries a request writes live.
        cache_ttl: CacheTtl,
    },
    /// The OpenAI Responses API.
    OpenaiResponses {
        /// Whether the provider is asked what it serves at
        /// `GET {base_url}/models`.
        list_models: bool,
    },
}

impl Protocol {
    /// The name settings use for this protocol.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::OpenaiChatCompletions { .. } => CHAT_PROTOCOL,
            Self::AnthropicMessages { .. } => ANTHROPIC_PROTOCOL,
            Self::OpenaiResponses { .. } => RESPONSES_PROTOCOL,
        }
    }
}

/// How tool choice is forwarded to the upstream API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolChoiceMode {
    /// Omit tool choice from the request.
    #[default]
    Omit,
    /// Send tool choice through.
    Send,
}

/// How a chat-completions provider is sent the request's instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SystemMessages {
    /// One system message per instruction, in order.
    #[default]
    Separate,
    /// Every instruction in one leading system message. For servers whose
    /// chat template refuses a system message anywhere but first, such as
    /// Qwen's.
    Single,
}

/// A credential slot, never a credential value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    /// No Authorization header is sent.
    None,
    /// Read the bearer token from this environment variable at send time.
    Bearer(String),
    /// Read the key from this environment variable at send time and send it
    /// in the `x-api-key` header.
    ApiKeyHeader(String),
}

/// Optional limits and capabilities for one model on a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelMetadata {
    /// The model id this row describes.
    pub id: String,
    /// The model context window, when known.
    pub context_window: Option<u32>,
    /// The model output token cap, when known.
    pub max_output_tokens: Option<u32>,
    /// Whether the model supports tool use, when known.
    pub supports_tool_use: Option<bool>,
    /// Whether the model supports vision, when known.
    pub supports_vision: Option<bool>,
    /// The name a person is shown for the model, when one is known. Not a
    /// setting: it comes from a built-in definition or from the provider.
    pub display_name: Option<String>,
    /// The reasoning effort levels the model accepts, when it names any.
    pub reasoning_efforts: Vec<EffortName>,
    /// How the model is asked to think.
    pub thinking: ThinkingMode,
    /// Whether a request the model's safety classifier declines is answered
    /// by another model. Off unless the definition turns it on.
    pub refusal_fallback: RefusalFallback,
}

/// One named provider connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// The case-sensitive provider id.
    pub id: String,
    /// The wire protocol.
    pub protocol: Protocol,
    /// The validated API prefix without a trailing slash.
    pub base_url: String,
    /// Which credential slot to resolve at send time.
    pub auth: Auth,
    /// An optional reviewer model id.
    pub reviewer_model: Option<String>,
    /// Per-model metadata keyed by model id.
    pub model_metadata: Vec<ModelMetadata>,
    /// The model used when the profile has saved none for this provider.
    ///
    /// Only a built-in definition names one: a provider a person declares
    /// says which model to use under the profile's `models` key.
    pub default_model: Option<String>,
    /// The shortest gap between two requests to this provider, when the
    /// definition asks for one.
    pub min_request_interval: Option<Duration>,
    /// The header each turn carries the conversation id in, when the
    /// provider asks for one.
    pub session_header: Option<SessionHeader>,
    /// Whether a request the provider may already have served is sent again.
    pub unknown_outcome: UnknownOutcome,
    /// How the provider reports plan limits, when it has a plan to report.
    pub plan_usage: Option<PlanUsage>,
}

/// A format a provider reports its plan limits in.
///
/// One variant per format the runtime reads, so a definition cannot name a
/// format nothing parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanUsage {
    /// OpenCode Go: `GET .../v1/usage` answers a 5-hour, a weekly and a
    /// monthly meter.
    Opencode,
}

impl PlanUsage {
    /// The name settings use for this format.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Opencode => "opencode",
        }
    }
}

/// Providers that exist without being declared.
///
/// They are ordinary definitions, so a saved session binds to one exactly as
/// it binds to a declared provider, and declaring the same id in settings
/// replaces the built-in one.
fn builtins() -> &'static [Definition] {
    static BUILTINS: std::sync::OnceLock<Vec<Definition>> = std::sync::OnceLock::new();
    BUILTINS.get_or_init(|| {
        let efforts: Vec<EffortName> = ["low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .map(|name| EffortName::new(name).expect("a well-formed effort name"))
            .collect();
        let model = |id: &str, name: &str| ModelMetadata {
            id: id.to_owned(),
            display_name: Some(name.to_owned()),
            context_window: Some(1_000_000),
            max_output_tokens: Some(128_000),
            supports_tool_use: Some(true),
            supports_vision: Some(true),
            reasoning_efforts: efforts.clone(),
            thinking: ThinkingMode::Adaptive,
            refusal_fallback: RefusalFallback::Off,
        };
        vec![
            Definition {
                id: ANTHROPIC_PROVIDER_ID.to_owned(),
                protocol: Protocol::AnthropicMessages {
                    anthropic_version: AnthropicVersion::default(),
                    thinking_binding: ThinkingBinding::DropMismatched,
                    cache_ttl: CacheTtl::FiveMinutes,
                },
                base_url: "https://api.anthropic.com/v1".to_owned(),
                auth: Auth::ApiKeyHeader(ANTHROPIC_API_KEY_ENV.to_owned()),
                reviewer_model: Some("claude-haiku-5-5".to_owned()),
                model_metadata: vec![
                    model("claude-opus-5-5", "Claude Opus 5.5"),
                    model("claude-fable-5-2", "Claude Fable 5.2"),
                    model("claude-sonnet-5-5", "Claude Sonnet 5.5"),
                    model("claude-haiku-5-5", "Claude Haiku 5.5"),
                ],
                default_model: Some("claude-opus-5-5".to_owned()),
                min_request_interval: None,
                session_header: None,
                unknown_outcome: UnknownOutcome::Retry,
                plan_usage: None,
            },
            Definition {
                id: OPENROUTER_PROVIDER_ID.to_owned(),
                protocol: Protocol::OpenaiChatCompletions {
                    system_messages: SystemMessages::Separate,
                    reasoning_effort: None,
                    tool_choice_mode: ToolChoiceMode::Omit,
                    // None by default: a person paying for a model has not agreed
                    // to be answered by a different one.
                    fallback_models: Vec::new(),
                    list_models: false,
                },
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                auth: Auth::Bearer(OPENROUTER_API_KEY_ENV.to_owned()),
                reviewer_model: None,
                model_metadata: vec![ModelMetadata {
                    id: OPENROUTER_FREE_MODEL.to_owned(),
                    display_name: Some("Free models (OpenRouter)".to_owned()),
                    // The router answers with a different model each request, so
                    // these are what the smaller free models manage, not what the
                    // largest does: compaction that assumes more would overflow
                    // whichever smaller model the next request lands on.
                    context_window: Some(32_768),
                    max_output_tokens: Some(8_192),
                    supports_tool_use: Some(true),
                    supports_vision: Some(false),
                    reasoning_efforts: Vec::new(),
                    thinking: ThinkingMode::default(),
                    refusal_fallback: RefusalFallback::Off,
                }],
                default_model: Some(OPENROUTER_FREE_MODEL.to_owned()),
                // Adaptive pacing learns the free tier's limit from its refusals.
                min_request_interval: None,
                session_header: None,
                unknown_outcome: UnknownOutcome::Retry,
                plan_usage: None,
            },
            opencode(OPENCODE_PROVIDER_ID, "https://opencode.ai/inference/openai/v1"),
            opencode(OPENCODE_GO_PROVIDER_ID, "https://opencode.ai/inference/go/openai/v1"),
        ]
    })
}

/// One built-in OpenCode provider.
///
/// OpenCode translates every API to every model it serves, so the
/// chat-completions endpoint reaches all of them. Its listing names each
/// model's limits, so none is declared here. There is no default model:
/// the free models answer only OpenCode's own client, and a paid one chosen
/// here would bill a person who never chose it.
fn opencode(id: &str, base_url: &str) -> Definition {
    Definition {
        id: id.to_owned(),
        protocol: Protocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: true,
        },
        base_url: base_url.to_owned(),
        auth: Auth::Bearer(OPENCODE_API_KEY_ENV.to_owned()),
        reviewer_model: None,
        model_metadata: Vec::new(),
        default_model: None,
        unknown_outcome: UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: Some(SessionHeader::new(OPENCODE_SESSION_HEADER).expect("a well-formed session header")),
        // Only the Go subscription has allowance windows to report.
        plan_usage: (id == OPENCODE_GO_PROVIDER_ID).then_some(PlanUsage::Opencode),
    }
}

impl Definition {
    /// Where the provider reports its plan limits, when its definition says
    /// it has any.
    ///
    /// OpenCode serves its usage report beside the APIs rather than under
    /// one: a base URL ending in `/openai/v1` reads `.../v1/usage`, and any
    /// other base reads `{base_url}/usage`.
    #[must_use]
    pub fn plan_usage_url(&self) -> Option<String> {
        match self.plan_usage? {
            PlanUsage::Opencode => Some(match self.base_url.strip_suffix("/openai/v1") {
                Some(root) => format!("{root}/v1/usage"),
                None => format!("{}/usage", self.base_url),
            }),
        }
    }

    /// Carries the validated profile binding into its provider implementation.
    #[must_use]
    pub fn provider_spec(&self) -> trogonai_harness_gateway::ConfiguredProviderSpec {
        trogonai_harness_gateway::ConfiguredProviderSpec {
            min_request_interval: self.min_request_interval,
            id: self.id.clone(),
            base_url: self.base_url.clone(),
            auth: match self.auth {
                Auth::None => trogonai_harness_gateway::ConfiguredAuth::None,
                Auth::Bearer(_) => trogonai_harness_gateway::ConfiguredAuth::Bearer,
                Auth::ApiKeyHeader(_) => trogonai_harness_gateway::ConfiguredAuth::ApiKeyHeader,
            },
            protocol: match &self.protocol {
                Protocol::OpenaiChatCompletions {
                    tool_choice_mode,
                    system_messages,
                    reasoning_effort,
                    fallback_models,
                    list_models,
                } => trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
                    tool_choice_mode: match tool_choice_mode {
                        ToolChoiceMode::Omit => Wire::Omit,
                        ToolChoiceMode::Send => Wire::Send,
                    },
                    system_messages: match system_messages {
                        SystemMessages::Separate => WireSystemMessages::Separate,
                        SystemMessages::Single => WireSystemMessages::Single,
                    },
                    reasoning_effort: reasoning_effort.clone(),
                    fallback_models: fallback_models.clone(),
                    list_models: *list_models,
                },
                Protocol::AnthropicMessages {
                    anthropic_version,
                    thinking_binding,
                    cache_ttl,
                } => trogonai_harness_gateway::ConfiguredProtocol::AnthropicMessages(
                    trogonai_harness_gateway::AnthropicMessagesOptions {
                        version: anthropic_version.clone(),
                        thinking_binding: *thinking_binding,
                        cache_ttl: *cache_ttl,
                    },
                ),
                Protocol::OpenaiResponses { list_models } => {
                    trogonai_harness_gateway::ConfiguredProtocol::OpenaiResponses {
                        list_models: *list_models,
                    }
                }
            },
            reviewer_model: self.reviewer_model.clone(),
            binding_identity: self.binding_identity(),
            session_header: self.session_header.clone(),
            unknown_outcome: self.unknown_outcome,
            model_metadata: self
                .model_metadata
                .iter()
                .map(|metadata| trogonai_harness_gateway::ConfiguredModelMetadata {
                    id: metadata.id.clone(),
                    context_window: metadata.context_window,
                    max_output_tokens: metadata.max_output_tokens,
                    supports_tool_use: metadata.supports_tool_use,
                    supports_vision: metadata.supports_vision,
                    display_name: metadata.display_name.clone(),
                    reasoning_efforts: metadata
                        .reasoning_efforts
                        .iter()
                        .map(|effort| effort.as_str().to_owned())
                        .collect(),
                    thinking: metadata.thinking,
                    refusal_fallback: metadata.refusal_fallback,
                })
                .collect(),
        }
    }

    /// The URL a turn is posted to under this provider's protocol.
    #[must_use]
    pub fn request_url(&self) -> String {
        match self.protocol {
            Protocol::OpenaiChatCompletions { .. } => format!("{}/chat/completions", self.base_url),
            Protocol::AnthropicMessages { .. } => format!("{}/messages", self.base_url),
            Protocol::OpenaiResponses { .. } => format!("{}/responses", self.base_url),
        }
    }

    /// Returns borrowed metadata for `id`, when present.
    #[must_use]
    pub fn model(&self, id: &str) -> Option<&ModelMetadata> {
        if id.len() > MAX_MODEL_BYTES {
            return None;
        }
        self.model_metadata.iter().find(|metadata| metadata.id == id)
    }

    /// Non-secret route provenance stable across credential rotation in the same
    /// environment slot.
    #[must_use]
    pub fn binding_identity(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"trogonai-configured-provider-v1");
        hash_part(&mut hash, &self.id);
        // The API version, the per-protocol options and the session header
        // are left out on purpose: changing them does not change which
        // endpoint and credential slot a saved session was bound to.
        hash_part(&mut hash, self.protocol.name());
        hash_part(&mut hash, &self.base_url);
        match &self.auth {
            Auth::None => {
                hash_part(&mut hash, "none");
            }
            Auth::Bearer(env) => {
                hash_part(&mut hash, "bearer");
                hash_part(&mut hash, env);
            }
            Auth::ApiKeyHeader(env) => {
                hash_part(&mut hash, "x-api-key");
                hash_part(&mut hash, env);
            }
        }
        hash.finalize().into()
    }
}

/// Owned registry of configured providers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Registry {
    /// Every provider the settings declare, in object iteration order.
    ///
    /// Built-in providers are not listed here; [`Registry::get`] and
    /// [`Registry::all`] answer for them.
    pub definitions: Vec<Definition>,
}

impl ConfiguredProviderRegistry for Registry {
    fn binding_identity(&self, id: &str) -> Option<[u8; 32]> {
        self.get(id).map(Definition::binding_identity)
    }
}

impl ConfiguredProviderCredentials for Registry {
    fn credential_slot(&self, label: &str) -> Option<ConfiguredCredentialSlot> {
        self.get(label).map(|definition| match &definition.auth {
            Auth::None => ConfiguredCredentialSlot::None,
            Auth::Bearer(env_var) => ConfiguredCredentialSlot::Bearer {
                env_var: env_var.clone(),
            },
            Auth::ApiKeyHeader(env_var) => ConfiguredCredentialSlot::ApiKeyHeader {
                env_var: env_var.clone(),
            },
        })
    }
}

impl Registry {
    /// Parses the providers object itself, not the surrounding settings object.
    ///
    /// `providers` must come from a parser that rejects duplicate keys at all
    /// depths; serde_json alone cannot retain evidence of duplicates already
    /// discarded during an earlier parse.
    pub fn parse(providers: &Value) -> Result<Self, ParseError> {
        let object = providers.as_object().ok_or(ParseError::InvalidObject)?;
        if object.len() > MAX_PROVIDERS {
            return Err(ParseError::LimitExceeded);
        }
        let mut definitions = Vec::with_capacity(object.len());
        for (id, value) in object {
            definitions.push(parse_definition(id, value)?);
        }
        Ok(Self { definitions })
    }

    /// Parses a raw providers object with duplicate rejection and size bounds.
    pub fn parse_json(json: &str) -> Result<Self, ParseError> {
        if json.len() > MAX_JSON_BYTES {
            return Err(ParseError::LimitExceeded);
        }
        guard_json_input(json)?;
        let value: Value = serde_json::from_str(json).map_err(|_| ParseError::InvalidJson)?;
        Self::parse(&value)
    }

    /// Returns a borrow valid until the registry is dropped. IDs are case-sensitive.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Definition> {
        if id.len() > MAX_ID_BYTES {
            return None;
        }
        // A declared provider replaces the built-in one of the same id.
        self.definitions
            .iter()
            .chain(builtins())
            .find(|definition| definition.id == id)
    }

    /// Records what a provider said about a model its definition does not
    /// describe. Held in memory only: nothing writes a registry to settings.
    ///
    /// A model the definition already describes keeps that description, and
    /// an unknown provider is left alone. Model rows are not part of a
    /// provider's binding, so sessions saved against it still resume.
    pub fn describe_model(&mut self, provider: &str, described: &trogonai_harness_gateway::ConfiguredModelMetadata) {
        let Some(definition) = self.get(provider) else {
            return;
        };
        let known = definition.model(&described.id);
        // A model the definition describes keeps its description. The one
        // thing the provider may add is a name, where the definition has none.
        let names_it = known.is_some_and(|row| row.display_name.is_none()) && described.display_name.is_some();
        if (known.is_some() && !names_it)
            || (known.is_none()
                && (definition.model_metadata.len() >= MAX_MODELS || validate_model_id(&described.id).is_err()))
        {
            return;
        }
        let row = ModelMetadata {
            id: described.id.clone(),
            context_window: described.context_window,
            max_output_tokens: described.max_output_tokens,
            supports_tool_use: described.supports_tool_use,
            supports_vision: described.supports_vision,
            display_name: described.display_name.clone(),
            // A level that is not a well-formed effort name is dropped, as
            // one in settings would have been refused.
            reasoning_efforts: described
                .reasoning_efforts
                .iter()
                .filter_map(|effort| EffortName::new(effort).ok())
                .collect(),
            thinking: described.thinking,
            refusal_fallback: described.refusal_fallback,
        };
        // A built-in provider becomes a held copy, which `get` prefers.
        if !self.definitions.iter().any(|declared| declared.id == provider) {
            let held = definition.clone();
            self.definitions.push(held);
        }
        let held = self
            .definitions
            .iter_mut()
            .find(|declared| declared.id == provider)
            .expect("the definition was just held");
        match held.model_metadata.iter_mut().find(|existing| existing.id == row.id) {
            Some(existing) => existing.display_name = row.display_name,
            None => held.model_metadata.push(row),
        }
    }

    /// The model a provider uses until the profile saves one for it.
    #[must_use]
    pub fn default_model(&self, id: &str) -> Option<&str> {
        self.get(id)?.default_model.as_deref()
    }

    /// Every provider this registry answers for: the declared ones, then the
    /// built-in ones no declaration replaces.
    pub fn all(&self) -> impl Iterator<Item = &Definition> {
        self.definitions.iter().chain(
            builtins()
                .iter()
                .filter(|builtin| !self.definitions.iter().any(|declared| declared.id == builtin.id)),
        )
    }
}

/// Validates a provider id.
pub fn validate_id(id: &str) -> Result<(), ParseError> {
    if id.len() > MAX_ID_BYTES {
        return Err(ParseError::LimitExceeded);
    }
    let Some(first) = id.chars().next() else {
        return Err(ParseError::InvalidProviderId);
    };
    if !first.is_ascii_alphabetic() {
        return Err(ParseError::InvalidProviderId);
    }
    for byte in id.bytes() {
        if !byte.is_ascii_alphanumeric() && byte != b'_' && byte != b'-' {
            return Err(ParseError::InvalidProviderId);
        }
    }
    for reserved in ["gateway", "codex", "grok"] {
        if id.eq_ignore_ascii_case(reserved) {
            return Err(ParseError::ReservedProviderId);
        }
    }
    Ok(())
}

/// Validates a model id.
pub fn validate_model_id(id: &str) -> Result<(), ParseError> {
    if id.len() > MAX_MODEL_BYTES {
        return Err(ParseError::LimitExceeded);
    }
    if id.is_empty() || !id.is_ascii() {
        return Err(ParseError::InvalidModelId);
    }
    if id.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n')).len() != id.len() {
        return Err(ParseError::InvalidModelId);
    }
    for byte in id.bytes() {
        if byte < 0x20 || byte == 0x7f {
            return Err(ParseError::InvalidModelId);
        }
    }
    Ok(())
}

fn parse_definition(id: &str, value: &Value) -> Result<Definition, ParseError> {
    validate_id(id)?;
    check_fields(
        value,
        &[
            "protocol",
            "base_url",
            "auth",
            "tool_choice_mode",
            "system_messages",
            "reasoning_effort",
            "fallback_models",
            "anthropic_version",
            "thinking_binding",
            "cache_ttl",
            "reviewer_model",
            "model_metadata",
            "min_request_interval_ms",
            "session_header",
            "unknown_outcome",
            "list_models",
            "plan_usage",
        ],
    )?;
    let object = value.as_object().ok_or(ParseError::InvalidObject)?;
    let kind = match required(value, "protocol")?.as_str() {
        Some(CHAT_PROTOCOL) => ProtocolKind::ChatCompletions,
        Some(ANTHROPIC_PROTOCOL) => ProtocolKind::AnthropicMessages,
        Some(RESPONSES_PROTOCOL) => ProtocolKind::Responses,
        _ => return Err(ParseError::InvalidProtocol),
    };
    // A setting of another protocol is as unknown here as a misspelt one.
    let foreign: &[&str] = match kind {
        ProtocolKind::AnthropicMessages => &[
            "tool_choice_mode",
            "system_messages",
            "reasoning_effort",
            "fallback_models",
            "list_models",
            "plan_usage",
        ],
        ProtocolKind::ChatCompletions => &["anthropic_version", "thinking_binding", "cache_ttl"],
        ProtocolKind::Responses => &[
            "tool_choice_mode",
            "system_messages",
            "fallback_models",
            "plan_usage",
            "anthropic_version",
            "thinking_binding",
            "cache_ttl",
        ],
    };
    if foreign.iter().any(|name| object.contains_key(*name)) {
        return Err(ParseError::UnknownField);
    }
    let url = required(value, "base_url")?;
    let base_url = validate_url(url.as_str().ok_or(ParseError::InvalidBaseUrl)?)?;
    let auth = parse_auth(required(value, "auth")?)?;
    if matches!(auth, Auth::ApiKeyHeader(_)) && kind != ProtocolKind::AnthropicMessages {
        return Err(ParseError::AuthNotSupportedByProtocol);
    }
    let list_models = match object.get("list_models") {
        None => false,
        Some(value) => value.as_bool().ok_or(ParseError::InvalidListModels)?,
    };
    let protocol = match kind {
        ProtocolKind::Responses => Protocol::OpenaiResponses { list_models },
        ProtocolKind::AnthropicMessages => Protocol::AnthropicMessages {
            anthropic_version: match object.get("anthropic_version") {
                None => AnthropicVersion::default(),
                Some(version) => version
                    .as_str()
                    .and_then(|raw| AnthropicVersion::new(raw).ok())
                    .ok_or(ParseError::InvalidAnthropicVersion)?,
            },
            thinking_binding: match object.get("thinking_binding").map(Value::as_str) {
                None | Some(Some("drop")) => ThinkingBinding::DropMismatched,
                Some(Some("off")) => ThinkingBinding::Unmanaged,
                Some(_) => return Err(ParseError::InvalidThinkingBinding),
            },
            cache_ttl: match object.get("cache_ttl").map(Value::as_str) {
                None | Some(Some("5m")) => CacheTtl::FiveMinutes,
                Some(Some("1h")) => CacheTtl::OneHour,
                Some(_) => return Err(ParseError::InvalidCacheTtl),
            },
        },
        ProtocolKind::ChatCompletions => Protocol::OpenaiChatCompletions {
            tool_choice_mode: match object.get("tool_choice_mode").map(Value::as_str) {
                None | Some(Some("omit")) => ToolChoiceMode::Omit,
                Some(Some("send")) => ToolChoiceMode::Send,
                Some(_) => return Err(ParseError::InvalidToolChoiceMode),
            },
            system_messages: match object.get("system_messages").map(Value::as_str) {
                None | Some(Some("separate")) => SystemMessages::Separate,
                Some(Some("single")) => SystemMessages::Single,
                Some(_) => return Err(ParseError::InvalidSystemMessages),
            },
            reasoning_effort: match object.get("reasoning_effort") {
                None => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .and_then(|raw| EffortName::new(raw).ok())
                        .ok_or(ParseError::InvalidReasoningEffort)?,
                ),
            },
            fallback_models: match object.get("fallback_models") {
                None => Vec::new(),
                Some(models) => parse_fallback_models(models)?,
            },
            list_models,
        },
    };
    let reviewer_model = if let Some(model_value) = object.get("reviewer_model") {
        let model_id = model_value.as_str().ok_or(ParseError::InvalidModelId)?;
        validate_model_id(model_id)?;
        Some(model_id.to_owned())
    } else {
        None
    };
    let model_metadata = if let Some(metadata) = object.get("model_metadata") {
        parse_metadata(metadata, kind)?
    } else {
        Vec::new()
    };
    Ok(Definition {
        id: id.to_owned(),
        protocol,
        base_url,
        auth,
        reviewer_model,
        model_metadata,
        default_model: None,
        min_request_interval: match object.get("min_request_interval_ms") {
            None => None,
            Some(value) => Some(parse_request_interval(value)?),
        },
        session_header: match object.get("session_header") {
            None => None,
            Some(value) => Some(parse_session_header(value)?),
        },
        unknown_outcome: match object.get("unknown_outcome").map(Value::as_str) {
            None | Some(Some("retry")) => UnknownOutcome::Retry,
            Some(Some("stop")) => UnknownOutcome::Stop,
            Some(_) => return Err(ParseError::InvalidUnknownOutcome),
        },
        plan_usage: match object.get("plan_usage").map(Value::as_str) {
            None => None,
            Some(Some("opencode")) => Some(PlanUsage::Opencode),
            Some(_) => return Err(ParseError::InvalidPlanUsage),
        },
    })
}

/// Which protocol a definition names, before its options are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolKind {
    ChatCompletions,
    AnthropicMessages,
    Responses,
}

impl ProtocolKind {
    /// The `model_metadata` keys only some protocols read.
    ///
    /// Effort levels mean something wherever the request can carry one. Vision
    /// does not on Responses, whose encoder writes no attached image: a model
    /// declared as seeing would be sent turns it is refused.
    const fn foreign_metadata(self) -> &'static [&'static str] {
        match self {
            Self::ChatCompletions => &["reasoning_efforts", "thinking", "refusal_fallback"],
            Self::AnthropicMessages => &[],
            Self::Responses => &["thinking", "supports_vision", "refusal_fallback"],
        }
    }
}

/// Reads `session_header`: a lowercase header name the runtime does not
/// already send.
fn parse_session_header(value: &Value) -> Result<SessionHeader, ParseError> {
    let raw = value.as_str().ok_or(ParseError::InvalidSessionHeader)?;
    SessionHeader::new(raw).map_err(|error| match error {
        trogonai_harness_gateway::InvalidSessionHeader::Malformed => ParseError::InvalidSessionHeader,
        trogonai_harness_gateway::InvalidSessionHeader::Owned => ParseError::OwnedSessionHeader,
    })
}

/// Reads `min_request_interval_ms`: whole milliseconds, at least one and at
/// most [`MAX_REQUEST_INTERVAL`].
///
/// The ceiling keeps a mistyped value from making every turn wait for hours
/// before anything is sent.
fn parse_request_interval(value: &Value) -> Result<Duration, ParseError> {
    let millis = value
        .as_u64()
        .filter(|millis| *millis > 0)
        .ok_or(ParseError::InvalidRequestInterval)?;
    let interval = Duration::from_millis(millis);
    if interval > MAX_REQUEST_INTERVAL {
        return Err(ParseError::LimitExceeded);
    }
    Ok(interval)
}

/// Reads `fallback_models`: one to [`MAX_FALLBACK_MODELS`] distinct model ids.
///
/// An empty list is refused rather than read as none, because a setting that
/// changes nothing is more likely a mistake than an intent.
fn parse_fallback_models(value: &Value) -> Result<Vec<ModelId>, ParseError> {
    let entries = value.as_array().ok_or(ParseError::InvalidFallbackModels)?;
    if entries.is_empty() {
        return Err(ParseError::InvalidFallbackModels);
    }
    if entries.len() > MAX_FALLBACK_MODELS {
        return Err(ParseError::LimitExceeded);
    }
    let mut seen = HashSet::with_capacity(entries.len());
    let mut models = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = entry.as_str().ok_or(ParseError::InvalidFallbackModels)?;
        validate_model_id(id)?;
        if !seen.insert(id) {
            return Err(ParseError::InvalidFallbackModels);
        }
        models.push(ModelId::new(id).map_err(|_| ParseError::InvalidModelId)?);
    }
    Ok(models)
}

fn parse_auth(value: &Value) -> Result<Auth, ParseError> {
    check_fields(value, &["type", "env"])?;
    let kind = required(value, "type")?;
    let object = value.as_object().ok_or(ParseError::InvalidObject)?;
    match kind.as_str() {
        Some("none") => {
            if object.contains_key("env") {
                return Err(ParseError::InvalidAuth);
            }
            Ok(Auth::None)
        }
        Some(kind @ ("bearer" | "x-api-key")) => {
            let env = required(value, "env")?;
            let env = env.as_str().ok_or(ParseError::InvalidEnvironmentName)?;
            validate_environment_name(env)?;
            Ok(if kind == "bearer" {
                Auth::Bearer(env.to_owned())
            } else {
                Auth::ApiKeyHeader(env.to_owned())
            })
        }
        _ => Err(ParseError::InvalidAuth),
    }
}

fn parse_metadata(value: &Value, kind: ProtocolKind) -> Result<Vec<ModelMetadata>, ParseError> {
    let object = value.as_object().ok_or(ParseError::InvalidObject)?;
    if object.len() > MAX_MODELS {
        return Err(ParseError::LimitExceeded);
    }
    let mut models = Vec::with_capacity(object.len());
    for (id, metadata) in object {
        validate_model_id(id)?;
        check_fields(
            metadata,
            &[
                "context_window",
                "max_output_tokens",
                "supports_tool_use",
                "supports_vision",
                "reasoning_efforts",
                "thinking",
                "refusal_fallback",
            ],
        )?;
        let metadata_object = metadata.as_object().ok_or(ParseError::InvalidObject)?;
        // As in the definition itself, a setting of another protocol is
        // unknown here.
        if kind
            .foreign_metadata()
            .iter()
            .any(|name| metadata_object.contains_key(*name))
        {
            return Err(ParseError::UnknownField);
        }
        let reasoning_efforts = match metadata_object.get("reasoning_efforts") {
            None => Vec::new(),
            Some(Value::Array(names)) if names.len() <= MAX_REASONING_EFFORTS => {
                let mut efforts: Vec<EffortName> = Vec::with_capacity(names.len());
                for name in names {
                    let effort = name
                        .as_str()
                        .and_then(|raw| EffortName::new(raw).ok())
                        .ok_or(ParseError::InvalidModelMetadata)?;
                    if efforts.contains(&effort) {
                        return Err(ParseError::InvalidModelMetadata);
                    }
                    efforts.push(effort);
                }
                efforts
            }
            Some(_) => return Err(ParseError::InvalidModelMetadata),
        };
        let thinking = match metadata_object.get("thinking").map(Value::as_str) {
            None | Some(Some("adaptive")) => ThinkingMode::Adaptive,
            Some(Some("omitted")) => ThinkingMode::Omitted,
            Some(_) => return Err(ParseError::InvalidModelMetadata),
        };
        // `default` lets the API pick the model for each refusal's category.
        let refusal_fallback = match metadata_object.get("refusal_fallback").map(Value::as_str) {
            None | Some(Some("off")) => RefusalFallback::Off,
            Some(Some("default")) => RefusalFallback::ServerDefault,
            Some(_) => return Err(ParseError::InvalidModelMetadata),
        };
        let context_window = positive_limit(metadata_object.get("context_window"))?;
        let max_output_tokens = positive_limit(metadata_object.get("max_output_tokens"))?;
        if let (Some(output), Some(context)) = (max_output_tokens, context_window)
            && output >= context
        {
            return Err(ParseError::InvalidModelMetadata);
        }
        let supports_tool_use = optional_bool(metadata_object.get("supports_tool_use"))?;
        let supports_vision = optional_bool(metadata_object.get("supports_vision"))?;
        models.push(ModelMetadata {
            id: id.clone(),
            context_window,
            max_output_tokens,
            supports_tool_use,
            supports_vision,
            display_name: None,
            reasoning_efforts,
            thinking,
            refusal_fallback,
        });
    }
    Ok(models)
}

fn positive_limit(value: Option<&Value>) -> Result<Option<u32>, ParseError> {
    let Some(present) = value else {
        return Ok(None);
    };
    let Some(integer) = present.as_i64() else {
        return Err(ParseError::InvalidModelMetadata);
    };
    if integer <= 0 || integer > u32::MAX as i64 {
        return Err(ParseError::InvalidModelMetadata);
    }
    Ok(Some(integer as u32))
}

fn optional_bool(value: Option<&Value>) -> Result<Option<bool>, ParseError> {
    match value {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ParseError::InvalidModelMetadata),
    }
}

fn check_fields(value: &Value, allowed: &[&str]) -> Result<(), ParseError> {
    let object = value.as_object().ok_or(ParseError::InvalidObject)?;
    if object.len() > allowed.len() {
        return Err(ParseError::UnknownField);
    }
    for key in object.keys() {
        if !allowed.iter().any(|name| *name == key) {
            return Err(ParseError::UnknownField);
        }
    }
    Ok(())
}

fn required<'a>(value: &'a Value, name: &str) -> Result<&'a Value, ParseError> {
    value
        .as_object()
        .and_then(|object| object.get(name))
        .ok_or(ParseError::MissingField)
}

fn validate_environment_name(env: &str) -> Result<(), ParseError> {
    if env.len() > MAX_ENV_BYTES {
        return Err(ParseError::LimitExceeded);
    }
    let Some(first) = env.chars().next() else {
        return Err(ParseError::InvalidEnvironmentName);
    };
    if !first.is_ascii_alphabetic() && first != '_' {
        return Err(ParseError::InvalidEnvironmentName);
    }
    for byte in env.bytes() {
        if !byte.is_ascii_alphanumeric() && byte != b'_' {
            return Err(ParseError::InvalidEnvironmentName);
        }
    }
    Ok(())
}

fn validate_url(url: &str) -> Result<String, ParseError> {
    if url.len() > MAX_URL_BYTES {
        return Err(ParseError::LimitExceeded);
    }
    for byte in url.bytes() {
        if byte <= 0x20 || byte >= 0x7f || byte == b'\\' {
            return Err(ParseError::InvalidBaseUrl);
        }
    }
    let parsed = parse_uri(url)?;
    if parsed.user.is_some() || parsed.password.is_some() {
        return Err(ParseError::InvalidBaseUrl);
    }
    if parsed.query.is_some() || parsed.fragment.is_some() {
        return Err(ParseError::InvalidBaseUrl);
    }
    let host = parsed.host.ok_or(ParseError::InvalidBaseUrl)?;
    if host.is_empty() {
        return Err(ParseError::InvalidBaseUrl);
    }
    validate_authority(url, &parsed)?;
    validate_host(host)?;
    validate_scheme(parsed.scheme, host)?;
    validate_path(parsed.path)?;
    Ok(strip_trailing_slash(url))
}

struct ParsedUri<'a> {
    scheme: &'a str,
    host: Option<&'a str>,
    user: Option<&'a str>,
    password: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

fn parse_uri(url: &str) -> Result<ParsedUri<'_>, ParseError> {
    let scheme_end = url.find(':').ok_or(ParseError::InvalidBaseUrl)?;
    let scheme = &url[..scheme_end];
    let rest = url.get(scheme_end + 1..).ok_or(ParseError::InvalidBaseUrl)?;
    if !rest.starts_with("//") {
        return Err(ParseError::InvalidBaseUrl);
    }
    let after_scheme = &rest[2..];
    let path_start = after_scheme
        .find('/')
        .map(|index| index + 2 + scheme_end + 1)
        .unwrap_or(url.len());
    let authority = &url[scheme_end + 3..path_start];
    let (user, password, host) = parse_authority(authority)?;
    let tail = &url[path_start..];
    let (path, query, fragment) = split_path_query_fragment(tail);
    Ok(ParsedUri {
        scheme,
        host,
        user,
        password,
        path,
        query,
        fragment,
    })
}

type ParsedAuthority<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn parse_authority(authority: &str) -> Result<ParsedAuthority<'_>, ParseError> {
    let (userinfo, host_port) = match authority.rfind('@') {
        Some(index) => (Some(&authority[..index]), &authority[index + 1..]),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        Some(info) => {
            let (user, password) = info
                .split_once(':')
                .map_or((Some(info), None), |(user, password)| (Some(user), Some(password)));
            (
                user.filter(|value| !value.is_empty()),
                password.filter(|value| !value.is_empty()),
            )
        }
        None => (None, None),
    };
    let host = if host_port.is_empty() {
        None
    } else if host_port.starts_with('[') {
        let end = host_port.find(']').ok_or(ParseError::InvalidBaseUrl)?;
        Some(&host_port[..=end])
    } else {
        let host_end = host_port.find(':').unwrap_or(host_port.len());
        Some(&host_port[..host_end])
    };
    Ok((user, password, host))
}

fn split_path_query_fragment(tail: &str) -> (&str, Option<&str>, Option<&str>) {
    let fragment_start = tail.find('#');
    let without_fragment = match fragment_start {
        Some(index) => &tail[..index],
        None => tail,
    };
    let query_start = without_fragment.find('?');
    match (query_start, fragment_start) {
        (Some(query_index), fragment_index) => {
            let path = &without_fragment[..query_index];
            let query_end = fragment_index.unwrap_or(without_fragment.len());
            let query = &without_fragment[query_index + 1..query_end];
            let fragment = fragment_index.map(|index| &tail[index + 1..]);
            (path, Some(query), fragment)
        }
        (None, Some(fragment_index)) => (&tail[..fragment_index], None, Some(&tail[fragment_index + 1..])),
        (None, None) => (tail, None, None),
    }
}

fn validate_authority(url: &str, parsed: &ParsedUri) -> Result<(), ParseError> {
    let scheme_end = url.find(':').ok_or(ParseError::InvalidBaseUrl)?;
    let rest = &url[scheme_end + 1..];
    if !rest.starts_with("//") {
        return Err(ParseError::InvalidBaseUrl);
    }
    let host = parsed.host.ok_or(ParseError::InvalidBaseUrl)?;
    let path_start = url[scheme_end + 3..]
        .find('/')
        .map(|index| scheme_end + 3 + index)
        .unwrap_or(url.len());
    let authority = &url[scheme_end + 3..path_start];
    if !authority.starts_with(host) {
        return Err(ParseError::InvalidBaseUrl);
    }
    let port = &authority[host.len()..];
    if !port.is_empty() {
        if !port.starts_with(':') || port.len() < 2 || port.len() > 6 {
            return Err(ParseError::InvalidBaseUrl);
        }
        if !port[1..].bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ParseError::InvalidBaseUrl);
        }
        let number: u16 = port[1..].parse().map_err(|_| ParseError::InvalidBaseUrl)?;
        if number == 0 {
            return Err(ParseError::InvalidBaseUrl);
        }
    }
    Ok(())
}

fn validate_host(host: &str) -> Result<(), ParseError> {
    if host.starts_with('[') {
        if host.len() < 3 || !host.ends_with(']') {
            return Err(ParseError::InvalidBaseUrl);
        }
        host[1..host.len() - 1]
            .parse::<Ipv6Addr>()
            .map_err(|_| ParseError::InvalidBaseUrl)?;
        return Ok(());
    }
    if host.len() > 253 {
        return Err(ParseError::InvalidBaseUrl);
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(ParseError::InvalidBaseUrl);
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(ParseError::InvalidBaseUrl);
        }
        for byte in label.bytes() {
            if !byte.is_ascii_alphanumeric() && byte != b'-' {
                return Err(ParseError::InvalidBaseUrl);
            }
        }
    }
    Ok(())
}

fn validate_scheme(scheme: &str, host: &str) -> Result<(), ParseError> {
    if scheme.eq_ignore_ascii_case("https") {
        return Ok(());
    }
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(ParseError::InsecureBaseUrl);
    }
    if host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    Err(ParseError::InsecureBaseUrl)
}

fn validate_path(path: &str) -> Result<(), ParseError> {
    let allowed = "/-._~!$&'()*+,;=:@";
    let mut index = 0;
    while index < path.len() {
        let byte = path.as_bytes()[index];
        if byte == b'%' {
            if path.len() - index < 3 {
                return Err(ParseError::InvalidBaseUrl);
            }
            let hex = &path[index + 1..index + 3];
            if hex.len() != 2 || !hex.bytes().all(|value| value.is_ascii_hexdigit()) {
                return Err(ParseError::InvalidBaseUrl);
            }
            let decoded = u8::from_str_radix(hex, 16).map_err(|_| ParseError::InvalidBaseUrl)?;
            if decoded < 0x20 || decoded == 0x7f {
                return Err(ParseError::InvalidBaseUrl);
            }
            index += 3;
        } else if byte.is_ascii_alphanumeric() || allowed.contains(byte as char) {
            index += 1;
        } else {
            return Err(ParseError::InvalidBaseUrl);
        }
    }
    Ok(())
}

fn strip_trailing_slash(url: &str) -> String {
    url.strip_suffix('/').unwrap_or(url).to_owned()
}

fn hash_part(hasher: &mut Sha256, part: &str) {
    hasher.update((part.len() as u64).to_be_bytes());
    hasher.update(part.as_bytes());
}

fn guard_json_input(json: &str) -> Result<(), ParseError> {
    let bytes = json.as_bytes();
    let mut index = 0;
    skip_ws(bytes, &mut index);
    scan_value(bytes, &mut index)?;
    skip_ws(bytes, &mut index);
    if index != bytes.len() {
        return Err(ParseError::InvalidJson);
    }
    Ok(())
}

fn scan_value(bytes: &[u8], index: &mut usize) -> Result<(), ParseError> {
    skip_ws(bytes, index);
    let Some(byte) = bytes.get(*index) else {
        return Err(ParseError::InvalidJson);
    };
    match *byte {
        b'{' => scan_object(bytes, index),
        b'[' => scan_array(bytes, index),
        b'"' => {
            scan_string(bytes, index)?;
            Ok(())
        }
        b'n' => scan_literal(bytes, index, b"null"),
        b't' => scan_literal(bytes, index, b"true"),
        b'f' => scan_literal(bytes, index, b"false"),
        b'0'..=b'9' | b'-' => {
            scan_number(bytes, index);
            Ok(())
        }
        _ => Err(ParseError::InvalidJson),
    }
}

fn scan_object(bytes: &[u8], index: &mut usize) -> Result<(), ParseError> {
    consume_byte(bytes, index, b'{')?;
    skip_ws(bytes, index);
    if consume_if(bytes, index, b'}') {
        return Ok(());
    }
    let mut seen = HashSet::new();
    loop {
        skip_ws(bytes, index);
        let key = scan_string(bytes, index)?;
        if key.len() > MAX_URL_BYTES {
            return Err(ParseError::LimitExceeded);
        }
        if !seen.insert(key) {
            return Err(ParseError::DuplicateField);
        }
        skip_ws(bytes, index);
        consume_byte(bytes, index, b':')?;
        scan_value(bytes, index)?;
        skip_ws(bytes, index);
        if consume_if(bytes, index, b'}') {
            return Ok(());
        }
        consume_byte(bytes, index, b',')?;
    }
}

fn scan_array(bytes: &[u8], index: &mut usize) -> Result<(), ParseError> {
    consume_byte(bytes, index, b'[')?;
    skip_ws(bytes, index);
    if consume_if(bytes, index, b']') {
        return Ok(());
    }
    loop {
        scan_value(bytes, index)?;
        skip_ws(bytes, index);
        if consume_if(bytes, index, b']') {
            return Ok(());
        }
        consume_byte(bytes, index, b',')?;
    }
}

fn scan_string(bytes: &[u8], index: &mut usize) -> Result<String, ParseError> {
    consume_byte(bytes, index, b'"')?;
    let mut decoded = String::new();
    while *index < bytes.len() {
        let byte = bytes[*index];
        if byte == b'"' {
            *index += 1;
            if decoded.len() > MAX_URL_BYTES {
                return Err(ParseError::LimitExceeded);
            }
            return Ok(decoded);
        }
        if byte == b'\\' {
            *index += 1;
            let escape = *bytes.get(*index).ok_or(ParseError::InvalidJson)?;
            match escape {
                b'"' | b'\\' | b'/' => decoded.push(escape as char),
                b'b' => decoded.push('\u{0008}'),
                b'f' => decoded.push('\u{000c}'),
                b'n' => decoded.push('\n'),
                b'r' => decoded.push('\r'),
                b't' => decoded.push('\t'),
                b'u' => {
                    if *index + 4 >= bytes.len() {
                        return Err(ParseError::InvalidJson);
                    }
                    let hex =
                        std::str::from_utf8(&bytes[*index + 1..*index + 5]).map_err(|_| ParseError::InvalidJson)?;
                    let code = u16::from_str_radix(hex, 16).map_err(|_| ParseError::InvalidJson)?;
                    decoded.push(char::from_u32(u32::from(code)).ok_or(ParseError::InvalidJson)?);
                    *index += 4;
                }
                _ => return Err(ParseError::InvalidJson),
            }
            *index += 1;
            continue;
        }
        if byte < 0x20 {
            return Err(ParseError::InvalidJson);
        }
        decoded.push(byte as char);
        *index += 1;
    }
    Err(ParseError::InvalidJson)
}

fn scan_number(bytes: &[u8], index: &mut usize) {
    if bytes.get(*index) == Some(&b'-') {
        *index += 1;
    }
    while bytes.get(*index).is_some_and(|byte| byte.is_ascii_digit()) {
        *index += 1;
    }
    if bytes.get(*index) == Some(&b'.') {
        *index += 1;
        while bytes.get(*index).is_some_and(|byte| byte.is_ascii_digit()) {
            *index += 1;
        }
    }
    if matches!(bytes.get(*index), Some(b'e' | b'E')) {
        *index += 1;
        if matches!(bytes.get(*index), Some(b'+' | b'-')) {
            *index += 1;
        }
        while bytes.get(*index).is_some_and(|byte| byte.is_ascii_digit()) {
            *index += 1;
        }
    }
}

fn scan_literal(bytes: &[u8], index: &mut usize, literal: &[u8]) -> Result<(), ParseError> {
    if bytes.get(*index..*index + literal.len()) != Some(literal) {
        return Err(ParseError::InvalidJson);
    }
    *index += literal.len();
    Ok(())
}

fn skip_ws(bytes: &[u8], index: &mut usize) {
    while bytes
        .get(*index)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
    {
        *index += 1;
    }
}

fn consume_byte(bytes: &[u8], index: &mut usize, expected: u8) -> Result<(), ParseError> {
    if bytes.get(*index) == Some(&expected) {
        *index += 1;
        Ok(())
    } else {
        Err(ParseError::InvalidJson)
    }
}

fn consume_if(bytes: &[u8], index: &mut usize, expected: u8) -> bool {
    if bytes.get(*index) == Some(&expected) {
        *index += 1;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests;
