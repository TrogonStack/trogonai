use std::collections::BTreeMap;
use std::path::Path;

use crate::source::datadog::DatadogWebhookToken;
use crate::source::discord::config::DiscordBotToken;
use crate::source::enroute::config::EnrouteConfig as EnrouteSourceConfig;
use crate::source::enroute::{EnrouteEndpoint, EnrouteHookKey};
use crate::source::github::config::GitHubWebhookSecret;
use crate::source::gitlab::GitLabSigningToken;
use crate::source::google_pubsub::config::{GooglePubSubTransportConfig, StreamingPullConfig};
use crate::source::google_pubsub::credentials::GoogleCredentials;
use crate::source::google_pubsub::{MaxOutstandingMessages, PubSubSubscriptionName};
use crate::source::incidentio::config::IncidentioConfig as IncidentioSourceConfig;
use crate::source::incidentio::incidentio_signing_secret::IncidentioSigningSecret;
use crate::source::linear::config::LinearWebhookSecret;
use crate::source::livekit::config::LiveKitConfig as LiveKitSourceConfig;
use crate::source::livekit::{LiveKitApiKey, LiveKitApiSecret};
use crate::source::microsoft_graph::MicrosoftGraphClientState;
use crate::source::notion::NotionVerificationToken;
use crate::source::plaid::config::PlaidConfig as PlaidSourceConfig;
use crate::source::plaid::{PlaidApiBaseUrl, PlaidClientId, PlaidEnvironment, PlaidSecret};
use crate::source::sentry::SentryClientSecret;
use crate::source::slack::ack_budget::AckBudget;
use crate::source::slack::config::{
    SlackApiBaseUrl, SlackAppToken, SlackSigningSecret, SlackSocketModeConfig as SlackSocketModeSourceConfig,
    SlackTransportConfig, SlackWebhookConfig as SlackWebhookSourceConfig,
};
use crate::source::slack::constants::{DEFAULT_API_BASE_URL, DEFAULT_HTTP_BODY_SIZE_MAX};
use crate::source::slack::slack_socket_mode_intended_use::{
    SlackSocketModeIntendedUse, SlackSocketModeIntendedUseError,
};
use crate::source::telegram::config::{
    TelegramBotToken, TelegramPublicWebhookUrl, TelegramWebhookRegistrationConfig, TelegramWebhookSecret,
};
use crate::source::twitter::config::TwitterConsumerSecret;
use crate::source::whatsapp::{
    HTTP_BODY_SIZE_MAX as WHATSAPP_BODY_SIZE_MAX, MetaObjectId, WhatsAppConfig, WhatsAppWebhookConfig,
};
use crate::source::zoom::config::ZoomConfig as ZoomSourceConfig;
use crate::source::zoom::zoom_secret_token::ZoomSecretToken;
use crate::static_config_secret_store::{
    StaticConfigSecretInput, StaticConfigSecretStore, StaticConfigSecretStoreError,
};
use axum::http::HeaderName;
use confique::Config;
use trogon_config_value::{ConfigValue, ConfigValueError};
use trogon_credential_domain::{
    CredentialKind, CredentialOwnerId, CredentialScope, SourceIntegrationId, SourceIntegrationIdError, SourceKind,
};
#[cfg(test)]
use trogon_nats::NatsAuth;
use trogon_nats::jetstream::StreamMaxAge;
use trogon_nats::{DottedNatsToken, NatsToken, SubjectTokenViolationError};
use trogon_service_config::{NatsArgs, NatsArgsError, NatsConfigSection, load_config, resolve_nats};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_std::{ByteSize, HttpBodySizeMax, NonZeroDuration, SecretString, ZeroDurationError};

use crate::constants::{
    DEFAULT_ENROUTE_TIMESTAMP_TOLERANCE_SECS, DEFAULT_GITLAB_TIMESTAMP_TOLERANCE_SECS,
    DEFAULT_INCIDENTIO_TIMESTAMP_TOLERANCE_SECS, DEFAULT_LINEAR_TIMESTAMP_TOLERANCE_SECS,
    DEFAULT_LIVEKIT_TOKEN_LEEWAY_SECS, DEFAULT_NATS_ACK_TIMEOUT_SECS, DEFAULT_PLAID_TIMESTAMP_TOLERANCE_SECS,
    DEFAULT_SLACK_TIMESTAMP_MAX_DRIFT_SECS, DEFAULT_STREAM_MAX_AGE_SECS, DEFAULT_ZOOM_TIMESTAMP_TOLERANCE_SECS,
    SENTRY_MAX_ACK_TIMEOUT_SECS,
};
use crate::source_status::SourceStatus;
use crate::webhooks::WebhookConfig;

#[derive(Debug, thiserror::Error)]
enum DurationTooLongError {
    #[error("must not exceed 1 second")]
    OneSecond,
    #[error("must not exceed {0} seconds")]
    Many(u64),
}

impl DurationTooLongError {
    fn new(max_secs: u64) -> Self {
        if max_secs == 1 {
            Self::OneSecond
        } else {
            Self::Many(max_secs)
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("configure exactly one of webhook or socket_mode")]
struct SlackTransportConflictError;

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(untagged)]
enum SecretInput {
    Literal(String),
    Env { env: String },
}

impl SecretInput {
    fn resolve(
        self,
        scope: CredentialScope,
        kind: CredentialKind,
        env: &impl ReadEnv,
    ) -> Result<String, SecretInputError> {
        let secret = StaticConfigSecretStore::resolve(scope, kind, self.into(), env)?;
        Self::decode(secret.into_plaintext()?)
    }

    fn decode(plaintext: SecretString) -> Result<String, SecretInputError> {
        ConfigValue::parse(plaintext.as_str().to_string())
            .map(ConfigValue::into_string)
            .map_err(SecretInputError::InvalidValue)
    }
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(untagged)]
enum ByteCountInput {
    Literal(u64),
    Env { env: String },
}

impl ByteCountInput {
    fn resolve(self, env: &impl ReadEnv) -> Result<HttpBodySizeMax, ByteCountInputError> {
        let bytes = match self {
            Self::Literal(bytes) => bytes,
            Self::Env { env: var_name } => {
                let name = var_name.trim();
                if name.is_empty() {
                    return Err(ByteCountInputError::EmptyEnvName);
                }
                let raw = env.var(name).map_err(|error| match error {
                    std::env::VarError::NotPresent => ByteCountInputError::MissingEnv { name: name.to_string() },
                    std::env::VarError::NotUnicode(_) => {
                        ByteCountInputError::InvalidUnicodeEnv { name: name.to_string() }
                    }
                })?;
                let value = ConfigValue::parse(raw)
                    .map(ConfigValue::into_string)
                    .map_err(ByteCountInputError::InvalidValue)?;
                value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| ByteCountInputError::NotAWholeNumber { value })?
            }
        };
        HttpBodySizeMax::new(ByteSize::b(bytes)).ok_or(ByteCountInputError::Zero)
    }
}

#[derive(Debug, thiserror::Error)]
enum ByteCountInputError {
    #[error("env var name must not be empty")]
    EmptyEnvName,
    #[error("env var '{name}' is not set")]
    MissingEnv { name: String },
    #[error("env var '{name}' is not valid unicode")]
    InvalidUnicodeEnv { name: String },
    #[error("'{value}' is not a whole number of bytes")]
    NotAWholeNumber { value: String },
    #[error("must not be zero")]
    Zero,
    #[error(transparent)]
    InvalidValue(ConfigValueError),
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(untagged)]
enum IdentifierInput {
    Literal(String),
    Env { env: String },
}

impl IdentifierInput {
    fn resolve(self, env: &impl ReadEnv) -> Result<String, IdentifierInputError> {
        match self {
            Self::Literal(value) => Ok(value),
            Self::Env { env: var_name } => {
                let name = var_name.trim();
                if name.is_empty() {
                    return Err(IdentifierInputError::EmptyEnvName);
                }
                let raw = env.var(name).map_err(|error| match error {
                    std::env::VarError::NotPresent => IdentifierInputError::MissingEnv { name: name.to_string() },
                    std::env::VarError::NotUnicode(_) => {
                        IdentifierInputError::InvalidUnicodeEnv { name: name.to_string() }
                    }
                })?;
                ConfigValue::parse(raw)
                    .map(ConfigValue::into_string)
                    .map_err(IdentifierInputError::InvalidValue)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum IdentifierInputError {
    #[error("env var name must not be empty")]
    EmptyEnvName,
    #[error("env var '{name}' is not set")]
    MissingEnv { name: String },
    #[error("env var '{name}' is not valid unicode")]
    InvalidUnicodeEnv { name: String },
    #[error(transparent)]
    InvalidValue(ConfigValueError),
}

#[derive(Debug, thiserror::Error)]
enum SecretInputError {
    #[error(transparent)]
    StaticConfig(#[from] StaticConfigSecretStoreError),
    #[error(transparent)]
    InvalidValue(ConfigValueError),
}

impl From<SecretInput> for StaticConfigSecretInput {
    fn from(input: SecretInput) -> Self {
        match input {
            SecretInput::Literal(value) => Self::Literal(value),
            SecretInput::Env { env } => Self::Env { name: env },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum TelegramWebhookRegistrationMode {
    #[default]
    Manual,
    Startup,
}

impl TelegramWebhookRegistrationMode {
    fn registers_on_startup(self) -> bool {
        matches!(self, Self::Startup)
    }
}

impl std::str::FromStr for TelegramWebhookRegistrationMode {
    type Err = TelegramWebhookRegistrationModeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "manual" => Ok(Self::Manual),
            "startup" => Ok(Self::Startup),
            _ => Err(TelegramWebhookRegistrationModeError::new(value)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("unsupported registration mode '{value}' ; expected 'manual' or 'startup'")]
struct TelegramWebhookRegistrationModeError {
    value: String,
}

impl TelegramWebhookRegistrationModeError {
    fn new(value: impl Into<String>) -> Self {
        Self { value: value.into() }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigValidationError {
    #[error("{source_name}/{integration}: invalid integration id: {error}")]
    InvalidIntegrationId {
        source_name: &'static str,
        integration: String,
        #[source]
        error: SourceIntegrationIdError,
    },
    #[error("{source_name}: {field} must not be zero")]
    ZeroField {
        source_name: &'static str,
        field: &'static str,
    },
    #[error("{source_name}/{integration}: {field} must not be zero")]
    ZeroIntegrationField {
        source_name: &'static str,
        integration: String,
        field: &'static str,
    },
    #[error("{source_name}: invalid {field}: {error}")]
    InvalidField {
        source_name: &'static str,
        field: &'static str,
        #[source]
        error: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    #[error("{source_name}/{integration}: invalid {field}: {error}")]
    InvalidIntegrationField {
        source_name: &'static str,
        integration: String,
        field: &'static str,
        #[source]
        error: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    #[error("{source_name}/{integration}: missing {field}")]
    MissingIntegrationField {
        source_name: &'static str,
        integration: String,
        field: &'static str,
    },
    #[error("{source_name}: invalid {field}: {violation:?}")]
    InvalidSubjectToken {
        source_name: &'static str,
        field: &'static str,
        violation: SubjectTokenViolationError,
    },
    #[error("{source_name}/{integration}: invalid {field}: {violation:?}")]
    InvalidIntegrationSubjectToken {
        source_name: &'static str,
        integration: String,
        field: &'static str,
        violation: SubjectTokenViolationError,
    },
    #[error(
        "{first}: subject_prefix `{first_prefix}` overlaps {second}: subject_prefix `{second_prefix}`; each stream needs its own subjects"
    )]
    OverlappingSubjectPrefix {
        first: String,
        first_prefix: String,
        second: String,
        second_prefix: String,
    },
    #[error("{first} and {second} both use stream_name `{stream_name}`")]
    DuplicateStreamName {
        first: String,
        second: String,
        stream_name: String,
    },
}

impl ConfigValidationError {
    fn invalid_integration_id(
        source: &'static str,
        integration: impl Into<String>,
        error: SourceIntegrationIdError,
    ) -> Self {
        Self::InvalidIntegrationId {
            source_name: source,
            integration: integration.into(),
            error,
        }
    }

    fn invalid<E>(source: &'static str, field: &'static str, error: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        if std::any::TypeId::of::<E>() == std::any::TypeId::of::<ZeroDurationError>() {
            return Self::ZeroField {
                source_name: source,
                field,
            };
        }

        Self::InvalidField {
            source_name: source,
            field,
            error: Box::new(error),
        }
    }

    fn invalid_integration<E>(
        source: &'static str,
        integration: &SourceIntegrationId,
        field: &'static str,
        error: E,
    ) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        if std::any::TypeId::of::<E>() == std::any::TypeId::of::<ZeroDurationError>() {
            return Self::ZeroIntegrationField {
                source_name: source,
                integration: integration.as_str().to_string(),
                field,
            };
        }

        Self::InvalidIntegrationField {
            source_name: source,
            integration: integration.as_str().to_string(),
            field,
            error: Box::new(error),
        }
    }

    fn missing_integration(source: &'static str, integration: &SourceIntegrationId, field: &'static str) -> Self {
        Self::MissingIntegrationField {
            source_name: source,
            integration: integration.as_str().to_string(),
            field,
        }
    }

    fn invalid_subject_token(source: &'static str, field: &'static str, violation: SubjectTokenViolationError) -> Self {
        Self::InvalidSubjectToken {
            source_name: source,
            field,
            violation,
        }
    }

    fn invalid_integration_subject_token(
        source: &'static str,
        integration: &SourceIntegrationId,
        field: &'static str,
        violation: SubjectTokenViolationError,
    ) -> Self {
        Self::InvalidIntegrationSubjectToken {
            source_name: source,
            integration: integration.as_str().to_string(),
            field,
            violation,
        }
    }

    #[cfg(test)]
    fn contains(&self, needle: &str) -> bool {
        format!("{self}").contains(needle)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{}", self.display_errors())]
pub(crate) struct AggregateValidationError(Vec<ConfigValidationError>);

impl AggregateValidationError {
    fn display_errors(&self) -> String {
        let mut out = String::from("config validation errors:\n");
        for error in &self.0 {
            out.push_str(&format!("  - {error}\n"));
        }
        out
    }
}

impl std::ops::Deref for AggregateValidationError {
    type Target = [ConfigValidationError];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to load config: {0}")]
    Load(#[source] confique::Error),
    #[error(transparent)]
    Validation(AggregateValidationError),
    #[error(transparent)]
    Nats(NatsArgsError),
}

#[derive(Config)]
struct GatewayConfig {
    #[config(nested)]
    http_server: HttpServerConfig,
    #[config(nested)]
    nats: NatsConfigSection,
    #[config(nested)]
    sources: SourcesConfig,
    webhooks: Option<crate::webhooks::WebhookConfigInput>,
}

#[derive(Config)]
struct HttpServerConfig {
    #[config(env = "TROGON_GATEWAY_PORT", default = 8080)]
    port: u16,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct SourcesConfig {
    #[config(nested)]
    github: GithubConfig,
    discord: Option<DiscordConfig>,
    #[config(nested)]
    slack: SlackConfig,
    #[config(nested)]
    telegram: TelegramConfig,
    #[config(nested)]
    twitter: TwitterConfig,
    #[config(nested)]
    gitlab: GitlabConfig,
    #[config(nested)]
    google_pubsub: GooglePubSubConfigInput,
    #[config(nested)]
    incidentio: IncidentioConfig,
    #[config(nested)]
    linear: LinearConfig,
    #[config(nested)]
    microsoft_graph: MicrosoftGraphConfigInput,
    #[config(nested)]
    notion: NotionConfig,
    #[config(nested)]
    sentry: SentryConfig,
    #[config(nested)]
    datadog: DatadogConfig,
    #[config(nested)]
    zoom: ZoomConfig,
    #[config(nested)]
    plaid: PlaidConfig,
    #[config(nested)]
    livekit: LiveKitConfig,
    #[config(nested)]
    enroute: EnrouteConfig,
    #[config(nested)]
    whatsapp: WhatsAppConfigInput,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct WhatsAppConfigInput {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<WhatsAppWebhookInput>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WhatsAppWebhookInput {
    waba_id: Option<String>,
    phone_number_id: Option<String>,
    verify_token: Option<SecretInput>,
    app_secret: Option<SecretInput>,
    max_body_bytes: Option<ByteCountInput>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct GithubConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<GithubWebhookConfig>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscordConfig {
    status: Option<String>,
    bot_token: Option<SecretInput>,
    gateway_intents: Option<String>,
    subject_prefix: Option<String>,
    stream_name: Option<String>,
    stream_max_age_secs: Option<u64>,
    nats_ack_timeout_secs: Option<u64>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct SlackConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SlackIntegrationInput>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct TelegramConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<TelegramWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct TwitterConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<TwitterWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct GitlabConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<GitlabWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct GooglePubSubConfigInput {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, GooglePubSubIntegrationInput>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct LinearConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<LinearWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct MicrosoftGraphConfigInput {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<MicrosoftGraphWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct IncidentioConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<IncidentioWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct NotionConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<NotionWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct SentryConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<SentryWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct DatadogConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<DatadogWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct LiveKitConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<LiveKitWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct EnrouteConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<EnrouteWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct ZoomConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<ZoomWebhookConfig>>,
}

#[derive(Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
struct PlaidConfig {
    status: Option<String>,
    #[config(default = {})]
    integrations: BTreeMap<String, SourceIntegrationInput<PlaidWebhookConfig>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceIntegrationInput<T> {
    status: Option<String>,
    subject_prefix: Option<String>,
    stream_name: Option<String>,
    stream_max_age_secs: Option<u64>,
    nats_ack_timeout_secs: Option<u64>,
    webhook: Option<T>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SlackIntegrationInput {
    status: Option<String>,
    subject_prefix: Option<String>,
    stream_name: Option<String>,
    stream_max_age_secs: Option<u64>,
    nats_ack_timeout_secs: Option<u64>,
    webhook: Option<SlackWebhookConfig>,
    socket_mode: Option<SlackSocketModeConfig>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GooglePubSubIntegrationInput {
    status: Option<String>,
    subject_prefix: Option<String>,
    stream_name: Option<String>,
    stream_max_age_secs: Option<u64>,
    nats_ack_timeout_secs: Option<u64>,
    streaming_pull: Option<GooglePubSubStreamingPullInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GooglePubSubStreamingPullInput {
    subscription: Option<String>,
    max_outstanding_messages: Option<u32>,
    credentials: Option<SecretInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GithubWebhookConfig {
    webhook_secret: Option<SecretInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SlackWebhookConfig {
    signing_secret: Option<SecretInput>,
    timestamp_max_drift_secs: Option<u64>,
    max_body_bytes: Option<ByteCountInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SlackSocketModeConfig {
    app_token: Option<SecretInput>,
    api_base_url: Option<String>,
    intended_use: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TelegramWebhookConfig {
    webhook_secret: Option<SecretInput>,
    webhook_registration_mode: Option<String>,
    bot_token: Option<SecretInput>,
    public_webhook_url: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TwitterWebhookConfig {
    consumer_secret: Option<SecretInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GitlabWebhookConfig {
    signing_token: Option<SecretInput>,
    timestamp_tolerance_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinearWebhookConfig {
    webhook_secret: Option<SecretInput>,
    timestamp_tolerance_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MicrosoftGraphWebhookConfig {
    client_state: Option<SecretInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IncidentioWebhookConfig {
    signing_secret: Option<SecretInput>,
    timestamp_tolerance_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NotionWebhookConfig {
    verification_token: Option<SecretInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SentryWebhookConfig {
    client_secret: Option<SecretInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DatadogWebhookConfig {
    webhook_token: Option<SecretInput>,
    webhook_token_header: Option<String>,
    timestamp_tolerance_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoomWebhookConfig {
    secret_token: Option<SecretInput>,
    timestamp_tolerance_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrouteWebhookConfig {
    endpoint_url: Option<IdentifierInput>,
    public_keys: Option<Vec<IdentifierInput>>,
    timestamp_tolerance_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveKitWebhookConfig {
    api_key: Option<IdentifierInput>,
    api_secret: Option<SecretInput>,
    token_leeway_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaidWebhookConfig {
    client_id: Option<IdentifierInput>,
    secret: Option<SecretInput>,
    environment: Option<String>,
    api_base_url: Option<String>,
    timestamp_tolerance_secs: Option<u64>,
}

pub struct ResolvedHttpServerConfig {
    pub port: u16,
}

#[derive(Clone)]
pub struct SourceIntegration<T> {
    pub id: SourceIntegrationId,
    pub config: T,
}

impl<T> SourceIntegration<T> {
    fn new(id: SourceIntegrationId, config: T) -> Self {
        Self { id, config }
    }
}

pub struct ResolvedConfig {
    pub http_server: ResolvedHttpServerConfig,
    pub nats: trogon_nats::NatsConfig,
    pub github: Vec<SourceIntegration<crate::source::github::GithubConfig>>,
    pub discord: Option<crate::source::discord::DiscordConfig>,
    pub slack: Vec<SourceIntegration<crate::source::slack::SlackConfig>>,
    pub telegram: Vec<SourceIntegration<crate::source::telegram::TelegramSourceConfig>>,
    pub twitter: Vec<SourceIntegration<crate::source::twitter::TwitterConfig>>,
    pub gitlab: Vec<SourceIntegration<crate::source::gitlab::GitlabConfig>>,
    pub google_pubsub: Vec<SourceIntegration<crate::source::google_pubsub::GooglePubSubConfig>>,
    pub incidentio: Vec<SourceIntegration<crate::source::incidentio::IncidentioConfig>>,
    pub linear: Vec<SourceIntegration<crate::source::linear::LinearConfig>>,
    pub microsoft_graph: Vec<SourceIntegration<crate::source::microsoft_graph::MicrosoftGraphConfig>>,
    pub notion: Vec<SourceIntegration<crate::source::notion::NotionConfig>>,
    pub sentry: Vec<SourceIntegration<crate::source::sentry::SentryConfig>>,
    pub datadog: Vec<SourceIntegration<crate::source::datadog::DatadogConfig>>,
    pub zoom: Vec<SourceIntegration<crate::source::zoom::ZoomConfig>>,
    pub plaid: Vec<SourceIntegration<crate::source::plaid::PlaidConfig>>,
    pub livekit: Vec<SourceIntegration<crate::source::livekit::LiveKitConfig>>,
    pub enroute: Vec<SourceIntegration<crate::source::enroute::EnrouteConfig>>,
    pub whatsapp: Vec<SourceIntegration<WhatsAppConfig>>,
    pub webhooks: Option<WebhookConfig>,
}

impl ResolvedConfig {
    /// The longest `stream_max_age` across every configured source. The shared
    /// claim-check bucket must outlive the longest-retained message, so its TTL
    /// is derived from this maximum. `NoExpiry` dominates: if any stream never
    /// expires, the bucket must not either. Returns `None` when no source is
    /// configured.
    pub fn max_stream_max_age(&self) -> Option<StreamMaxAge> {
        longest_stream_max_age(self.stream_max_ages())
    }

    fn stream_max_ages(&self) -> impl Iterator<Item = StreamMaxAge> + '_ {
        self.discord
            .iter()
            .map(|c| c.stream_max_age)
            .chain(self.github.iter().map(|i| i.config.stream_max_age))
            .chain(self.slack.iter().map(|i| i.config.stream_max_age))
            .chain(self.telegram.iter().map(|i| i.config.stream_max_age))
            .chain(self.twitter.iter().map(|i| i.config.stream_max_age))
            .chain(self.gitlab.iter().map(|i| i.config.stream_max_age))
            .chain(self.google_pubsub.iter().map(|i| i.config.stream_max_age))
            .chain(self.incidentio.iter().map(|i| i.config.stream_max_age))
            .chain(self.linear.iter().map(|i| i.config.stream_max_age))
            .chain(self.microsoft_graph.iter().map(|i| i.config.stream_max_age))
            .chain(self.notion.iter().map(|i| i.config.stream_max_age))
            .chain(self.sentry.iter().map(|i| i.config.stream_max_age))
            .chain(self.datadog.iter().map(|i| i.config.stream_max_age))
            .chain(self.zoom.iter().map(|i| i.config.stream_max_age))
            .chain(self.plaid.iter().map(|i| i.config.stream_max_age))
            .chain(self.livekit.iter().map(|i| i.config.stream_max_age))
            .chain(self.enroute.iter().map(|i| i.config.stream_max_age))
            .chain(self.whatsapp.iter().map(|i| i.config.stream_max_age))
            .chain(self.webhooks.iter().map(|config| config.stream_max_age))
    }

    pub fn has_any_source(&self) -> bool {
        !self.github.is_empty()
            || self.discord.is_some()
            || !self.slack.is_empty()
            || !self.telegram.is_empty()
            || !self.twitter.is_empty()
            || !self.gitlab.is_empty()
            || !self.google_pubsub.is_empty()
            || !self.incidentio.is_empty()
            || !self.linear.is_empty()
            || !self.microsoft_graph.is_empty()
            || !self.notion.is_empty()
            || !self.sentry.is_empty()
            || !self.datadog.is_empty()
            || !self.zoom.is_empty()
            || !self.plaid.is_empty()
            || !self.livekit.is_empty()
            || !self.enroute.is_empty()
            || !self.whatsapp.is_empty()
            || self.webhooks.is_some()
    }
}

/// The longest retention across `ages`. `NoExpiry` dominates any bounded value,
/// so the claim bucket derived from it never expires while a message can still
/// be delivered. `None` when the iterator is empty.
fn longest_stream_max_age(ages: impl Iterator<Item = StreamMaxAge>) -> Option<StreamMaxAge> {
    ages.reduce(|acc, next| match (acc, next) {
        (StreamMaxAge::NoExpiry, _) | (_, StreamMaxAge::NoExpiry) => StreamMaxAge::NoExpiry,
        (StreamMaxAge::ExpireAfter(a), StreamMaxAge::ExpireAfter(b)) if b > a => next,
        (StreamMaxAge::ExpireAfter(_), StreamMaxAge::ExpireAfter(_)) => acc,
    })
}

/// The JetStream stream one source owns: the label it reports under, the
/// subject prefix its stream captures, and the stream's name.
struct StreamBinding<'a> {
    owner: String,
    subject_prefix: &'a str,
    stream_name: &'a str,
}

impl<'a> StreamBinding<'a> {
    fn new(owner: String, subject_prefix: &'a str, stream_name: &'a str) -> Self {
        Self {
            owner,
            subject_prefix,
            stream_name,
        }
    }

    /// Whether both streams would capture a common subject. A prefix captures
    /// itself and everything below it, so two prefixes overlap when they are
    /// equal or one is a token-wise ancestor of the other.
    fn overlaps(&self, other: &Self) -> bool {
        let (a, b) = (self.subject_prefix, other.subject_prefix);
        a == b || is_subject_ancestor(a, b) || is_subject_ancestor(b, a)
    }
}

fn is_subject_ancestor(ancestor: &str, subject: &str) -> bool {
    subject.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('.'))
}

fn integration_bindings<'a, T: 'a>(
    source: &'static str,
    integrations: &'a [SourceIntegration<T>],
    stream: impl Fn(&'a T) -> (&'a DottedNatsToken, &'a NatsToken) + 'a,
) -> impl Iterator<Item = StreamBinding<'a>> + 'a {
    integrations.iter().map(move |integration| {
        let (subject_prefix, stream_name) = stream(&integration.config);
        StreamBinding::new(format!("{source}/{}", integration.id), subject_prefix, stream_name)
    })
}

impl ResolvedConfig {
    fn stream_bindings(&self) -> Vec<StreamBinding<'_>> {
        let credential = StreamBinding::new(
            "gateway credentials".to_string(),
            crate::credential::constants::CREDENTIAL_EVENT_SUBJECT_PREFIX,
            crate::credential::constants::CREDENTIAL_STREAM,
        );
        let discord = self
            .discord
            .iter()
            .map(|c| StreamBinding::new("discord".to_string(), &c.subject_prefix, &c.stream_name));
        let webhooks = self
            .webhooks
            .iter()
            .map(|config| StreamBinding::new("webhooks".to_string(), &config.subject_prefix, &config.stream_name));
        std::iter::once(credential)
            .chain(discord)
            .chain(webhooks)
            .chain(integration_bindings("github", &self.github, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("slack", &self.slack, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("telegram", &self.telegram, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("twitter", &self.twitter, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("gitlab", &self.gitlab, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("google_pubsub", &self.google_pubsub, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("incidentio", &self.incidentio, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("linear", &self.linear, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("microsoft_graph", &self.microsoft_graph, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("notion", &self.notion, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("sentry", &self.sentry, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("datadog", &self.datadog, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("zoom", &self.zoom, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("plaid", &self.plaid, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("livekit", &self.livekit, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("enroute", &self.enroute, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .chain(integration_bindings("whatsapp", &self.whatsapp, |c| {
                (&c.subject_prefix, &c.stream_name)
            }))
            .collect()
    }
}

/// JetStream refuses a stream whose subjects overlap an existing stream, and a
/// stream name can be bound only once, so a clash would otherwise surface as a
/// provisioning failure at startup instead of a config error.
fn validate_stream_bindings(config: &ResolvedConfig) -> Vec<ConfigValidationError> {
    let bindings = config.stream_bindings();
    let mut errors = Vec::new();
    for (index, first) in bindings.iter().enumerate() {
        for second in &bindings[index + 1..] {
            if first.overlaps(second) {
                errors.push(ConfigValidationError::OverlappingSubjectPrefix {
                    first: first.owner.clone(),
                    first_prefix: first.subject_prefix.to_string(),
                    second: second.owner.clone(),
                    second_prefix: second.subject_prefix.to_string(),
                });
            }
            if first.stream_name == second.stream_name {
                errors.push(ConfigValidationError::DuplicateStreamName {
                    first: first.owner.clone(),
                    second: second.owner.clone(),
                    stream_name: first.stream_name.to_string(),
                });
            }
        }
    }
    errors
}

#[cfg(test)]
pub fn load(config_path: Option<&Path>) -> Result<ResolvedConfig, ConfigError> {
    load_with_overrides(config_path, &NatsArgs::default())
}

pub fn load_with_overrides(
    config_path: Option<&Path>,
    nats_overrides: &NatsArgs,
) -> Result<ResolvedConfig, ConfigError> {
    let cfg = load_config::<GatewayConfig>(config_path).map_err(ConfigError::Load)?;
    resolve(cfg, nats_overrides, &SystemEnv)
}

fn resolve(cfg: GatewayConfig, nats_overrides: &NatsArgs, env: &impl ReadEnv) -> Result<ResolvedConfig, ConfigError> {
    let nats = resolve_nats(&cfg.nats, nats_overrides, env).map_err(ConfigError::Nats)?;
    let mut errors = Vec::new();

    let webhooks = cfg.webhooks.and_then(|input| match input.resolve() {
        Ok(config) => config,
        Err(error) => {
            errors.push(ConfigValidationError::invalid("webhooks", "configuration", error));
            None
        }
    });

    let github = resolve_github_integrations(cfg.sources.github, env, &mut errors);
    let discord = resolve_discord(cfg.sources.discord, env, &mut errors);
    let slack = resolve_slack_integrations(cfg.sources.slack, env, &mut errors);
    let telegram = resolve_telegram_integrations(cfg.sources.telegram, env, &mut errors);
    let twitter = resolve_twitter_integrations(cfg.sources.twitter, env, &mut errors);
    let gitlab = resolve_gitlab_integrations(cfg.sources.gitlab, env, &mut errors);
    let google_pubsub = resolve_google_pubsub_integrations(cfg.sources.google_pubsub, env, &mut errors);
    let incidentio = resolve_incidentio_integrations(cfg.sources.incidentio, env, &mut errors);
    let linear = resolve_linear_integrations(cfg.sources.linear, env, &mut errors);
    let microsoft_graph = resolve_microsoft_graph_integrations(cfg.sources.microsoft_graph, env, &mut errors);
    let notion = resolve_notion_integrations(cfg.sources.notion, env, &mut errors);
    let sentry = resolve_sentry_integrations(cfg.sources.sentry, env, &mut errors);
    let datadog = resolve_datadog_integrations(cfg.sources.datadog, env, &mut errors);
    let zoom = resolve_zoom_integrations(cfg.sources.zoom, env, &mut errors);
    let plaid = resolve_plaid_integrations(cfg.sources.plaid, env, &mut errors);
    let livekit = resolve_livekit_integrations(cfg.sources.livekit, env, &mut errors);
    let enroute = resolve_enroute_integrations(cfg.sources.enroute, env, &mut errors);
    let whatsapp = resolve_whatsapp_integrations(cfg.sources.whatsapp, env, &mut errors);

    if !errors.is_empty() {
        return Err(ConfigError::Validation(AggregateValidationError(errors)));
    }

    let config = ResolvedConfig {
        http_server: ResolvedHttpServerConfig {
            port: cfg.http_server.port,
        },
        nats,
        github,
        discord,
        slack,
        telegram,
        twitter,
        gitlab,
        google_pubsub,
        incidentio,
        linear,
        microsoft_graph,
        notion,
        sentry,
        datadog,
        zoom,
        plaid,
        livekit,
        enroute,
        whatsapp,
        webhooks,
    };

    let errors = validate_stream_bindings(&config);
    if !errors.is_empty() {
        return Err(ConfigError::Validation(AggregateValidationError(errors)));
    }

    Ok(config)
}

fn resolve_github_integrations(
    section: GithubConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::github::GithubConfig>> {
    let GithubConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("github", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("github", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("github", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("github", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::GitHub,
            &id,
            "webhook_secret",
            CredentialKind::WebhookSecret,
            webhook.webhook_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let webhook_secret = match GitHubWebhookSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "github",
                    &id,
                    "webhook_secret",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "github",
                id: &id,
                subject_source_prefix: "github",
                stream_source_prefix: "GITHUB",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::github::GithubConfig {
                webhook_secret,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_discord(
    section: Option<DiscordConfig>,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<crate::source::discord::DiscordConfig> {
    let DiscordConfig {
        status,
        bot_token,
        gateway_intents,
        subject_prefix,
        stream_name,
        stream_max_age_secs,
        nats_ack_timeout_secs,
    } = section?;

    if !resolve_source_status("discord", status.as_deref(), errors) {
        return None;
    }

    let bot_token = match bot_token {
        Some(input) => match input.resolve(
            static_config_source_scope(SourceKind::Discord),
            CredentialKind::BotToken,
            env,
        ) {
            Ok(value) => match DiscordBotToken::new(value) {
                Ok(s) => Some(s),
                Err(e) => {
                    errors.push(ConfigValidationError::invalid("discord", "bot_token", e));
                    return None;
                }
            },
            Err(error) => {
                errors.push(ConfigValidationError::invalid("discord", "bot_token", error));
                return None;
            }
        },
        None => None,
    };

    let intents = if let Some(s) = gateway_intents.as_deref().filter(|s| !s.is_empty()) {
        match crate::source::discord::config::parse_gateway_intents(s) {
            Ok(i) => i,
            Err(e) => {
                errors.push(ConfigValidationError::invalid("discord", "gateway_intents", e));
                return None;
            }
        }
    } else {
        crate::source::discord::config::default_intents()
    };

    let subject_prefix = match DottedNatsToken::new(subject_prefix.as_deref().unwrap_or("discord")) {
        Ok(t) => t,
        Err(e) => {
            errors.push(ConfigValidationError::invalid_subject_token(
                "discord",
                "subject_prefix",
                e,
            ));
            return None;
        }
    };

    let stream_name = match NatsToken::new(stream_name.as_deref().unwrap_or("DISCORD")) {
        Ok(t) => t,
        Err(e) => {
            errors.push(ConfigValidationError::invalid_subject_token(
                "discord",
                "stream_name",
                e,
            ));
            return None;
        }
    };

    let nats_ack_timeout =
        match NonZeroDuration::from_secs(nats_ack_timeout_secs.unwrap_or(DEFAULT_NATS_ACK_TIMEOUT_SECS)) {
            Ok(d) => d,
            Err(err) => {
                errors.push(ConfigValidationError::invalid("discord", "nats_ack_timeout_secs", err));
                return None;
            }
        };

    let stream_max_age = match StreamMaxAge::from_secs(stream_max_age_secs.unwrap_or(DEFAULT_STREAM_MAX_AGE_SECS)) {
        Ok(age) => age,
        Err(err) => {
            errors.push(ConfigValidationError::invalid("discord", "stream_max_age_secs", err));
            return None;
        }
    };

    Some(crate::source::discord::DiscordConfig {
        bot_token,
        intents,
        subject_prefix,
        stream_name,
        stream_max_age,
        nats_ack_timeout,
    })
}

fn resolve_slack_integrations(
    section: SlackConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::slack::SlackConfig>> {
    let SlackConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("slack", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("slack", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("slack", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let requested_nats_ack_timeout = integration.nats_ack_timeout_secs.is_some();
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "slack",
                id: &id,
                subject_source_prefix: "slack",
                stream_source_prefix: "SLACK",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let transport = match resolve_slack_transport(&id, integration.webhook, integration.socket_mode, env, errors) {
            Some(transport) => transport,
            None => continue,
        };
        let ack_budget = AckBudget::new(requested_nats_ack_timeout.then_some(nats_ack_timeout));
        integrations.push(SourceIntegration::new(
            id,
            crate::source::slack::SlackConfig {
                subject_prefix,
                stream_name,
                stream_max_age,
                ack_budget,
                transport,
            },
        ));
    }
    integrations
}

fn resolve_slack_transport(
    id: &SourceIntegrationId,
    webhook: Option<SlackWebhookConfig>,
    socket_mode: Option<SlackSocketModeConfig>,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<SlackTransportConfig> {
    match (webhook, socket_mode) {
        (Some(webhook), None) => resolve_slack_webhook_transport(id, webhook, env, errors),
        (None, Some(socket_mode)) => resolve_slack_socket_mode_transport(id, socket_mode, env, errors),
        (Some(_), Some(_)) => {
            errors.push(ConfigValidationError::invalid_integration(
                "slack",
                id,
                "transport",
                SlackTransportConflictError,
            ));
            None
        }
        (None, None) => {
            errors.push(ConfigValidationError::missing_integration("slack", id, "transport"));
            None
        }
    }
}

fn resolve_slack_webhook_transport(
    id: &SourceIntegrationId,
    webhook: SlackWebhookConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<SlackTransportConfig> {
    let secret = require_integration_value(
        SourceKind::Slack,
        id,
        "signing_secret",
        CredentialKind::SigningSecret,
        webhook.signing_secret,
        env,
        errors,
    )?;
    let signing_secret = match SlackSigningSecret::new(secret) {
        Ok(secret) => secret,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "slack",
                id,
                "signing_secret",
                error,
            ));
            return None;
        }
    };
    let timestamp_max_drift = match NonZeroDuration::from_secs(
        webhook
            .timestamp_max_drift_secs
            .unwrap_or(DEFAULT_SLACK_TIMESTAMP_MAX_DRIFT_SECS),
    ) {
        Ok(duration) => duration,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "slack",
                id,
                "timestamp_max_drift_secs",
                error,
            ));
            return None;
        }
    };

    let max_body_size = match webhook.max_body_bytes {
        Some(input) => match input.resolve(env) {
            Ok(size) => size,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "slack",
                    id,
                    "max_body_bytes",
                    error,
                ));
                return None;
            }
        },
        None => DEFAULT_HTTP_BODY_SIZE_MAX,
    };

    Some(SlackTransportConfig::Webhook(SlackWebhookSourceConfig {
        signing_secret,
        timestamp_max_drift,
        max_body_size,
    }))
}

fn resolve_slack_socket_mode_transport(
    id: &SourceIntegrationId,
    socket_mode: SlackSocketModeConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<SlackTransportConfig> {
    let token = require_integration_value(
        SourceKind::Slack,
        id,
        "app_token",
        CredentialKind::AppToken,
        socket_mode.app_token,
        env,
        errors,
    )?;
    let app_token = match SlackAppToken::new(token) {
        Ok(token) => token,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "slack",
                id,
                "app_token",
                error,
            ));
            return None;
        }
    };

    let api_base_url = match SlackApiBaseUrl::new(socket_mode.api_base_url.as_deref().unwrap_or(DEFAULT_API_BASE_URL)) {
        Ok(url) => url,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "slack",
                id,
                "api_base_url",
                error,
            ));
            return None;
        }
    };

    let intended_use = match socket_mode
        .intended_use
        .ok_or(SlackSocketModeIntendedUseError::Missing)
        .and_then(|value| value.parse::<SlackSocketModeIntendedUse>())
    {
        Ok(intended_use) => intended_use,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "slack",
                id,
                "intended_use",
                error,
            ));
            return None;
        }
    };

    Some(SlackTransportConfig::SocketMode(SlackSocketModeSourceConfig {
        app_token,
        api_base_url,
        intended_use,
    }))
}

fn resolve_telegram_integrations(
    section: TelegramConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::telegram::TelegramSourceConfig>> {
    let TelegramConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("telegram", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("telegram", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("telegram", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("telegram", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Telegram,
            &id,
            "webhook_secret",
            CredentialKind::WebhookSecret,
            webhook.webhook_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let webhook_secret = match TelegramWebhookSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "telegram",
                    &id,
                    "webhook_secret",
                    error,
                ));
                continue;
            }
        };
        let registration = match resolve_telegram_integration_registration(
            &id,
            webhook.webhook_registration_mode.as_deref().unwrap_or("manual"),
            webhook.bot_token,
            webhook.public_webhook_url,
            env,
            errors,
        ) {
            Some(Ok(registration)) => Some(registration),
            Some(Err(())) => continue,
            None => None,
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "telegram",
                id: &id,
                subject_source_prefix: "telegram",
                stream_source_prefix: "TELEGRAM",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::telegram::TelegramSourceConfig {
                webhook_secret,
                registration,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_telegram_integration_registration(
    id: &SourceIntegrationId,
    webhook_registration_mode: &str,
    bot_token: Option<SecretInput>,
    public_webhook_url: Option<String>,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<Result<TelegramWebhookRegistrationConfig, ()>> {
    let mode = match webhook_registration_mode.parse::<TelegramWebhookRegistrationMode>() {
        Ok(mode) => mode,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "telegram",
                id,
                "webhook_registration_mode",
                error,
            ));
            return Some(Err(()));
        }
    };

    if !mode.registers_on_startup() {
        return None;
    }

    let public_webhook_url = public_webhook_url.filter(|value| !value.is_empty());
    let bot_token = match bot_token {
        Some(input) => match input.resolve(
            static_config_integration_scope(SourceKind::Telegram, id),
            CredentialKind::BotToken,
            env,
        ) {
            Ok(value) => Some(value),
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "telegram",
                    id,
                    "bot_token",
                    error,
                ));
                return Some(Err(()));
            }
        },
        None => None,
    };

    match (bot_token, public_webhook_url) {
        (None, None) => {
            errors.push(ConfigValidationError::missing_integration("telegram", id, "bot_token"));
            errors.push(ConfigValidationError::missing_integration(
                "telegram",
                id,
                "public_webhook_url",
            ));
            Some(Err(()))
        }
        (Some(_), None) => {
            errors.push(ConfigValidationError::missing_integration(
                "telegram",
                id,
                "public_webhook_url",
            ));
            Some(Err(()))
        }
        (None, Some(_)) => {
            errors.push(ConfigValidationError::missing_integration("telegram", id, "bot_token"));
            Some(Err(()))
        }
        (Some(bot_token), Some(public_webhook_url)) => {
            let bot_token = match TelegramBotToken::new(bot_token) {
                Ok(value) => value,
                Err(error) => {
                    errors.push(ConfigValidationError::invalid_integration(
                        "telegram",
                        id,
                        "bot_token",
                        error,
                    ));
                    return Some(Err(()));
                }
            };

            let public_webhook_url = match TelegramPublicWebhookUrl::new(public_webhook_url) {
                Ok(value) => value,
                Err(error) => {
                    errors.push(ConfigValidationError::invalid_integration(
                        "telegram",
                        id,
                        "public_webhook_url",
                        error,
                    ));
                    return Some(Err(()));
                }
            };

            Some(Ok(TelegramWebhookRegistrationConfig {
                bot_token,
                public_webhook_url,
            }))
        }
    }
}

fn resolve_twitter_integrations(
    section: TwitterConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::twitter::TwitterConfig>> {
    let TwitterConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("twitter", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("twitter", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("twitter", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("twitter", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Twitter,
            &id,
            "consumer_secret",
            CredentialKind::ConsumerSecret,
            webhook.consumer_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let consumer_secret = match TwitterConsumerSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "twitter",
                    &id,
                    "consumer_secret",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "twitter",
                id: &id,
                subject_source_prefix: "twitter",
                stream_source_prefix: "TWITTER",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::twitter::TwitterConfig {
                consumer_secret,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_gitlab_integrations(
    section: GitlabConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::gitlab::GitlabConfig>> {
    let GitlabConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("gitlab", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("gitlab", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("gitlab", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("gitlab", &id, "webhook"));
            continue;
        };
        let Some(token) = require_integration_value(
            SourceKind::Gitlab,
            &id,
            "signing_token",
            CredentialKind::SigningToken,
            webhook.signing_token,
            env,
            errors,
        ) else {
            continue;
        };
        let signing_token = match GitLabSigningToken::new(token) {
            Ok(token) => token,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "gitlab",
                    &id,
                    "signing_token",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "gitlab",
                id: &id,
                subject_source_prefix: "gitlab",
                stream_source_prefix: "GITLAB",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let timestamp_tolerance = match NonZeroDuration::from_secs(
            webhook
                .timestamp_tolerance_secs
                .unwrap_or(DEFAULT_GITLAB_TIMESTAMP_TOLERANCE_SECS),
        ) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "gitlab",
                    &id,
                    "timestamp_tolerance_secs",
                    error,
                ));
                continue;
            }
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::gitlab::GitlabConfig {
                signing_token,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                timestamp_tolerance,
            },
        ));
    }
    integrations
}

fn resolve_linear_integrations(
    section: LinearConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::linear::LinearConfig>> {
    let LinearConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("linear", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("linear", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("linear", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("linear", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Linear,
            &id,
            "webhook_secret",
            CredentialKind::WebhookSecret,
            webhook.webhook_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let webhook_secret = match LinearWebhookSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "linear",
                    &id,
                    "webhook_secret",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "linear",
                id: &id,
                subject_source_prefix: "linear",
                stream_source_prefix: "LINEAR",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::linear::LinearConfig {
                webhook_secret,
                subject_prefix,
                stream_name,
                stream_max_age,
                timestamp_tolerance: NonZeroDuration::from_secs(
                    webhook
                        .timestamp_tolerance_secs
                        .unwrap_or(DEFAULT_LINEAR_TIMESTAMP_TOLERANCE_SECS),
                )
                .ok(),
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_google_pubsub_integrations(
    section: GooglePubSubConfigInput,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::google_pubsub::GooglePubSubConfig>> {
    let GooglePubSubConfigInput {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("google_pubsub", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("google_pubsub", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("google_pubsub", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "google_pubsub",
                id: &id,
                subject_source_prefix: "google-pubsub",
                stream_source_prefix: "GOOGLE_PUBSUB",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let Some(transport) = resolve_google_pubsub_transport(&id, integration.streaming_pull, env, errors) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::google_pubsub::GooglePubSubConfig {
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                transport,
            },
        ));
    }
    integrations
}

fn resolve_google_pubsub_transport(
    id: &SourceIntegrationId,
    streaming_pull: Option<GooglePubSubStreamingPullInput>,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<GooglePubSubTransportConfig> {
    let Some(streaming_pull) = streaming_pull else {
        errors.push(ConfigValidationError::missing_integration(
            "google_pubsub",
            id,
            "transport",
        ));
        return None;
    };

    let subscription = match streaming_pull.subscription {
        Some(raw) => match PubSubSubscriptionName::new(raw) {
            Ok(subscription) => Some(subscription),
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "google_pubsub",
                    id,
                    "subscription",
                    error,
                ));
                None
            }
        },
        None => {
            errors.push(ConfigValidationError::missing_integration(
                "google_pubsub",
                id,
                "subscription",
            ));
            None
        }
    };

    let (max_outstanding_messages, max_outstanding_messages_valid) =
        match streaming_pull.max_outstanding_messages.map(MaxOutstandingMessages::new) {
            Some(Ok(max)) => (Some(max), true),
            Some(Err(error)) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "google_pubsub",
                    id,
                    "max_outstanding_messages",
                    error,
                ));
                (None, false)
            }
            None => (None, true),
        };

    let credentials = require_integration_value(
        SourceKind::GooglePubSub,
        id,
        "credentials",
        CredentialKind::ServiceAccountCredentials,
        streaming_pull.credentials,
        env,
        errors,
    )
    .and_then(|document| match GoogleCredentials::parse(document) {
        Ok(credentials) => Some(credentials),
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                "google_pubsub",
                id,
                "credentials",
                error,
            ));
            None
        }
    });

    let (Some(subscription), Some(credentials), true) = (subscription, credentials, max_outstanding_messages_valid)
    else {
        return None;
    };

    Some(GooglePubSubTransportConfig::StreamingPull(StreamingPullConfig {
        subscription,
        max_outstanding_messages,
        credentials,
    }))
}

fn resolve_microsoft_graph_integrations(
    section: MicrosoftGraphConfigInput,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::microsoft_graph::MicrosoftGraphConfig>> {
    let MicrosoftGraphConfigInput {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("microsoft_graph", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("microsoft_graph", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("microsoft_graph", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration(
                "microsoft_graph",
                &id,
                "webhook",
            ));
            continue;
        };
        let Some(raw_client_state) = require_integration_value(
            SourceKind::MicrosoftGraph,
            &id,
            "client_state",
            CredentialKind::ClientState,
            webhook.client_state,
            env,
            errors,
        ) else {
            continue;
        };
        let client_state = match MicrosoftGraphClientState::new(raw_client_state) {
            Ok(client_state) => client_state,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "microsoft_graph",
                    &id,
                    "client_state",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "microsoft_graph",
                id: &id,
                subject_source_prefix: "microsoft-graph",
                stream_source_prefix: "MICROSOFT_GRAPH",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::microsoft_graph::MicrosoftGraphConfig {
                client_state,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_incidentio_integrations(
    section: IncidentioConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<IncidentioSourceConfig>> {
    let IncidentioConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("incidentio", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("incidentio", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("incidentio", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("incidentio", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Incidentio,
            &id,
            "signing_secret",
            CredentialKind::SigningSecret,
            webhook.signing_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let signing_secret = match IncidentioSigningSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "incidentio",
                    &id,
                    "signing_secret",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "incidentio",
                id: &id,
                subject_source_prefix: "incidentio",
                stream_source_prefix: "INCIDENTIO",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let timestamp_tolerance = match NonZeroDuration::from_secs(
            webhook
                .timestamp_tolerance_secs
                .unwrap_or(DEFAULT_INCIDENTIO_TIMESTAMP_TOLERANCE_SECS),
        ) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "incidentio",
                    &id,
                    "timestamp_tolerance_secs",
                    error,
                ));
                continue;
            }
        };
        integrations.push(SourceIntegration::new(
            id,
            IncidentioSourceConfig {
                signing_secret,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                timestamp_tolerance,
            },
        ));
    }
    integrations
}

fn resolve_zoom_integrations(
    section: ZoomConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<ZoomSourceConfig>> {
    let ZoomConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("zoom", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("zoom", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("zoom", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("zoom", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Zoom,
            &id,
            "secret_token",
            CredentialKind::SecretToken,
            webhook.secret_token,
            env,
            errors,
        ) else {
            continue;
        };
        let secret_token = match ZoomSecretToken::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "zoom",
                    &id,
                    "secret_token",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "zoom",
                id: &id,
                subject_source_prefix: "zoom",
                stream_source_prefix: "ZOOM",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let timestamp_tolerance = match NonZeroDuration::from_secs(
            webhook
                .timestamp_tolerance_secs
                .unwrap_or(DEFAULT_ZOOM_TIMESTAMP_TOLERANCE_SECS),
        ) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "zoom",
                    &id,
                    "timestamp_tolerance_secs",
                    error,
                ));
                continue;
            }
        };
        integrations.push(SourceIntegration::new(
            id,
            ZoomSourceConfig {
                secret_token,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                timestamp_tolerance,
            },
        ));
    }
    integrations
}

fn resolve_livekit_integrations(
    section: LiveKitConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<LiveKitSourceConfig>> {
    let LiveKitConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("livekit", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("livekit", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("livekit", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("livekit", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::LiveKit,
            &id,
            "api_secret",
            CredentialKind::SigningSecret,
            webhook.api_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let api_secret = match LiveKitApiSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "livekit",
                    &id,
                    "api_secret",
                    error,
                ));
                continue;
            }
        };
        let Some(raw_api_key) = webhook.api_key else {
            errors.push(ConfigValidationError::missing_integration("livekit", &id, "api_key"));
            continue;
        };
        let raw_api_key = match raw_api_key.resolve(env) {
            Ok(raw_api_key) => raw_api_key,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "livekit", &id, "api_key", error,
                ));
                continue;
            }
        };
        let api_key = match LiveKitApiKey::new(raw_api_key) {
            Ok(api_key) => api_key,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "livekit", &id, "api_key", error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "livekit",
                id: &id,
                subject_source_prefix: "livekit",
                stream_source_prefix: "LIVEKIT",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let token_leeway =
            match NonZeroDuration::from_secs(webhook.token_leeway_secs.unwrap_or(DEFAULT_LIVEKIT_TOKEN_LEEWAY_SECS)) {
                Ok(duration) => duration,
                Err(error) => {
                    errors.push(ConfigValidationError::invalid_integration(
                        "livekit",
                        &id,
                        "token_leeway_secs",
                        error,
                    ));
                    continue;
                }
            };
        integrations.push(SourceIntegration::new(
            id,
            LiveKitSourceConfig {
                api_key,
                api_secret,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                token_leeway,
            },
        ));
    }
    integrations
}

fn resolve_enroute_integrations(
    section: EnrouteConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<EnrouteSourceConfig>> {
    let EnrouteConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("enroute", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("enroute", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("enroute", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("enroute", &id, "webhook"));
            continue;
        };
        let Some(raw_endpoint_url) = webhook.endpoint_url else {
            errors.push(ConfigValidationError::missing_integration(
                "enroute",
                &id,
                "endpoint_url",
            ));
            continue;
        };
        let raw_endpoint_url = match raw_endpoint_url.resolve(env) {
            Ok(raw_endpoint_url) => raw_endpoint_url,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "enroute",
                    &id,
                    "endpoint_url",
                    error,
                ));
                continue;
            }
        };
        let endpoint = match EnrouteEndpoint::new(raw_endpoint_url) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "enroute",
                    &id,
                    "endpoint_url",
                    error,
                ));
                continue;
            }
        };
        let raw_public_keys = match webhook.public_keys {
            Some(raw_public_keys) if !raw_public_keys.is_empty() => raw_public_keys,
            _ => {
                errors.push(ConfigValidationError::missing_integration(
                    "enroute",
                    &id,
                    "public_keys",
                ));
                continue;
            }
        };
        let mut public_keys = Vec::with_capacity(raw_public_keys.len());
        let mut keys_valid = true;
        for raw_public_key in raw_public_keys {
            let key = raw_public_key
                .resolve(env)
                .map_err(|error| ConfigValidationError::invalid_integration("enroute", &id, "public_keys", error))
                .and_then(|raw| {
                    EnrouteHookKey::new(raw).map_err(|error| {
                        ConfigValidationError::invalid_integration("enroute", &id, "public_keys", error)
                    })
                });
            match key {
                Ok(key) => public_keys.push(key),
                Err(error) => {
                    errors.push(error);
                    keys_valid = false;
                }
            }
        }
        if !keys_valid {
            continue;
        }
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "enroute",
                id: &id,
                subject_source_prefix: "enroute",
                stream_source_prefix: "ENROUTE",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let timestamp_tolerance = match NonZeroDuration::from_secs(
            webhook
                .timestamp_tolerance_secs
                .unwrap_or(DEFAULT_ENROUTE_TIMESTAMP_TOLERANCE_SECS),
        ) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "enroute",
                    &id,
                    "timestamp_tolerance_secs",
                    error,
                ));
                continue;
            }
        };
        integrations.push(SourceIntegration::new(
            id,
            EnrouteSourceConfig {
                endpoint,
                public_keys,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                timestamp_tolerance,
            },
        ));
    }
    integrations
}

fn resolve_plaid_integrations(
    section: PlaidConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<PlaidSourceConfig>> {
    let PlaidConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("plaid", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("plaid", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("plaid", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("plaid", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Plaid,
            &id,
            "secret",
            CredentialKind::ClientSecret,
            webhook.secret,
            env,
            errors,
        ) else {
            continue;
        };
        let secret = match PlaidSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "plaid", &id, "secret", error,
                ));
                continue;
            }
        };
        let Some(raw_client_id) = webhook.client_id else {
            errors.push(ConfigValidationError::missing_integration("plaid", &id, "client_id"));
            continue;
        };
        let raw_client_id = match raw_client_id.resolve(env) {
            Ok(raw_client_id) => raw_client_id,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "plaid",
                    &id,
                    "client_id",
                    error,
                ));
                continue;
            }
        };
        let client_id = match PlaidClientId::new(raw_client_id) {
            Ok(client_id) => client_id,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "plaid",
                    &id,
                    "client_id",
                    error,
                ));
                continue;
            }
        };
        let Some(raw_environment) = webhook.environment else {
            errors.push(ConfigValidationError::missing_integration("plaid", &id, "environment"));
            continue;
        };
        let environment = match PlaidEnvironment::parse(&raw_environment) {
            Ok(environment) => environment,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "plaid",
                    &id,
                    "environment",
                    error,
                ));
                continue;
            }
        };
        let api_base_url = match PlaidApiBaseUrl::new(
            webhook
                .api_base_url
                .as_deref()
                .unwrap_or_else(|| environment.default_api_base_url()),
        ) {
            Ok(api_base_url) => api_base_url,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "plaid",
                    &id,
                    "api_base_url",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "plaid",
                id: &id,
                subject_source_prefix: "plaid",
                stream_source_prefix: "PLAID",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let timestamp_tolerance = match NonZeroDuration::from_secs(
            webhook
                .timestamp_tolerance_secs
                .unwrap_or(DEFAULT_PLAID_TIMESTAMP_TOLERANCE_SECS),
        ) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "plaid",
                    &id,
                    "timestamp_tolerance_secs",
                    error,
                ));
                continue;
            }
        };
        integrations.push(SourceIntegration::new(
            id,
            PlaidSourceConfig {
                client_id,
                secret,
                api_base_url,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                timestamp_tolerance,
            },
        ));
    }
    integrations
}

fn resolve_notion_integrations(
    section: NotionConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::notion::NotionConfig>> {
    let NotionConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("notion", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("notion", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("notion", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("notion", &id, "webhook"));
            continue;
        };
        let Some(raw_token) = require_integration_value(
            SourceKind::Notion,
            &id,
            "verification_token",
            CredentialKind::VerificationToken,
            webhook.verification_token,
            env,
            errors,
        ) else {
            continue;
        };
        let verification_token = match NotionVerificationToken::new(raw_token) {
            Ok(token) => token,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "notion",
                    &id,
                    "verification_token",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "notion",
                id: &id,
                subject_source_prefix: "notion",
                stream_source_prefix: "NOTION",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        integrations.push(SourceIntegration::new(
            id,
            crate::source::notion::NotionConfig {
                verification_token,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_sentry_integrations(
    section: SentryConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::sentry::SentryConfig>> {
    let SentryConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("sentry", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("sentry", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("sentry", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("sentry", &id, "webhook"));
            continue;
        };
        let Some(secret) = require_integration_value(
            SourceKind::Sentry,
            &id,
            "client_secret",
            CredentialKind::ClientSecret,
            webhook.client_secret,
            env,
            errors,
        ) else {
            continue;
        };
        let client_secret = match SentryClientSecret::new(secret) {
            Ok(secret) => secret,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "sentry",
                    &id,
                    "client_secret",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "sentry",
                id: &id,
                subject_source_prefix: "sentry",
                stream_source_prefix: "SENTRY",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: SENTRY_MAX_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        if integration.nats_ack_timeout_secs.unwrap_or(SENTRY_MAX_ACK_TIMEOUT_SECS) > SENTRY_MAX_ACK_TIMEOUT_SECS {
            errors.push(ConfigValidationError::invalid_integration(
                "sentry",
                &id,
                "nats_ack_timeout_secs",
                DurationTooLongError::new(SENTRY_MAX_ACK_TIMEOUT_SECS),
            ));
            continue;
        }
        integrations.push(SourceIntegration::new(
            id,
            crate::source::sentry::SentryConfig {
                client_secret,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_datadog_integrations(
    section: DatadogConfig,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<crate::source::datadog::DatadogConfig>> {
    let DatadogConfig {
        status,
        integrations: configured_integrations,
    } = section;
    let mut integrations = Vec::new();
    if !resolve_source_status("datadog", status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in configured_integrations {
        let Some(id) = resolve_integration_id("datadog", raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status("datadog", &id, integration.status.as_deref(), errors) {
            continue;
        }
        let Some(webhook) = integration.webhook else {
            errors.push(ConfigValidationError::missing_integration("datadog", &id, "webhook"));
            continue;
        };
        let Some(token) = require_integration_value(
            SourceKind::Datadog,
            &id,
            "webhook_token",
            CredentialKind::WebhookToken,
            webhook.webhook_token,
            env,
            errors,
        ) else {
            continue;
        };
        let webhook_token = match DatadogWebhookToken::new(token) {
            Ok(token) => token,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    "datadog",
                    &id,
                    "webhook_token",
                    error,
                ));
                continue;
            }
        };
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: "datadog",
                id: &id,
                subject_source_prefix: "datadog",
                stream_source_prefix: "DATADOG",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        ) else {
            continue;
        };
        let webhook_token_header = match webhook.webhook_token_header {
            Some(raw) => match HeaderName::try_from(raw.trim()) {
                Ok(header) => header,
                Err(error) => {
                    errors.push(ConfigValidationError::invalid_integration(
                        "datadog",
                        &id,
                        "webhook_token_header",
                        error,
                    ));
                    continue;
                }
            },
            None => HeaderName::from_static(crate::source::datadog::constants::DEFAULT_HEADER_WEBHOOK_TOKEN),
        };
        let timestamp_tolerance = webhook
            .timestamp_tolerance_secs
            .and_then(|secs| NonZeroDuration::from_secs(secs).ok());
        integrations.push(SourceIntegration::new(
            id,
            crate::source::datadog::DatadogConfig {
                webhook_token,
                webhook_token_header,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
                timestamp_tolerance,
            },
        ));
    }
    integrations
}

#[derive(Debug, thiserror::Error)]
#[error("the verification token and app secret must be distinct")]
struct WhatsAppCredentialReuseError;

#[derive(Debug, thiserror::Error)]
#[error("must not exceed Meta's {0} byte payload limit")]
struct WhatsAppPayloadLimitError(usize);

fn resolve_whatsapp_integrations(
    section: WhatsAppConfigInput,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Vec<SourceIntegration<WhatsAppConfig>> {
    const SOURCE: &str = "whatsapp";
    let mut integrations = Vec::new();
    if !resolve_source_status(SOURCE, section.status.as_deref(), errors) {
        return integrations;
    }
    for (raw_id, integration) in section.integrations {
        let Some(id) = resolve_integration_id(SOURCE, raw_id, errors) else {
            continue;
        };
        if !resolve_integration_source_status(SOURCE, &id, integration.status.as_deref(), errors) {
            continue;
        }
        let fields = resolve_common_integration_fields(
            CommonIntegrationFieldsInput {
                source: SOURCE,
                id: &id,
                subject_source_prefix: SOURCE,
                stream_source_prefix: "WHATSAPP",
                subject_prefix: integration.subject_prefix,
                stream_name: integration.stream_name,
                stream_max_age_secs: integration.stream_max_age_secs,
                nats_ack_timeout_secs: integration.nats_ack_timeout_secs,
                default_nats_ack_timeout_secs: DEFAULT_NATS_ACK_TIMEOUT_SECS,
            },
            errors,
        );
        let Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout)) = fields else {
            continue;
        };
        let webhook = match resolve_whatsapp_webhook(&id, integration.webhook, env) {
            Ok(webhook) => webhook,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        integrations.push(SourceIntegration::new(
            id,
            WhatsAppConfig {
                webhook,
                subject_prefix,
                stream_name,
                stream_max_age,
                nats_ack_timeout,
            },
        ));
    }
    integrations
}

fn resolve_whatsapp_webhook(
    id: &SourceIntegrationId,
    input: Option<WhatsAppWebhookInput>,
    env: &impl ReadEnv,
) -> Result<WhatsAppWebhookConfig, ConfigValidationError> {
    let webhook = input.ok_or_else(|| ConfigValidationError::missing_integration("whatsapp", id, "webhook"))?;
    let waba_id = require_whatsapp_field(id, "waba_id", webhook.waba_id, MetaObjectId::new)?;
    let phone_number_id = require_whatsapp_field(id, "phone_number_id", webhook.phone_number_id, MetaObjectId::new)?;
    let resolve_secret = |input: SecretInput| -> Result<SecretString, SecretInputError> {
        let plaintext = StaticConfigSecretInput::from(input).resolve_plaintext(env)?;
        SecretString::new(SecretInput::decode(plaintext)?)
            .map_err(|error| StaticConfigSecretStoreError::EmptySecretError(error).into())
    };
    let verify_token = require_whatsapp_field(id, "verify_token", webhook.verify_token, resolve_secret)?;
    let app_secret = require_whatsapp_field(id, "app_secret", webhook.app_secret, resolve_secret)?;
    if verify_token.as_str() == app_secret.as_str() {
        return Err(ConfigValidationError::invalid_integration(
            "whatsapp",
            id,
            "app_secret",
            WhatsAppCredentialReuseError,
        ));
    }
    let max_body_bytes = webhook
        .max_body_bytes
        .map(|value| value.resolve(env))
        .transpose()
        .map_err(|error| ConfigValidationError::invalid_integration("whatsapp", id, "max_body_bytes", error))?
        .unwrap_or(WHATSAPP_BODY_SIZE_MAX);
    if max_body_bytes.as_usize() > WHATSAPP_BODY_SIZE_MAX.as_usize() {
        return Err(ConfigValidationError::invalid_integration(
            "whatsapp",
            id,
            "max_body_bytes",
            WhatsAppPayloadLimitError(WHATSAPP_BODY_SIZE_MAX.as_usize()),
        ));
    }
    Ok(WhatsAppWebhookConfig {
        waba_id,
        phone_number_id,
        verify_token,
        app_secret,
        max_body_bytes,
    })
}

fn require_whatsapp_field<T, U, E: std::error::Error + Send + Sync + 'static>(
    id: &SourceIntegrationId,
    field: &'static str,
    input: Option<T>,
    resolve: impl FnOnce(T) -> Result<U, E>,
) -> Result<U, ConfigValidationError> {
    let input = input.ok_or_else(|| ConfigValidationError::missing_integration("whatsapp", id, field))?;
    resolve(input).map_err(|error| ConfigValidationError::invalid_integration("whatsapp", id, field, error))
}

fn resolve_integration_id(
    source: &'static str,
    raw_id: String,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<SourceIntegrationId> {
    match SourceIntegrationId::new(&raw_id) {
        Ok(id) => Some(id),
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration_id(source, raw_id, error));
            None
        }
    }
}

fn require_integration_value(
    source: SourceKind,
    id: &SourceIntegrationId,
    field: &'static str,
    kind: CredentialKind,
    value: Option<SecretInput>,
    env: &impl ReadEnv,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<String> {
    match value {
        Some(value) => match value.resolve(static_config_integration_scope(source, id), kind, env) {
            Ok(value) => Some(value),
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    source.as_str(),
                    id,
                    field,
                    error,
                ));
                None
            }
        },
        None => {
            errors.push(ConfigValidationError::missing_integration(source.as_str(), id, field));
            None
        }
    }
}

fn static_config_source_scope(source: SourceKind) -> CredentialScope {
    CredentialScope::source(CredentialOwnerId::static_config(), source)
}

fn static_config_integration_scope(source: SourceKind, id: &SourceIntegrationId) -> CredentialScope {
    CredentialScope::integration(CredentialOwnerId::static_config(), source, id.clone())
}

struct CommonIntegrationFieldsInput<'a> {
    source: &'static str,
    id: &'a SourceIntegrationId,
    subject_source_prefix: &'static str,
    stream_source_prefix: &'static str,
    subject_prefix: Option<String>,
    stream_name: Option<String>,
    stream_max_age_secs: Option<u64>,
    nats_ack_timeout_secs: Option<u64>,
    default_nats_ack_timeout_secs: u64,
}

fn resolve_common_integration_fields(
    input: CommonIntegrationFieldsInput<'_>,
    errors: &mut Vec<ConfigValidationError>,
) -> Option<(DottedNatsToken, NatsToken, StreamMaxAge, NonZeroDuration)> {
    let CommonIntegrationFieldsInput {
        source,
        id,
        subject_source_prefix,
        stream_source_prefix,
        subject_prefix,
        stream_name,
        stream_max_age_secs,
        nats_ack_timeout_secs,
        default_nats_ack_timeout_secs,
    } = input;

    let subject_prefix = match DottedNatsToken::new(
        subject_prefix.unwrap_or_else(|| default_integration_subject_prefix(subject_source_prefix, id)),
    ) {
        Ok(token) => token,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration_subject_token(
                source,
                id,
                "subject_prefix",
                error,
            ));
            return None;
        }
    };

    let stream_name = match NatsToken::new(
        stream_name.unwrap_or_else(|| default_integration_stream_name(stream_source_prefix, id)),
    ) {
        Ok(token) => token,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration_subject_token(
                source,
                id,
                "stream_name",
                error,
            ));
            return None;
        }
    };

    let stream_max_age = match StreamMaxAge::from_secs(stream_max_age_secs.unwrap_or(DEFAULT_STREAM_MAX_AGE_SECS)) {
        Ok(age) => age,
        Err(error) => {
            errors.push(ConfigValidationError::invalid_integration(
                source,
                id,
                "stream_max_age_secs",
                error,
            ));
            return None;
        }
    };

    let nats_ack_timeout =
        match NonZeroDuration::from_secs(nats_ack_timeout_secs.unwrap_or(default_nats_ack_timeout_secs)) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(
                    source,
                    id,
                    "nats_ack_timeout_secs",
                    error,
                ));
                return None;
            }
        };

    Some((subject_prefix, stream_name, stream_max_age, nats_ack_timeout))
}

fn default_integration_subject_prefix(source: &str, id: &SourceIntegrationId) -> String {
    format!("{}-{}", source, id.as_str())
}

fn default_integration_stream_name(source: &str, id: &SourceIntegrationId) -> String {
    format!("{}_{}", source, id.stream_name_suffix())
}

fn resolve_source_status(source: &'static str, status: Option<&str>, errors: &mut Vec<ConfigValidationError>) -> bool {
    let status = match status {
        Some(value) => match value.parse::<SourceStatus>() {
            Ok(status) => status,
            Err(err) => {
                errors.push(ConfigValidationError::invalid(source, "status", err));
                return false;
            }
        },
        None => SourceStatus::default(),
    };

    status.is_enabled()
}

fn resolve_integration_source_status(
    source: &'static str,
    id: &SourceIntegrationId,
    status: Option<&str>,
    errors: &mut Vec<ConfigValidationError>,
) -> bool {
    let status = match status {
        Some(value) => match value.parse::<SourceStatus>() {
            Ok(status) => status,
            Err(error) => {
                errors.push(ConfigValidationError::invalid_integration(source, id, "status", error));
                return false;
            }
        },
        None => SourceStatus::default(),
    };

    status.is_enabled()
}

#[cfg(test)]
mod tests;
