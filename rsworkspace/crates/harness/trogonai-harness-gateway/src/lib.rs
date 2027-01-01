#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The boundary where a gateway's error body becomes text the runtime can show.
//!
//! No allocator plumbing and no I/O, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

#![forbid(unsafe_code)]

pub mod agent_request;
mod anthropic_messages;
pub mod anthropic_messages_protocol;
mod anthropic_messages_reducer;
pub mod anthropic_models;
mod anthropic_replay;
pub mod bounded;
pub mod capabilities;
pub mod capability_cache;
pub mod catalog_journal;
pub mod catalog_json;
pub mod chat_completions;
pub mod chat_completions_models;
pub mod chat_completions_protocol;
mod chat_completions_reducer;
mod chat_completions_stream;
mod chat_stream_types;
pub mod completion;
mod constants;
pub mod credential_lease;
pub mod credits;
mod diagnostic;
mod direct_responses_stream;
pub mod endpoint;
mod failure;
pub mod history;
mod host_provider_backend;
mod marker;
pub mod model_catalog;
pub mod model_list;
pub mod oauth_http;
pub mod openai_codex;
pub mod openai_codex_models;
mod openai_responses;
mod openai_responses_error;
mod pacing;
pub mod premium_latency;
mod primary_responses;
pub mod provider;
mod provider_set;
mod provider_version_lookup;
mod provider_versions;
mod refusal;
mod replay;
pub mod replay_projection;
pub mod request_body;
pub mod request_shape;
mod responses_protocol;
mod responses_reducer;
mod responses_request;
mod responses_stream;
mod responses_turn;
pub mod retry;
mod session_header;
mod sse;
mod stall;
pub mod stream;
mod stream_decode;
mod stream_failure;
pub mod stream_trace;
mod title_model;
mod tool_call_ids;
mod tool_result;
pub mod trace;
pub mod turn_images;
mod unknown_outcome;
mod wire;
pub mod xai_grok;
pub mod xai_grok_models;

pub use agent_request::{AgentRequestError, agent_request_body, agent_tools_json};
pub use anthropic_messages_protocol::{
    AnthropicMessagesOptions, AnthropicMessagesProtocolError, AnthropicVersion, CacheTtl, InvalidAnthropicVersion,
    InvalidAnthropicVersionError, RefusalFallback, ThinkingBinding, ThinkingMode,
};
pub use anthropic_messages_reducer::{AnthropicReducer, AnthropicReducerError};
pub use bounded::{BoundedFailure, BoundedFailureError, CANCELLATION_POLL, cancellation, run_bounded};
pub use capabilities::{
    Cancelled, CancelledError, Capabilities, CapabilityResolver, GatewayMetadata, ImageInputSupport,
    MAX_REASONING_OPTIONS, ModelFeatures, ProviderOptions, Reasoning, ReasoningEfforts,
};
pub use capability_cache::{CatalogCapabilities, FallbackCapabilities};
pub use catalog_journal::{CatalogEvent, CatalogEventKind, CatalogTrail, LookupOutcome, ModelCatalogJournal};
pub use catalog_json::{MalformedCatalog, MalformedCatalogError, parse_catalog};
pub use chat_completions::{
    ChatStreamError, ChatStreamFailure, ChatStreamOutcome, ConfiguredAuth, ConfiguredModelMetadata, ConfiguredProtocol,
    ConfiguredProviderBundle, ConfiguredProviderSpec, ConfiguredStreamTiming, build_request_with_spec, bundle,
    project_configured_replay,
};
pub use chat_completions_protocol::{
    ChatCompletionsProtocolError, ChatCompletionsStreamSink, Limits as ChatCompletionsLimits,
    Options as ChatCompletionsOptions, SystemMessages, ToolChoiceMode, build_request as build_chat_completions_request,
    consume_stream_wrapper as consume_chat_completions_stream, project_replay as project_chat_replay,
    redact_error_detail as redact_chat_completions_error_detail,
};
pub use chat_completions_stream::ConfiguredStreamProvider;
pub use completion::{MalformedCompletion, MalformedCompletionError, parse_completion};
pub use constants::{PRIMARY_MAX_OUTPUT_TOKENS, PRIMARY_MAX_TEXT_BYTES};
pub use credential_lease::active_credential_lease;
pub use credits::{Credits, CreditsReport, CreditsRequest, CreditsSnapshot, CreditsSource, NoCredits};
pub use diagnostic::{error_message, recovery_diagnostic, schema_diagnostic};
pub use direct_responses_stream::{
    decode_responses_stream, provider_error_for_failure, read_error_body, responses_post,
};
pub use endpoint::{
    BASE_URL_ENV, CHAT_URL_ENV, ChatUrl, DEFAULT_ORIGIN, GatewayEndpoint, agent_chat_url, resolve_chat_url_for_warmup,
};
pub use failure::FailureDiagnostics;
pub use history::{
    BrokenHistory, BrokenHistoryError, PENDING_TOOL_REVIEW_RESULT, UnreviewableTurn, UnreviewableTurnError,
    pending_tool_review_history, validate_tool_message_history,
};
pub use host_provider_backend::{HostProviderBackend, ManagedProviderRegistration};
pub use marker::marked_line;
pub use model_catalog::{
    AccessLevel, AccessMetadata, CatalogEntry, CatalogFailure, CatalogFailureError, CatalogLoader, CatalogOutcome,
    CatalogRequest, CatalogSource, CatalogView, FailedOutcome, FailureCategory, Provenance, catalog_order,
    failure_for_http_status, model_ids, picker_catalog, sort_catalog,
};
pub use model_list::{ModelDetail, ModelListSnapshot};
pub use oauth_http::{DEFAULT_OAUTH_DEADLINE, HostOAuthTransport};
pub use openai_codex::{
    AGENT_STREAM_PROVIDER_NAME as CODEX_AGENT_STREAM_PROVIDER_NAME, CodexStreamProvider,
    stream_prepared as stream_codex_prepared,
};
pub use openai_codex_models::{
    CODEX_MODELS_URL_ENV, CodexModelCatalog, CodexModelCatalogOverrides, REVIEWER_MODEL,
    TITLE_MODEL as CODEX_TITLE_MODEL,
};
pub use openai_responses_error::OpenaiResponsesProtocolError;
pub use primary_responses::{primary_relay_sse, primary_relay_text_stream, primary_text_stream};
pub use provider::{
    Attempts, CredentialSeam, DEFAULT_MODEL, GatewayAuthorization, GatewayKeyCheck, GatewayProvider,
    PreparedCompletion, TITLE_MODEL,
};
pub use provider_set::{
    AuthStrategy, ConfiguredBundleFn, RouteCapabilities, empty_model_capabilities, select, select_configured,
};
pub use provider_version_lookup::{
    CODEX_CLIENT_VERSION_ENV, CODEX_VERSION_URL_ENV, GROK_CLIENT_VERSION_ENV, GROK_VERSION_URL_ENV,
    ProviderVersionOverrides, VERSION_LOOKUP_TIMEOUT, resolve_online,
};
pub use provider_versions::{
    InvalidProviderVersionCache, InvalidProviderVersionCacheError, Provider, ProviderVersionError,
    ProviderVersionFetcher, REFRESH_INTERVAL, parse_version, resolve,
};
pub use replay_projection::{discard_completion_prose, project_empty_history_replay, project_replay_for_route};
pub use request_body::{
    MalformedRequest, MalformedRequestError, NotAnObjectBody, NotAnObjectBodyError, provider_tool_request_body,
    request_body, with_request_user_agent,
};
pub use request_shape::{MAX_PROMPT_SHAPE_ENTRIES, request_shape_summary};
pub use retry::{
    AGENT_STREAM_STALL_TIMEOUT, CONNECTION_SETUP_TIMEOUT, ClockSample, GatewayRetryPolicy, Interruption,
    RETRY_AFTER_MAX, RETRY_BASE_DELAY, ResolvedModelHeader, SUSPEND_GAP_TOLERANCE, SetupAction, SetupEpoch,
    SetupOutcome, SetupSnapshot, SetupTiming, connected_failure, decide_setup, failed_gateway_json_status,
    find_resolved_model_header, header_value, is_connection_broken, is_connectivity_failure, is_network_interruption,
    is_resolved_model_header_name, is_retryable_status, is_setup_retryable, network_failure_evidence,
    retry_after_delay, retry_after_seconds, retry_backoff_delay, retry_delay_for_response, suspend_gap_detected,
};
pub use session_header::{InvalidSessionHeader, InvalidSessionHeaderError, SessionHeader};
pub use sse::{FixedSource, SseError, SseReadError, SseReader, SseSource};
pub use stall::StallWindow;
pub use stream::{MAX_EVENT_LINE_BYTES, StreamDecoder, expected_provider_tool, first_json_string_value};
pub use stream_trace::{SseEventType, StreamDiagnostics, StreamStateAnomaly, finish_reason_label};
pub use title_model::title_model;
pub use tool_call_ids::{ToolCallIdError, ToolCallProjection, portable as portable_tool_call_id};
pub use trace::{
    CallOrigin, GatewayDiagnostics, MAX_FAILURE_BYTES, MAX_MODEL_BYTES, MAX_REQUEST_SHAPE_BYTES,
    MAX_SCHEMA_DIAGNOSTIC_BYTES, MAX_STOP_REASON_BYTES, ModelCallCounts, ModelPurpose, NetworkCallKind,
    NetworkLifetimeStats, NetworkTrace, NetworkTurnRollup, TRACE_CAPACITY, TURN_ROLLUP_CAPACITY, TracedNetworkCall,
};
pub use trogonai_harness_types::HttpStatus;
pub use turn_images::{AdmittedTurnImages, LoadedTurnImages, load_turn_images, resolve_turn_images};
pub use unknown_outcome::UnknownOutcome;
pub use xai_grok::{
    AGENT_STREAM_PROVIDER_NAME as GROK_AGENT_STREAM_PROVIDER_NAME, GrokStreamProvider,
    stream_prepared as stream_grok_prepared,
};
pub use xai_grok_models::TITLE_MODEL as GROK_TITLE_MODEL;
pub use xai_grok_models::{GROK_MODALITIES_URL_ENV, GROK_MODELS_URL_ENV, GrokModelCatalog, GrokModelCatalogOverrides};
