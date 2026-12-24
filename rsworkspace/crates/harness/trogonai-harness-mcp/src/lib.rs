//! Model Context Protocol: what a configured server is, what a caller may
//! reach through it, and the JSON that crosses the wire.
//!
//! An MCP server is somebody else's program, reached over somebody else's
//! transport, publishing tools that were not there a moment ago. Three
//! separate things follow from that, and each has its own module here.
//!
//! A caller's authority is captured when a call is admitted and checked again
//! when the call lands, because a server can be reconfigured, reconnected or
//! re-authenticated in between. A number that arrived in a tool's JSON schema
//! keeps every digit it was written with, because a schema that says
//! `multipleOf: 0.1` means it exactly. And a frame on its way out is put back
//! on one line, because an NDJSON frame that contains a raw newline is two
//! frames by the time it is read.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![forbid(unsafe_code)]

pub mod access_policy;
pub mod auth;
pub mod auth_challenge;
pub mod auth_effects;
pub mod auth_metadata;
pub mod authorization;
pub mod call_result;
pub mod command;
pub mod command_provider;
pub mod compact_json;
mod config_error;
pub mod config_file;
pub mod config_runtime;
pub mod config_store;
pub mod contract;
pub mod credential_store;
pub mod credentials;
pub mod docker_run;
pub mod elicitation;
pub mod elicitation_interaction;
pub mod endpoint;
pub mod feature_cache;
pub mod features;
pub mod health;
pub mod json_projection;
mod json_text;
pub mod legacy_http_sse;
pub mod legacy_server_request;
pub mod legacy_sse;
pub mod legacy_streamable_http;
pub mod legacy_url_completion;
mod live_access;
pub mod menu_preview;
pub mod menu_state;
pub mod model_catalog;
mod model_scalar_json;
pub mod mrtr;
pub mod number;
pub mod operation_control;
pub mod pattern;
pub mod project_config;
pub mod protocol_negotiation;
pub mod runtime;
pub mod schema;
pub mod schema_resolver;
pub mod server_lifetime;
pub mod server_runtime;
pub mod startup_admission;
pub mod stdio;
pub mod stdio_dispatcher;
pub mod streamable_http;
pub mod subscription_listener;
pub mod tool_image;
pub mod tool_names;
pub mod tool_subscription;
pub mod unicode_letter;
pub mod uri;
pub mod workspace_config;

pub use compact_json::{compact, write_compact};
pub use contract::{
    AuthConfig, ConfigScope, ConfigSource, DEFAULT_ELICITATION_TIMEOUT_MS, DEFAULT_OPERATION_TIMEOUT_MS,
    DEFAULT_RESTART_LIMIT, DEFAULT_STARTUP_TIMEOUT_MS, EnvVar, HttpHeader, HttpHeaderEnv, InvalidEnvelopeError,
    InvalidServerConfigError, MAX_PROFILE_CONFIG_WARNING_KEY_BYTES, McpTransport, NotificationSink, PrecommitGuard,
    ProfileConfigDiagnostic, ProfileConfigError, ProfileConfigInspector, ProfileConfigWarning,
    ProfileConfigWarningCause, Progress, ProgressSink, ServerConfig, TransportPrecommit, WorkspaceAdmission,
    source_allows_scope, source_allows_workspace_admission, validate_jsonrpc_response_envelope,
};
pub use number::{Number, NumberError};
pub use server_runtime::{legacy_url_interaction, legacy_url_registry, selected_schema};
