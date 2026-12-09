//! The metadata record beside a session log.

pub use crate::constants::CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION;
pub use crate::constants::CAPTURED_REVIEW_METADATA_SCHEMA_VERSION;
pub use crate::constants::COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION;
pub use crate::constants::CONVERSATION_MIGRATION_BACKUP_FILE;
pub use crate::constants::CONVERSATION_MIGRATION_TEMP_FILE;
pub use crate::constants::MAX_PERMISSION_STATE_BYTES;
pub use crate::constants::MAX_RECOVERY_CHECKPOINT_BYTES;
pub use crate::constants::MAX_SESSION_METADATA_BYTES;
pub use crate::constants::MAX_SESSION_TITLE_BYTES;
pub use crate::constants::PERMISSION_STATE_FILE;
pub use crate::constants::RECOVERY_CHECKPOINT_FILE;
pub use crate::constants::SESSION_METADATA_SCHEMA_VERSION;
pub use crate::constants::TOOL_MEMORY_METADATA_SCHEMA_VERSION;
pub use crate::constants::TURN_DEFINITION_METADATA_SCHEMA_VERSION;
use serde_json::{Map, Value};
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::{ModelId, ProviderId, SessionId, UnixMillis};

use crate::durable::{parse_conversation_language, validate_model, validate_workspace_root};
use crate::layout::WorkspaceRoot;
use crate::stored_session::SessionFormatError;

/// A reader requirement established by typed tool-memory publication or decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolMemoryRequirement(());

/// A reader requirement established by logical result publication or decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadProjectionRequirement(ReadProjectionVersion);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ReadProjectionVersion {
    Read,
    Text,
    Images,
}

impl ReadProjectionRequirement {
    pub(crate) fn supports_text(self) -> bool {
        self.0 >= ReadProjectionVersion::Text
    }

    pub(crate) fn supports_images(self) -> bool {
        self.0 == ReadProjectionVersion::Images
    }
}

/// The source that owns a conversation title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleOrigin {
    /// Derived from the first useful user turn.
    Derived,
    /// Supplied by title generation.
    Generated,
    /// Chosen explicitly by the user.
    User,
}

impl TitleOrigin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Derived => "derived",
            Self::Generated => "generated",
            Self::User => "user",
        }
    }
}

/// Who a session is and what it is set to, without the conversation itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMetadata {
    /// The schema this record was written under.
    pub schema_version: u8,
    /// The exact logical result reader selected independently of the schema number.
    pub read_projection: Option<ReadProjectionRequirement>,
    /// The typed tool-memory reader selected independently of the schema number.
    pub tool_memory: Option<ToolMemoryRequirement>,
    /// The session's name.
    pub id: SessionId,
    /// Where the session was first opened from.
    pub origin_workspace_root: WorkspaceRoot,
    /// Where the session belongs now.
    pub workspace_root: WorkspaceRoot,
    /// When the session was created.
    pub created_at_ms: i64,
    /// When the session was last written.
    pub updated_at_ms: i64,
    /// The language turns are sent in.
    pub conversation_language: ConversationLanguage,
    /// Which backend serves the model.
    pub provider: ProviderId,
    /// Whether `provider` was chosen for this session.
    ///
    /// Metadata written before sessions recorded a provider always names the
    /// gateway, whatever the session ran on, so the name alone says nothing.
    pub provider_recorded: bool,
    /// The model turns go to.
    pub model: ModelId,
    /// How hard the model is asked to think.
    pub effort: ReasoningEffort,
    /// Whether the fast route was asked for.
    pub fast_mode: bool,
    /// Durable premium latency choice.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// What the session is called in a list, when somebody set one.
    pub title: Option<String>,
    /// The source that owns the title, when known.
    pub title_origin: Option<TitleOrigin>,
    /// Whether this session is a subagent's branch rather than a top-level run.
    pub subagent_child: bool,
}

impl SessionMetadata {
    /// Metadata for a new session with default settings.
    #[must_use]
    pub fn new(
        id: SessionId,
        origin_workspace_root: WorkspaceRoot,
        workspace_root: WorkspaceRoot,
        created_at_ms: UnixMillis,
        model: ModelId,
    ) -> Self {
        let millis = created_at_ms.as_millis();
        Self {
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            schema_version: SESSION_METADATA_SCHEMA_VERSION,
            read_projection: None,
            tool_memory: None,
            id,
            origin_workspace_root,
            workspace_root,
            created_at_ms: millis,
            updated_at_ms: millis,
            conversation_language: ConversationLanguage::default(),
            provider: ProviderId::Gateway,
            provider_recorded: false,
            model,
            effort: ReasoningEffort::default(),
            fast_mode: false,
            title: None,
            title_origin: None,
            subagent_child: false,
        }
    }

    /// Whether the session's results are read through the logical result reader.
    ///
    /// The marker, not the schema number, says so: later schemas need not carry it.
    pub(crate) const fn needs_logical_reader(&self) -> bool {
        self.read_projection.is_some()
    }

    pub(crate) fn require_read_projection(&mut self) {
        self.schema_version = self.schema_version.max(crate::logical_read::METADATA_SCHEMA);
        self.read_projection
            .get_or_insert(ReadProjectionRequirement(ReadProjectionVersion::Read));
    }

    pub(crate) fn require_text_projection(&mut self) {
        self.require_read_projection();
        if self.read_projection.is_some_and(|reader| !reader.supports_text()) {
            self.read_projection = Some(ReadProjectionRequirement(ReadProjectionVersion::Text));
        }
    }

    pub(crate) fn require_image_projection(&mut self) {
        self.require_tool_memory();
        self.read_projection = Some(ReadProjectionRequirement(ReadProjectionVersion::Images));
    }

    pub(crate) fn require_tool_memory(&mut self) {
        self.require_schema(TOOL_MEMORY_METADATA_SCHEMA_VERSION);
    }

    /// Raises the reader requirement to at least `schema`, with every marker that schema implies.
    ///
    /// Metadata versions are one line: a schema from tool memory on always carries its marker.
    pub(crate) fn require_schema(&mut self, schema: u8) {
        self.schema_version = self.schema_version.max(schema);
        if self.schema_version >= TOOL_MEMORY_METADATA_SCHEMA_VERSION {
            self.tool_memory = Some(ToolMemoryRequirement(()));
        }
    }
}

/// Why metadata could not be written or read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionMetadataError {
    /// The record is larger than metadata may hold.
    #[error("the metadata record is larger than metadata may hold")]
    TooLarge,
    /// The bytes are not metadata this runtime reads.
    #[error("the bytes are not session metadata this trogonai reads")]
    Invalid,
    /// The record was written under a schema this runtime does not read.
    #[error("the metadata was written under a schema this trogonai does not read")]
    UnsupportedSchema,
}

/// Writes metadata down as the bytes beside a log.
///
/// # Errors
///
/// Returns [`SessionMetadataError::Invalid`] when the metadata contradicts the
/// rules in [`validate_session_metadata`], and [`SessionMetadataError::TooLarge`]
/// when the encoded record exceeds [`MAX_SESSION_METADATA_BYTES`].
pub fn encode_session_metadata(metadata: &SessionMetadata) -> Result<String, SessionMetadataError> {
    validate_session_metadata(metadata)?;
    let encoded = serde_json::to_string(&session_metadata_json(metadata)).map_err(|_| SessionMetadataError::Invalid)?;
    if encoded.is_empty() || encoded.len() > MAX_SESSION_METADATA_BYTES {
        return Err(SessionMetadataError::TooLarge);
    }
    Ok(encoded)
}

/// Reads metadata back from the bytes beside a log.
///
/// # Errors
///
/// Returns [`SessionMetadataError::TooLarge`] when `bytes` exceeds
/// [`MAX_SESSION_METADATA_BYTES`], and [`SessionMetadataError::Invalid`] or
/// [`SessionMetadataError::UnsupportedSchema`] when the record is not one this
/// The runtime wrote.
pub fn decode_session_metadata(bytes: &str) -> Result<SessionMetadata, SessionMetadataError> {
    if bytes.is_empty() || bytes.len() > MAX_SESSION_METADATA_BYTES {
        return Err(SessionMetadataError::TooLarge);
    }
    let value = crate::canonical_checkpoint::strict_json(bytes).map_err(|_| SessionMetadataError::Invalid)?;
    let metadata = parse_session_metadata(&value).map_err(map_format_error)?;
    validate_session_metadata(&metadata)?;
    Ok(metadata)
}

fn supported_schema_version(version: u8) -> bool {
    version == SESSION_METADATA_SCHEMA_VERSION
        || version == CAPTURED_REVIEW_METADATA_SCHEMA_VERSION
        || version == CAPTURED_REVIEW_METADATA_SCHEMA_VERSION + 1
        || version == COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION
        || version == CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION
        || version == crate::logical_read::METADATA_SCHEMA
        || version == TOOL_MEMORY_METADATA_SCHEMA_VERSION
        || version == TURN_DEFINITION_METADATA_SCHEMA_VERSION
}

/// Checks metadata constraints before writing or after reading.
///
/// # Errors
///
/// Returns [`SessionMetadataError::UnsupportedSchema`] for an unknown format,
/// and [`SessionMetadataError::Invalid`] for an invalid metadata value.
pub fn validate_session_metadata(metadata: &SessionMetadata) -> Result<(), SessionMetadataError> {
    if !supported_schema_version(metadata.schema_version) {
        return Err(SessionMetadataError::UnsupportedSchema);
    }
    if (metadata.schema_version == crate::logical_read::METADATA_SCHEMA && metadata.read_projection.is_none())
        || (metadata.schema_version < crate::logical_read::METADATA_SCHEMA && metadata.read_projection.is_some())
        || ((metadata.schema_version >= TOOL_MEMORY_METADATA_SCHEMA_VERSION) != metadata.tool_memory.is_some())
        || (metadata
            .read_projection
            .is_some_and(ReadProjectionRequirement::supports_images)
            && metadata.tool_memory.is_none())
    {
        return Err(SessionMetadataError::UnsupportedSchema);
    }
    validate_workspace_root(metadata.origin_workspace_root.as_str()).map_err(|_| SessionMetadataError::Invalid)?;
    validate_workspace_root(metadata.workspace_root.as_str()).map_err(|_| SessionMetadataError::Invalid)?;
    if metadata.created_at_ms < 0 || metadata.updated_at_ms < metadata.created_at_ms {
        return Err(SessionMetadataError::Invalid);
    }
    parse_conversation_language(metadata.conversation_language.as_str()).map_err(|_| SessionMetadataError::Invalid)?;
    validate_model(metadata.model.as_str()).map_err(|_| SessionMetadataError::Invalid)?;
    if matches!(metadata.provider, ProviderId::Configured(ref identity) if !identity.is_bound()) {
        return Err(SessionMetadataError::Invalid);
    }
    if let Some(title) = metadata.title.as_deref()
        && (title.is_empty() || title.len() > MAX_SESSION_TITLE_BYTES || std::str::from_utf8(title.as_bytes()).is_err())
    {
        return Err(SessionMetadataError::Invalid);
    }
    if metadata.title.is_none() && metadata.title_origin.is_some() {
        return Err(SessionMetadataError::Invalid);
    }
    Ok(())
}

fn map_format_error(error: SessionFormatError) -> SessionMetadataError {
    match error {
        SessionFormatError::UnsupportedSchema { .. } => SessionMetadataError::UnsupportedSchema,
        _ => SessionMetadataError::Invalid,
    }
}

fn session_metadata_json(metadata: &SessionMetadata) -> Value {
    let mut record = Map::new();
    record.insert("schema_version".to_owned(), Value::from(metadata.schema_version));
    if metadata.tool_memory.is_some() {
        record.insert("tool_memory".to_owned(), Value::String("tool-memory-v1".to_owned()));
    }
    if let Some(requirement) = metadata.read_projection {
        record.insert(
            "read_projection".to_owned(),
            Value::String(
                if requirement.supports_images() {
                    "logical-read-v3"
                } else if requirement.supports_text() {
                    "logical-read-v2"
                } else {
                    "logical-read-v1"
                }
                .to_owned(),
            ),
        );
    }
    record.insert("id".to_owned(), Value::String(metadata.id.as_str().to_owned()));
    record.insert(
        "origin_workspace_root".to_owned(),
        Value::String(metadata.origin_workspace_root.as_str().to_owned()),
    );
    record.insert(
        "workspace_root".to_owned(),
        Value::String(metadata.workspace_root.as_str().to_owned()),
    );
    record.insert("created_at_ms".to_owned(), Value::from(metadata.created_at_ms));
    record.insert("updated_at_ms".to_owned(), Value::from(metadata.updated_at_ms));
    record.insert(
        "conversation_language".to_owned(),
        Value::String(metadata.conversation_language.as_str().to_owned()),
    );
    record.insert(
        "provider".to_owned(),
        serde_json::to_value(metadata.provider).expect("validated provider has a durable identity"),
    );
    record.insert("model".to_owned(), Value::String(metadata.model.as_str().to_owned()));
    record.insert("effort".to_owned(), Value::String(metadata.effort.label().to_owned()));
    record.insert("fast_mode".to_owned(), Value::Bool(metadata.fast_mode));
    if metadata.provider_recorded {
        record.insert("provider_recorded".to_owned(), Value::Bool(true));
    }
    if metadata.service_tier.enabled() {
        record.insert("ultrafast_mode".to_owned(), Value::Bool(true));
    }
    if let Some(title) = metadata.title.as_deref() {
        record.insert("title".to_owned(), Value::String(title.to_owned()));
    }
    if let Some(origin) = metadata.title_origin {
        record.insert("title_origin".to_owned(), Value::String(origin.as_str().to_owned()));
    }
    if metadata.subagent_child {
        record.insert("subagent_child".to_owned(), Value::Bool(true));
    }
    Value::Object(record)
}

fn parse_session_metadata(value: &Value) -> Result<SessionMetadata, SessionFormatError> {
    let object = value.as_object().ok_or(SessionFormatError::Malformed)?;
    let schema_version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or(SessionFormatError::Malformed)?;
    if !supported_schema_version(schema_version) {
        return Err(SessionFormatError::UnsupportedSchema {
            version: i64::from(schema_version),
        });
    }
    let read_projection = match (schema_version, object.get("read_projection")) {
        (
            TOOL_MEMORY_METADATA_SCHEMA_VERSION..=TURN_DEFINITION_METADATA_SCHEMA_VERSION,
            Some(Value::String(requirement)),
        ) if requirement == "logical-read-v3" => Some(ReadProjectionRequirement(ReadProjectionVersion::Images)),
        (
            crate::logical_read::METADATA_SCHEMA..=TURN_DEFINITION_METADATA_SCHEMA_VERSION,
            Some(Value::String(requirement)),
        ) if requirement == "logical-read-v1" => Some(ReadProjectionRequirement(ReadProjectionVersion::Read)),
        (
            crate::logical_read::METADATA_SCHEMA..=TURN_DEFINITION_METADATA_SCHEMA_VERSION,
            Some(Value::String(requirement)),
        ) if requirement == "logical-read-v2" => Some(ReadProjectionRequirement(ReadProjectionVersion::Text)),
        (crate::logical_read::METADATA_SCHEMA, _)
        | (TOOL_MEMORY_METADATA_SCHEMA_VERSION..=TURN_DEFINITION_METADATA_SCHEMA_VERSION, Some(_)) => {
            return Err(SessionFormatError::UnsupportedSchema {
                version: i64::from(schema_version),
            });
        }
        (_, None) => None,
        (_, Some(_)) => return Err(SessionFormatError::Malformed),
    };
    let tool_memory = match (schema_version, object.get("tool_memory")) {
        (
            TOOL_MEMORY_METADATA_SCHEMA_VERSION..=TURN_DEFINITION_METADATA_SCHEMA_VERSION,
            Some(Value::String(requirement)),
        ) if requirement == "tool-memory-v1" => Some(ToolMemoryRequirement(())),
        (TOOL_MEMORY_METADATA_SCHEMA_VERSION..=TURN_DEFINITION_METADATA_SCHEMA_VERSION, _) => {
            return Err(SessionFormatError::UnsupportedSchema {
                version: i64::from(schema_version),
            });
        }
        (_, None) => None,
        (_, Some(_)) => return Err(SessionFormatError::Malformed),
    };
    let id = SessionId::new(require_str(object, "id")?).map_err(|_| SessionFormatError::Malformed)?;
    let origin_workspace_root = workspace_root(object, "origin_workspace_root")?;
    let workspace_root = workspace_root(object, "workspace_root")?;
    let created_at_ms = object
        .get("created_at_ms")
        .and_then(Value::as_i64)
        .ok_or(SessionFormatError::Malformed)?;
    let updated_at_ms = object
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .ok_or(SessionFormatError::Malformed)?;
    let conversation_language = parse_conversation_language(require_str(object, "conversation_language")?)
        .map_err(|_| SessionFormatError::Malformed)?;
    let provider =
        trogonai_harness_types::provider::parse_saved(object.get("provider").ok_or(SessionFormatError::Malformed)?)
            .map_err(|_| SessionFormatError::Malformed)?;
    if matches!(provider, ProviderId::Configured(ref identity) if !identity.is_bound()) {
        return Err(SessionFormatError::Malformed);
    }
    let model = ModelId::new(require_str(object, "model")?).map_err(|_| SessionFormatError::Malformed)?;
    let effort = require_str(object, "effort")?
        .parse::<ReasoningEffort>()
        .map_err(|_| SessionFormatError::Malformed)?;
    let fast_mode = require_bool(object, "fast_mode")?;
    let title = match object.get("title") {
        Some(value) => Some(value.as_str().ok_or(SessionFormatError::Malformed)?.to_owned()),
        None => None,
    };
    let title_origin = match object.get("title_origin") {
        Some(Value::String(value)) => Some(match value.as_str() {
            "derived" => TitleOrigin::Derived,
            "generated" => TitleOrigin::Generated,
            "user" => TitleOrigin::User,
            _ => return Err(SessionFormatError::Malformed),
        }),
        Some(_) => return Err(SessionFormatError::Malformed),
        None => None,
    };
    let subagent_child = object.get("subagent_child").map(flag).transpose()?.unwrap_or(false);
    Ok(SessionMetadata {
        schema_version,
        read_projection,
        tool_memory,
        id,
        origin_workspace_root,
        workspace_root,
        created_at_ms,
        updated_at_ms,
        conversation_language,
        provider,
        provider_recorded: match object.get("provider_recorded") {
            Some(value) => value.as_bool().ok_or(SessionFormatError::Malformed)?,
            None => false,
        },
        model,
        effort,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(
            match object.get("ultrafast_mode") {
                Some(value) => value.as_bool().ok_or(SessionFormatError::Malformed)?,
                None => false,
            },
        ),
        fast_mode,
        title,
        title_origin,
        subagent_child,
    })
}

fn workspace_root(object: &Map<String, Value>, key: &str) -> Result<WorkspaceRoot, SessionFormatError> {
    let raw = require_str(object, key)?;
    validate_workspace_root(raw)?;
    WorkspaceRoot::new(raw).ok_or(SessionFormatError::Malformed)
}

fn require_str<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, SessionFormatError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SessionFormatError::Malformed)
}

fn flag(value: &Value) -> Result<bool, SessionFormatError> {
    value.as_bool().ok_or(SessionFormatError::Malformed)
}

fn require_bool(object: &Map<String, Value>, key: &str) -> Result<bool, SessionFormatError> {
    flag(object.get(key).ok_or(SessionFormatError::Malformed)?)
}

#[cfg(test)]
#[path = "session_metadata_tests.rs"]
mod tests;
