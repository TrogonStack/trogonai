//! What is written beside a conversation log, and how a legacy snapshot becomes one.

use crate::constants::CONVERSATION_STORAGE_TRACE_SCOPE as TRACE_SCOPE;
use crate::constants::MIGRATION_METADATA_BACKUP;
use crate::constants::UNAVAILABLE_RESULT;
use std::num::NonZeroU64;
use std::sync::Arc;
use trogonai_harness_types::ContentHasher;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_host::private_state::{DurableError, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{Entropy, HostFailureError, PrivateDirHandle};
use trogonai_harness_permissions::session_state::migrate_v1_to_v2;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::memory::ImageUnavailableCause;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelRecoveryCause, ProviderId};

use crate::authority::{event_file_stat, open_session_file, read_optional_session_file};
use crate::child_store::{ChildStoreError, ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use crate::conversation_recovery::ConversationRecoveryBoundary;
use crate::conversation_replay::ConversationReplayWindow;
use crate::conversation_replay::load_conversation_archive_from_text;
use crate::conversation_writer::{ConversationWriter, ConversationWriterError};
use crate::display_metadata::DisplayMetadata;
use crate::durable_state::{DurableSessionState, RecoveryCheckpoint};
use crate::durable_state_codec::{decode_permission_state, encode_permission_state, encode_recovery_checkpoint};
use crate::event_log::EventIdentifier;
use crate::execution_externalization::{
    ExternalizationError, discard_empty_legacy_file_evidence, externalize_conversation_results,
    load_externalized_tool_images, project_conversation_snapshot_locators, spill_recovery_checkpoint_outputs,
};
use crate::history_page::latest_checkpoint_history_index;
use crate::layout;
use crate::log::{
    MarkerError, SessionOpenError, WritableSessionDir, create_managed_file, entry_exists, managed_leaf,
    open_managed_file, sync_dir,
};
use crate::log_frames::FrameUse;
use crate::log_markers::{EVENTS_FILE, MANIFEST_FILE, OpenMode};
use crate::migration::{SchemaV3Import, SourceLength};
use crate::replay::CommitPosition;
use crate::session_metadata::{
    CONVERSATION_MIGRATION_BACKUP_FILE, CONVERSATION_MIGRATION_TEMP_FILE, MAX_PERMISSION_STATE_BYTES,
    MAX_RECOVERY_CHECKPOINT_BYTES, MAX_SESSION_METADATA_BYTES, PERMISSION_STATE_FILE, RECOVERY_CHECKPOINT_FILE,
    SessionMetadata, SessionMetadataError, decode_session_metadata, encode_session_metadata,
};
use trogonai_harness_types::execution::ExecutionMemory;

/// Why a conversation directory could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationStorageError {
    /// The metadata does not describe the session being opened.
    #[error("the metadata does not describe this session")]
    InvalidMetadata,
    /// A control file beside the log was written for a later state of the log
    /// than the one on disk, so the log was replaced by an older or foreign one.
    ///
    /// Resume refuses rather than ignoring the file: it may hold the open turn
    /// of the log it was written for, and dropping it would lose that work or
    /// run its tools a second time.
    #[error(
        "{file} was written for a newer log than this session's events.jsonl; the log was restored from an older copy or replaced, so the session was not opened"
    )]
    ControlRecordAheadOfLog {
        /// The control file that is ahead of the log.
        file: &'static str,
    },
    /// A legacy snapshot envelope requires a schema this reader does not support.
    #[error("the legacy snapshot requires unsupported schema {version}")]
    UnsupportedLegacySchema {
        /// The exact version claimed by the snapshot.
        version: i64,
    },
    /// The host could not read the current manifest.
    #[error("the current session manifest could not be read: {0}")]
    ManifestRead(#[source] HostFailureError),
    /// The manifest exceeds the caller's source-length allowance.
    #[error("the session manifest exceeds the allowed source length")]
    ManifestTooLarge,
    /// Materializing this record exceeds the raw embedding byte boundary.
    #[error("the raw session state exceeds its byte boundary")]
    RawStateTooLarge,
    /// The import left the directory in a state that cannot be resumed.
    #[error("the session migration is incomplete")]
    MigrationIncomplete,
    /// A frame is not one this runtime reads.
    #[error(transparent)]
    Writer(#[from] ConversationWriterError),
    /// A sidecar could not be written or read.
    #[error(transparent)]
    Metadata(#[from] SessionMetadataError),
    /// The host refused a write.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The directory could not be opened.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// Tool results could not be filed beside the log.
    #[error(transparent)]
    Externalize(#[from] crate::execution_externalization::ExternalizationError),
    /// A marker beside the log could not be read.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// The conversation log could not be replayed for admission.
    #[error("the conversation history is unavailable")]
    HistoryUnavailable,
}

/// Whether import evidence requires recovery under the session writer lock.
pub async fn legacy_import_recovery_needed(store: &PrivateStore) -> Result<bool, ConversationStorageError> {
    Ok(crate::conversation_import::needed(store).await?
        || entry_exists(store.handle().as_ref(), CONVERSATION_MIGRATION_BACKUP_FILE).await?)
}

enum ManifestAdmission {
    Absent,
    Older(String),
    Conversation(String),
}

pub(crate) struct AdmittedMetadata {
    manifest: ManifestAdmission,
    pub(crate) length: SourceLength,
    source: Option<(
        Box<dyn trogonai_harness_host::PrivateFileHandle>,
        trogonai_harness_host::Stat,
    )>,
}

impl AdmittedMetadata {
    pub(crate) fn from_snapshot(
        text: String,
        file: Box<dyn trogonai_harness_host::PrivateFileHandle>,
        stat: trogonai_harness_host::Stat,
        length: SourceLength,
    ) -> Result<Self, ConversationStorageError> {
        if stat.inode == 0 || stat.device == 0 {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        let manifest = if is_conversation_metadata(&text)? {
            if text.len() > MAX_SESSION_METADATA_BYTES {
                return Err(SessionMetadataError::TooLarge.into());
            }
            decode_conversation_metadata(&text)?;
            ManifestAdmission::Conversation(text)
        } else {
            ManifestAdmission::Older(text)
        };
        Ok(Self {
            manifest,
            length,
            source: Some((file, stat)),
        })
    }

    pub(crate) fn text(&self) -> Option<&str> {
        match &self.manifest {
            ManifestAdmission::Absent => None,
            ManifestAdmission::Older(text) | ManifestAdmission::Conversation(text) => Some(text),
        }
    }

    pub(crate) async fn verify(&self, store: &PrivateStore) -> Result<(), ConversationStorageError> {
        let named = open_session_file(store.handle().as_ref(), MANIFEST_FILE, OpenMode::ReadOnly)
            .await
            .map_err(manifest_open_error)?;
        let (Some((held, observed)), Some(named), Some(text)) = (&self.source, named, self.text()) else {
            if self.source.is_none()
                && self.text().is_none()
                && !entry_exists(store.handle().as_ref(), MANIFEST_FILE).await?
            {
                return Ok(());
            }
            return Err(ConversationStorageError::MigrationIncomplete);
        };
        for file in [held.as_ref(), named.as_ref()] {
            if file.stat().await.map_err(ConversationStorageError::ManifestRead)? != *observed {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
            let mut offset = 0;
            while offset < text.len() {
                let end = (offset + 64 * 1024).min(text.len());
                let bytes = file
                    .read_range(offset as u64, end - offset)
                    .await
                    .map_err(ConversationStorageError::ManifestRead)?;
                if bytes != text.as_bytes()[offset..end] {
                    return Err(ConversationStorageError::MigrationIncomplete);
                }
                offset = end;
            }
            if file.stat().await.map_err(ConversationStorageError::ManifestRead)? != *observed {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
        }
        if store
            .handle()
            .stat_child(&managed_leaf(MANIFEST_FILE).map_err(|_| ConversationStorageError::InvalidMetadata)?)
            .await
            .map_err(ConversationStorageError::ManifestRead)?
            != Some(*observed)
        {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        Ok(())
    }
}

pub(super) async fn admit_metadata(
    store: &PrivateStore,
    length: SourceLength,
) -> Result<AdmittedMetadata, ConversationStorageError> {
    let Some(file) = open_session_file(store.handle().as_ref(), MANIFEST_FILE, OpenMode::ReadOnly)
        .await
        .map_err(manifest_open_error)?
    else {
        return Ok(AdmittedMetadata {
            manifest: ManifestAdmission::Absent,
            length,
            source: None,
        });
    };
    let stat = file.stat().await.map_err(ConversationStorageError::ManifestRead)?;
    if length == SourceLength::OpenedOnItsOwn && stat.size > crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES {
        return Err(ConversationStorageError::ManifestTooLarge);
    }
    let limit = usize::try_from(stat.size).map_err(|_| ConversationStorageError::ManifestTooLarge)?;
    let bytes = file
        .read_all(limit)
        .await
        .map_err(ConversationStorageError::ManifestRead)?;
    let text = String::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let admitted = AdmittedMetadata::from_snapshot(text, file, stat, length)?;
    admitted.verify(store).await?;
    Ok(admitted)
}

#[derive(Serialize)]
struct RecoveryControl {
    conversation_seq: u64,
    checkpoint: (),
}

fn manifest_open_error(error: crate::authority::AuthorityError) -> ConversationStorageError {
    match error {
        crate::authority::AuthorityError::Host(error) => ConversationStorageError::ManifestRead(error),
        _ => ConversationStorageError::InvalidMetadata,
    }
}

async fn read_manifest_admission(
    store: &PrivateStore,
    length: SourceLength,
) -> Result<ManifestAdmission, ConversationStorageError> {
    read_named_manifest_admission(store, MANIFEST_FILE, length).await
}

async fn read_named_manifest_admission(
    store: &PrivateStore,
    name: &str,
    length: SourceLength,
) -> Result<ManifestAdmission, ConversationStorageError> {
    let Some(file) = open_session_file(store.handle().as_ref(), name, OpenMode::ReadOnly)
        .await
        .map_err(manifest_open_error)?
    else {
        return Ok(ManifestAdmission::Absent);
    };
    let size = file.stat().await.map_err(ConversationStorageError::ManifestRead)?.size;
    if length == SourceLength::OpenedOnItsOwn && size > crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES {
        return Err(ConversationStorageError::ManifestTooLarge);
    }
    let limit = usize::try_from(size).map_err(|_| ConversationStorageError::ManifestTooLarge)?;
    let bytes = file
        .read_all(limit)
        .await
        .map_err(ConversationStorageError::ManifestRead)?;
    let text = String::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if !is_conversation_metadata(&text)? {
        return Ok(ManifestAdmission::Older(text));
    }
    if text.len() > MAX_SESSION_METADATA_BYTES {
        return Err(SessionMetadataError::TooLarge.into());
    }
    Ok(ManifestAdmission::Conversation(text))
}

/// Which reader a session directory needs, as its manifest says.
///
/// Doctor, resume-view admission and resume all ask this one question, so they
/// cannot come to different answers about the same directory.
#[derive(Debug)]
pub enum SessionFormat {
    /// The manifest is conversation metadata: the log is the session.
    Conversation,
    /// No manifest, or one an older runtime wrote: the authority marker and
    /// the older readers decide the rest.
    Legacy,
    /// There is a manifest, and it reads as neither.
    Unreadable(ConversationStorageError),
}

/// Decides which reader a session directory needs.
///
/// The answer does not depend on how large a read the caller allows. A
/// manifest past [`crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES`] cannot be
/// conversation metadata, which is capped far below that, so it is left
/// unread and handed to the older readers, which apply the caller's own size
/// policy to it.
pub async fn session_format(store: &PrivateStore) -> SessionFormat {
    match admit_session_format(store).await {
        AdmittedFormat::Conversation(_) => SessionFormat::Conversation,
        AdmittedFormat::Legacy => SessionFormat::Legacy,
        AdmittedFormat::Unreadable(error) => SessionFormat::Unreadable(error),
    }
}

/// [`SessionFormat`], keeping the manifest text that settled it.
///
/// `doctor` goes on to read the conversation, which needs that same text, so
/// it takes it from here instead of reading `session.json` a second time.
pub(crate) enum AdmittedFormat {
    Conversation(String),
    Legacy,
    Unreadable(ConversationStorageError),
}

pub(crate) async fn admit_session_format(store: &PrivateStore) -> AdmittedFormat {
    match read_manifest_admission(store, SourceLength::OpenedOnItsOwn).await {
        Ok(ManifestAdmission::Conversation(text)) => AdmittedFormat::Conversation(text),
        Ok(ManifestAdmission::Absent | ManifestAdmission::Older(_))
        | Err(ConversationStorageError::ManifestTooLarge) => AdmittedFormat::Legacy,
        Err(error) => AdmittedFormat::Unreadable(error),
    }
}

/// Whether the manifest requires the conversation reader.
///
/// Absence and supported older formats return false. Unreadable or ambiguous
/// manifests return an error before any older authority may be selected.
pub async fn has_conversation_metadata(store: &PrivateStore) -> Result<bool, ConversationStorageError> {
    match session_format(store).await {
        SessionFormat::Conversation => Ok(true),
        SessionFormat::Legacy => Ok(false),
        SessionFormat::Unreadable(error) => Err(error),
    }
}

fn is_conversation_metadata(bytes: &str) -> Result<bool, ConversationStorageError> {
    let value = crate::canonical_checkpoint::strict_json(bytes).map_err(|_| SessionMetadataError::Invalid)?;
    let version = value
        .as_object()
        .and_then(|object| object.get("schema_version"))
        .ok_or(SessionMetadataError::Invalid)?;
    Ok(!matches!(version.as_u64(), Some(1..=3)))
}

/// Repairs the two interrupted publication states the legacy importer can leave.
pub async fn recover_interrupted_legacy_import(writable: &WritableSessionDir) -> Result<(), ConversationStorageError> {
    recover_interrupted_legacy_import_with_source_length(writable, SourceLength::OpenedOnItsOwn)
        .await
        .map(drop)
}

/// Repairs an interrupted import, and says whether there was one to repair.
pub(crate) async fn recover_interrupted_legacy_import_with_source_length(
    writable: &WritableSessionDir,
    length: SourceLength,
) -> Result<bool, ConversationStorageError> {
    if crate::conversation_import::recover(writable, length).await? {
        return Ok(true);
    }
    if !legacy_import_recovery_needed(writable.store()).await? {
        return Ok(false);
    }
    let store = writable.store();
    let dir = store.handle().as_ref();
    if read_conversation_metadata_with_source_length(store, length)
        .await?
        .is_some_and(|metadata| {
            metadata.schema_version >= crate::session_metadata::CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION
        })
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let current_metadata = matches!(
        read_manifest_admission(store, length).await?,
        ManifestAdmission::Conversation(_)
    );
    let current_events = entry_exists(dir, EVENTS_FILE).await?;
    if current_metadata {
        read_conversation_metadata_with_source_length(store, length)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        if !current_events {
            let previous = match read_named_manifest_admission(store, MIGRATION_METADATA_BACKUP, length).await? {
                ManifestAdmission::Absent => {
                    return Err(ConversationStorageError::MigrationIncomplete);
                }
                ManifestAdmission::Older(text) => text.into_bytes(),
                ManifestAdmission::Conversation(text) => {
                    decode_conversation_metadata(&text)?;
                    text.into_bytes()
                }
            };
            store
                .replace(
                    &managed_leaf(MANIFEST_FILE).map_err(|_| ConversationStorageError::InvalidMetadata)?,
                    &previous,
                )
                .await?;
            rename_migration_file(dir, CONVERSATION_MIGRATION_BACKUP_FILE, EVENTS_FILE).await?;
            delete_conversation_migration_file(dir, CONVERSATION_MIGRATION_TEMP_FILE).await?;
            delete_conversation_migration_file(dir, MIGRATION_METADATA_BACKUP).await?;
            sync_dir(dir).await?;
            return Ok(true);
        }
        journal_publication(store).await?;
        delete_conversation_migration_file(dir, MIGRATION_METADATA_BACKUP).await?;
        delete_conversation_migration_file(dir, CONVERSATION_MIGRATION_BACKUP_FILE).await?;
        delete_conversation_migration_file(dir, CONVERSATION_MIGRATION_TEMP_FILE).await?;
        sync_dir(dir).await?;
        return Ok(true);
    }
    if current_events {
        delete_conversation_migration_file(dir, EVENTS_FILE).await?;
    }
    rename_migration_file(dir, CONVERSATION_MIGRATION_BACKUP_FILE, EVENTS_FILE).await?;
    delete_conversation_migration_file(dir, CONVERSATION_MIGRATION_TEMP_FILE).await?;
    sync_dir(dir).await?;
    Ok(true)
}

/// Metadata for a session with its supplied history-derived title.
pub fn metadata_from_state(state: &DurableSessionState, title: Option<String>) -> SessionMetadata {
    let title_origin = title.as_ref().map(|_| crate::session_metadata::TitleOrigin::Derived);
    metadata_from_state_with_title_origin(state, title, title_origin)
}

fn metadata_from_state_with_title_origin(
    state: &DurableSessionState,
    title: Option<String>,
    title_origin: Option<crate::session_metadata::TitleOrigin>,
) -> SessionMetadata {
    let requirement = crate::format_requirement::FormatRequirement::state(state);
    let mut metadata = SessionMetadata {
        service_tier: state.preferences.service_tier,
        read_projection: None,
        tool_memory: None,
        schema_version: requirement
            .metadata_schema()
            .max(if compatibility_totals_required(state) {
                crate::session_metadata::COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION
            } else {
                crate::session_metadata::SESSION_METADATA_SCHEMA_VERSION
            }),
        id: state.id.clone(),
        origin_workspace_root: state.origin_workspace_root.clone(),
        workspace_root: state.workspace_root.clone(),
        created_at_ms: state.created_at.as_millis(),
        updated_at_ms: state.updated_at.as_millis(),
        conversation_language: state.conversation_language.clone(),
        provider: state
            .preferences
            .provider
            .as_deref()
            .copied()
            .unwrap_or(ProviderId::Gateway),
        provider_recorded: state.preferences.provider.is_some(),
        model: state.preferences.model.clone(),
        effort: state.preferences.effort.clone(),
        fast_mode: state.preferences.fast_mode,
        title,
        title_origin,
        subagent_child: state.subagent_child,
    };
    metadata.require_schema(requirement.metadata_schema());
    metadata
}

/// Writes metadata beside the log, keeping any title already stored.
pub async fn write_conversation_metadata(
    store: &PrivateStore,
    state: &DurableSessionState,
) -> Result<(), ConversationStorageError> {
    write_conversation_metadata_for_import(store, state, None).await
}

async fn write_conversation_metadata_for_import(
    store: &PrivateStore,
    state: &DurableSessionState,
    import: Option<&mut crate::conversation_import::ImportIntent>,
) -> Result<(), ConversationStorageError> {
    let existing = read_existing_metadata(store).await?;
    let (title, origin, minimum_schema, read_projection, tool_memory) = match existing {
        Some(metadata) => (
            metadata.title,
            metadata.title_origin,
            metadata.schema_version,
            metadata.read_projection,
            metadata.tool_memory,
        ),
        None => (
            None,
            None,
            crate::session_metadata::SESSION_METADATA_SCHEMA_VERSION,
            None,
            None,
        ),
    };
    let mut metadata = metadata_from_state_with_title_origin(state, title, origin);
    metadata.schema_version = metadata.schema_version.max(minimum_schema);
    metadata.read_projection = read_projection;
    metadata.tool_memory = metadata.tool_memory.or(tool_memory);
    let bytes = encode_session_metadata(&metadata)?;
    let bytes = tag_component_control(store, &bytes).await?;
    publish_import_control(
        store,
        crate::conversation_import::Control::Metadata,
        Some(bytes.as_bytes()),
        MetadataPublication::Live,
        import,
    )
    .await?;
    Ok(())
}

pub(crate) async fn read_existing_title(
    store: &PrivateStore,
) -> Result<(Option<String>, Option<crate::session_metadata::TitleOrigin>), ConversationStorageError> {
    Ok(read_existing_metadata(store)
        .await?
        .map(|metadata| (metadata.title, metadata.title_origin))
        .unwrap_or((None, None)))
}

async fn read_existing_metadata(store: &PrivateStore) -> Result<Option<SessionMetadata>, ConversationStorageError> {
    let dir = store.handle().as_ref();
    let Some(bytes) = read_optional_session_file(dir, MANIFEST_FILE, MAX_SESSION_METADATA_BYTES)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?
    else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let metadata = decode_session_metadata(&text)?;
    if is_conversation_metadata(&text)? {
        let (_, publication) = journal_publication(store).await?;
        if let Some(publication) = publication {
            let value: Value = serde_json::from_str(&text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
            if value.get("component_generation").and_then(Value::as_str)
                != Some(publication_generation(&publication).as_str())
            {
                let encoded = publication
                    .get("state")
                    .and_then(Value::as_str)
                    .ok_or(ConversationStorageError::InvalidMetadata)?;
                let state =
                    crate::durable_state_codec::decode_state(encoded, crate::durable_state::DecodeLimits::default())
                        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
                let mut current = metadata_from_state_with_title_origin(&state, metadata.title, metadata.title_origin);
                current.schema_version = current.schema_version.max(metadata.schema_version);
                current.read_projection = metadata.read_projection;
                current.tool_memory = current.tool_memory.or(metadata.tool_memory);
                return Ok(Some(current));
            }
        }
    }
    Ok(Some(metadata))
}

/// Writes permission state and recovery beside a new conversation log.
pub async fn write_conversation_control_state(
    store: &PrivateStore,
    state: &DurableSessionState,
    conversation_seq: u64,
) -> Result<(), ConversationStorageError> {
    write_conversation_control_state_for_publication(store, state, conversation_seq, MetadataPublication::Live, None)
        .await
}

#[derive(Clone, Copy)]
enum MetadataPublication {
    Live,
    MigrationStaging,
}

async fn write_conversation_control_state_for_publication(
    store: &PrivateStore,
    state: &DurableSessionState,
    conversation_seq: u64,
    publication: MetadataPublication,
    mut import: Option<&mut crate::conversation_import::ImportIntent>,
) -> Result<(), ConversationStorageError> {
    let permission_bytes = encode_permission_state(&state.permission_state)?;
    let permission_bytes = if matches!(publication, MetadataPublication::Live) {
        tag_component_control(store, &permission_bytes).await?
    } else {
        permission_bytes
    };
    publish_import_control(
        store,
        crate::conversation_import::Control::Permissions,
        Some(permission_bytes.as_bytes()),
        publication,
        import.as_deref_mut(),
    )
    .await?;
    write_conversation_recovery_state_for_publication(
        store,
        state.recovery_checkpoint.as_ref(),
        conversation_seq,
        publication,
        import,
    )
    .await
}

/// Replaces `session.json` with `metadata`.
pub(crate) async fn replace_session_metadata(
    store: &PrivateStore,
    metadata: &SessionMetadata,
) -> Result<(), ConversationStorageError> {
    let bytes = encode_session_metadata(metadata)?;
    let bytes = tag_component_control(store, &bytes).await?;
    store
        .replace(
            &managed_leaf(MANIFEST_FILE).map_err(|_| ConversationStorageError::InvalidMetadata)?,
            bytes.as_bytes(),
        )
        .await?;
    Ok(())
}

/// Publishes the reader requirement before any extended execution authority.
pub(crate) async fn ensure_conversation_format_requirement(
    store: &PrivateStore,
    requirement: crate::format_requirement::FormatRequirement,
) -> Result<(), ConversationStorageError> {
    if requirement == crate::format_requirement::FormatRequirement::Base {
        return Ok(());
    }
    if requirement >= crate::format_requirement::FormatRequirement::ToolMemory {
        let mut metadata = read_conversation_metadata(store)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        if metadata.tool_memory.is_none() || metadata.schema_version < requirement.metadata_schema() {
            metadata.require_schema(requirement.metadata_schema());
            replace_session_metadata(store, &metadata).await?;
        }
        Ok(())
    } else {
        ensure_metadata_schema(store, requirement.metadata_schema()).await
    }
}

fn compatibility_totals_required(state: &DurableSessionState) -> bool {
    let reported = state.reply_usage.total();
    state.total_input_tokens != reported.input_tokens.unwrap_or(0)
        || state.total_output_tokens != reported.output_tokens.unwrap_or(0)
}

async fn ensure_metadata_schema(store: &PrivateStore, minimum_schema: u8) -> Result<(), ConversationStorageError> {
    let mut metadata = read_conversation_metadata(store)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    if metadata.schema_version < minimum_schema {
        metadata.schema_version = minimum_schema;
        replace_session_metadata(store, &metadata).await?;
    }
    Ok(())
}

async fn ensure_read_projection_requirement(
    store: &PrivateStore,
    text_projection: bool,
    image_projection: bool,
) -> Result<(), ConversationStorageError> {
    let mut metadata = read_conversation_metadata(store)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    if metadata.read_projection.is_none()
        || (image_projection && metadata.read_projection.is_some_and(|reader| !reader.supports_images()))
        || (text_projection && metadata.read_projection.is_some_and(|reader| !reader.supports_text()))
    {
        if image_projection {
            metadata.require_image_projection();
        } else if text_projection {
            metadata.require_text_projection();
        } else {
            metadata.require_read_projection();
        }
        replace_session_metadata(store, &metadata).await?;
    }
    Ok(())
}

/// Writes or clears the recovery checkpoint bound to a conversation sequence.
pub async fn write_conversation_recovery_state(
    store: &PrivateStore,
    recovery_checkpoint: Option<&RecoveryCheckpoint>,
    conversation_seq: u64,
) -> Result<(), ConversationStorageError> {
    write_conversation_recovery_state_for_publication(
        store,
        recovery_checkpoint,
        conversation_seq,
        MetadataPublication::Live,
        None,
    )
    .await
}

async fn write_conversation_recovery_state_for_publication(
    store: &PrivateStore,
    recovery_checkpoint: Option<&RecoveryCheckpoint>,
    conversation_seq: u64,
    publication: MetadataPublication,
    mut import: Option<&mut crate::conversation_import::ImportIntent>,
) -> Result<(), ConversationStorageError> {
    if let Some(checkpoint) = recovery_checkpoint {
        if matches!(publication, MetadataPublication::Live) {
            ensure_conversation_format_requirement(
                store,
                crate::format_requirement::FormatRequirement::checkpoint(checkpoint),
            )
            .await?;
        }
        let exact_images = read_conversation_metadata(store)
            .await?
            .is_some_and(|metadata| metadata.read_projection.is_some_and(|reader| reader.supports_images()));
        let projected = if exact_images {
            crate::logical_read::verify_checkpoint(store, checkpoint).await?;
            checkpoint.clone()
        } else {
            spill_recovery_checkpoint_outputs(store, checkpoint).await?
        };
        let checkpoint_bytes = match encode_recovery_checkpoint(&projected) {
            Ok(bytes) => bytes,
            Err(SessionMetadataError::TooLarge)
                if projected.disposition == crate::RecoveryCheckpointDisposition::HistoryOnly =>
            {
                return Err(SessionMetadataError::TooLarge.into());
            }
            Err(SessionMetadataError::TooLarge) => {
                trace_log!(
                    Tracer::disabled(),
                    TRACE_SCOPE,
                    "event=recovery_checkpoint_oversized cap_bytes={}; keeping previous durable checkpoint",
                    MAX_RECOVERY_CHECKPOINT_BYTES
                );
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        let bound = format!("{{\"conversation_seq\":{conversation_seq},\"checkpoint\":{checkpoint_bytes}}}\n");
        let bound = if matches!(publication, MetadataPublication::Live) {
            tag_recovery_control(store, &bound).await?
        } else {
            bound
        };
        publish_import_control(
            store,
            crate::conversation_import::Control::Recovery,
            Some(bound.as_bytes()),
            publication,
            import.as_deref_mut(),
        )
        .await?;
    } else if matches!(publication, MetadataPublication::Live)
        && recovery_generation(&journal_scan(store).await?.1).is_some()
    {
        let bound = tag_recovery_control(
            store,
            &crate::plain_json::plain_value(&RecoveryControl {
                conversation_seq,
                checkpoint: (),
            })
            .to_string(),
        )
        .await?;
        publish_import_control(
            store,
            crate::conversation_import::Control::Recovery,
            Some(bound.as_bytes()),
            publication,
            import.as_deref_mut(),
        )
        .await?;
    } else {
        publish_import_control(
            store,
            crate::conversation_import::Control::Recovery,
            None,
            publication,
            import,
        )
        .await?;
    }
    Ok(())
}

async fn publish_import_control(
    store: &PrivateStore,
    control: crate::conversation_import::Control,
    bytes: Option<&[u8]>,
    publication: MetadataPublication,
    import: Option<&mut crate::conversation_import::ImportIntent>,
) -> Result<(), ConversationStorageError> {
    if let Some(intent) = import {
        let stage = match publication {
            MetadataPublication::Live => crate::conversation_import::ControlStage::Live,
            MetadataPublication::MigrationStaging => crate::conversation_import::ControlStage::Staging,
        };
        return crate::conversation_import::write_control(store, intent, control, stage, bytes).await;
    }
    let name = match control {
        crate::conversation_import::Control::Metadata => MANIFEST_FILE,
        crate::conversation_import::Control::Permissions => PERMISSION_STATE_FILE,
        crate::conversation_import::Control::Recovery => RECOVERY_CHECKPOINT_FILE,
    };
    match bytes {
        Some(bytes) => {
            store
                .replace(
                    &managed_leaf(name).map_err(|_| ConversationStorageError::InvalidMetadata)?,
                    bytes,
                )
                .await?
        }
        None => {
            delete_conversation_migration_file(store.handle().as_ref(), name).await?;
            sync_dir(store.handle().as_ref()).await?;
        }
    }
    Ok(())
}

async fn load_conversation_permission_state(
    store: &PrivateStore,
) -> Result<trogonai_harness_permissions::session_state::SessionPermissions, ConversationStorageError> {
    let dir = store.handle().as_ref();
    let bytes = match read_optional_session_file(dir, PERMISSION_STATE_FILE, MAX_PERMISSION_STATE_BYTES + 128).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return Ok(trogonai_harness_permissions::session_state::SessionPermissions::new());
        }
        Err(_) => {
            return Ok(trogonai_harness_permissions::session_state::SessionPermissions::new());
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut value: Value = serde_json::from_str(&text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if let Some(object) = value.as_object_mut() {
        object.remove("component_generation");
    }
    decode_permission_state(&value.to_string()).map_err(Into::into)
}

pub(crate) async fn load_conversation_recovery_checkpoint(
    store: &PrivateStore,
    conversation_seq: u64,
) -> Result<Option<RecoveryCheckpoint>, ConversationStorageError> {
    let (_, scan) = journal_scan(store).await?;
    select_recovery_checkpoint(store, conversation_seq, &scan).await
}

/// The metadata and recovery checkpoint of a conversation session whose log
/// is at most `max_log_bytes`, without replaying its history.
///
/// `None` means the session is not in the conversation format. A log over the
/// bound is [`ConversationStorageError::RawStateTooLarge`], so a caller that only
/// glances at a session never reads an unbounded journal.
pub(crate) async fn observe_conversation_recovery(
    store: &PrivateStore,
    max_log_bytes: usize,
) -> Result<Option<(SessionMetadata, Option<RecoveryCheckpoint>)>, ConversationStorageError> {
    let Some(metadata) = read_conversation_metadata(store).await? else {
        return Ok(None);
    };
    let log = event_file_stat(store.handle().as_ref(), EVENTS_FILE)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if log.size > max_log_bytes as u64 {
        return Err(ConversationStorageError::RawStateTooLarge);
    }
    let (_, scan) = journal_scan(store).await?;
    let checkpoint = select_recovery_checkpoint(store, scan.last_seq, &scan).await?;
    Ok(Some((metadata, checkpoint)))
}

fn recovery_generation(scan: &crate::canonical_checkpoint::Scan) -> Option<String> {
    scan.canonical
        .as_ref()
        .map(|publication| format!("instance-{}", publication.instance))
        .or_else(|| scan.publication.as_ref().map(publication_generation))
}

async fn tag_recovery_control(store: &PrivateStore, text: &str) -> Result<String, ConversationStorageError> {
    let (_, scan) = journal_scan(store).await?;
    if let Some(publication) = &scan.canonical
        && read_publication_counter(store)
            .await?
            .is_none_or(|counter| counter < publication.instance)
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let Some(generation) = recovery_generation(&scan) else {
        return Ok(text.to_owned());
    };
    let mut value: Value = serde_json::from_str(text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    value["component_generation"] = generation.into();
    Ok(value.to_string())
}

async fn select_recovery_checkpoint(
    store: &PrivateStore,
    conversation_seq: u64,
    scan: &crate::canonical_checkpoint::Scan,
) -> Result<Option<RecoveryCheckpoint>, ConversationStorageError> {
    select_recovery_checkpoint_given(store, conversation_seq, scan, None).await
}

/// [`select_recovery_checkpoint`], taking `session.json` as `manifest` when
/// the caller has already read it rather than reading it again.
async fn select_recovery_checkpoint_given(
    store: &PrivateStore,
    conversation_seq: u64,
    scan: &crate::canonical_checkpoint::Scan,
    manifest: Option<&str>,
) -> Result<Option<RecoveryCheckpoint>, ConversationStorageError> {
    if scan.last_seq != conversation_seq {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    validate_publication_counter(store, scan).await?;
    let canonical = scan.canonical.as_ref();
    let bytes = read_optional_session_file(
        store.handle().as_ref(),
        RECOVERY_CHECKPOINT_FILE,
        MAX_RECOVERY_CHECKPOINT_BYTES + 256,
    )
    .await
    .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let parsed: Option<Value> = bytes
        .as_ref()
        .map(|bytes| {
            let text = std::str::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
            if let Some(canonical) = canonical {
                decode_recovery_control(canonical, RECOVERY_CHECKPOINT_FILE, bytes)
            } else {
                serde_json::from_str(text).map_err(|_| ConversationStorageError::InvalidMetadata)
            }
        })
        .transpose()?;
    if let Some(canonical) = canonical {
        let counter = read_publication_counter(store)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        if counter < canonical.instance {
            return Err(ConversationStorageError::InvalidMetadata);
        }
        for (name, cap) in [
            (MANIFEST_FILE, MAX_SESSION_METADATA_BYTES),
            (PERMISSION_STATE_FILE, MAX_PERMISSION_STATE_BYTES + 256),
        ] {
            let bytes = match manifest {
                Some(text) if name == MANIFEST_FILE => Some(std::borrow::Cow::Borrowed(text.as_bytes())),
                _ => read_optional_session_file(store.handle().as_ref(), name, cap)
                    .await
                    .map_err(|_| ConversationStorageError::InvalidMetadata)?
                    .map(std::borrow::Cow::Owned),
            };
            if let Some(bytes) = bytes {
                let value = decode_recovery_control(canonical, name, &bytes)?;
                if recovery_control_instance(canonical, name, &bytes, &value)?
                    .is_some_and(|instance| instance > canonical.instance)
                {
                    return Err(ConversationStorageError::ControlRecordAheadOfLog { file: name });
                }
            }
        }
        let mut current = false;
        let mut replaced = false;
        let mut bound_seq = None;
        let mut checkpoint = None;
        if let Some(parsed) = &parsed {
            if canonical.predecessor.as_ref().is_some_and(|old| {
                bytes
                    .as_ref()
                    .is_some_and(|bytes| old.matches(RECOVERY_CHECKPOINT_FILE, bytes, parsed))
            }) {
                return Ok(
                    if canonical.seq == conversation_seq && canonical.end_bytes == scan.bytes {
                        canonical.checkpoint.clone()
                    } else {
                        None
                    },
                );
            }
            let object = parsed.as_object().ok_or(ConversationStorageError::InvalidMetadata)?;
            if object
                .keys()
                .any(|key| !["conversation_seq", "checkpoint", "component_generation"].contains(&key.as_str()))
            {
                return Err(ConversationStorageError::InvalidMetadata);
            }
            bound_seq = Some(
                parsed
                    .get("conversation_seq")
                    .and_then(Value::as_u64)
                    .ok_or(ConversationStorageError::InvalidMetadata)?,
            );
            let value = parsed
                .get("checkpoint")
                .ok_or(ConversationStorageError::InvalidMetadata)?;
            checkpoint = if value.is_null() {
                None
            } else {
                Some(
                    crate::durable_state_codec::parse_recovery_checkpoint(value)
                        .map_err(|_| ConversationStorageError::InvalidMetadata)?,
                )
            };
            if let Some(instance) = recovery_control_instance(
                canonical,
                RECOVERY_CHECKPOINT_FILE,
                bytes.as_deref().ok_or(ConversationStorageError::InvalidMetadata)?,
                parsed,
            )? {
                if instance > canonical.instance {
                    return Err(ConversationStorageError::ControlRecordAheadOfLog {
                        file: RECOVERY_CHECKPOINT_FILE,
                    });
                }
                current = instance == canonical.instance;
                replaced = instance < canonical.instance;
            }
        }
        if current {
            let bound_seq = bound_seq.ok_or(ConversationStorageError::InvalidMetadata)?;
            if bound_seq > conversation_seq {
                return Err(ConversationStorageError::InvalidMetadata);
            }
            return Ok(if bound_seq == conversation_seq {
                checkpoint
            } else {
                None
            });
        }
        if canonical.seq == conversation_seq && canonical.end_bytes == scan.bytes {
            return Ok(canonical.checkpoint.clone());
        }
        // A record from a log since replaced counts in that log's sequence, so
        // being ahead of this one says nothing.
        if !replaced && bound_seq.is_some_and(|seq| seq > conversation_seq) {
            return Err(ConversationStorageError::InvalidMetadata);
        }
        return Ok(None);
    }
    let Some(parsed) = parsed else {
        return Ok(None);
    };
    let bound_seq = parsed
        .get("conversation_seq")
        .and_then(Value::as_u64)
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    if bound_seq < conversation_seq {
        return Ok(None);
    }
    if bound_seq != conversation_seq {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let value = parsed
        .get("checkpoint")
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(
        crate::durable_state_codec::parse_recovery_checkpoint(value)
            .map_err(|_| ConversationStorageError::InvalidMetadata)?,
    ))
}

/// Where this conversation log stands, as a cached screen beside it is keyed.
///
/// `log_bytes` is the committed length the caller knows; with none, the log's
/// length on disk is used. A session that never reserved a publication instance
/// has nothing to key a screen to, and neither does a missing log.
pub(crate) async fn resume_view_boundary(
    store: &PrivateStore,
    log_bytes: Option<u64>,
) -> Result<Option<crate::resume_view::Boundary>, ConversationStorageError> {
    let Some(instance) = read_publication_counter(store).await? else {
        return Ok(None);
    };
    let log_bytes = match log_bytes {
        Some(bytes) => bytes,
        None => match store
            .handle()
            .stat_child(&managed_leaf(EVENTS_FILE).map_err(|_| ConversationStorageError::InvalidMetadata)?)
            .await
        {
            Ok(Some(stat)) if stat.is_lone_file() => stat.size,
            Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
            Ok(Some(_)) | Err(_) => return Err(ConversationStorageError::InvalidMetadata),
        },
    };
    Ok(Some(crate::resume_view::Boundary::conversation(instance, log_bytes)))
}

async fn read_publication_counter(store: &PrivateStore) -> Result<Option<NonZeroU64>, ConversationStorageError> {
    let bytes = read_optional_session_file(store.handle().as_ref(), "component-publication-instance.json", 64)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    bytes
        .as_ref()
        .map(|bytes| serde_json::from_slice(bytes).map_err(|_| ConversationStorageError::InvalidMetadata))
        .transpose()
}

fn numeric_generation(value: &Value) -> Result<NonZeroU64, ConversationStorageError> {
    let text = value.as_str().ok_or(ConversationStorageError::InvalidMetadata)?;
    let raw = text
        .strip_prefix("instance-")
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    let instance = raw
        .parse::<NonZeroU64>()
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if instance.to_string() != raw {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    Ok(instance)
}

fn decode_conversation_metadata(bytes: &str) -> Result<SessionMetadata, ConversationStorageError> {
    let result = decode_session_metadata(bytes);
    if matches!(
        &result,
        Err(SessionMetadataError::Invalid | SessionMetadataError::UnsupportedSchema)
    ) && let Ok(value) = crate::canonical_checkpoint::strict_json(bytes)
        && value.get("origin_workspace_root").is_none()
        && value.get("history").is_some_and(Value::is_array)
        && value.get("history_len").and_then(Value::as_u64).is_some()
        && let Some(version) = value.get("schema_version").and_then(Value::as_i64)
        && version >= 4
        && !matches!(
            u8::try_from(version),
            Ok(crate::session_metadata::SESSION_METADATA_SCHEMA_VERSION
                | crate::session_metadata::CAPTURED_REVIEW_METADATA_SCHEMA_VERSION
                | crate::session_metadata::COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION
                | crate::session_metadata::CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION)
        )
    {
        return Err(ConversationStorageError::UnsupportedLegacySchema { version });
    }
    result.map_err(ConversationStorageError::Metadata)
}

pub(super) fn validate_import_metadata_preimage(text: &str) -> Result<(), ConversationStorageError> {
    if is_conversation_metadata(text)? {
        if text.len() > MAX_SESSION_METADATA_BYTES {
            return Err(SessionMetadataError::TooLarge.into());
        }
        decode_conversation_metadata(text)?;
    }
    Ok(())
}

pub(super) async fn validate_metadata_original_at(
    store: &PrivateStore,
    name: &str,
    length: SourceLength,
    session_id: &str,
) -> Result<(), ConversationStorageError> {
    let admitted = read_named_manifest_admission(store, name, length).await?;
    let text = match &admitted {
        ManifestAdmission::Absent => return Err(ConversationStorageError::MigrationIncomplete),
        ManifestAdmission::Older(text) | ManifestAdmission::Conversation(text) => text,
    };
    validate_metadata_original(text, session_id)
}

pub(super) fn validate_metadata_original(text: &str, session_id: &str) -> Result<(), ConversationStorageError> {
    let value =
        crate::canonical_checkpoint::strict_json(text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if value.get("id").and_then(Value::as_str) != Some(session_id) {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    match value.get("schema_version").and_then(Value::as_u64) {
        Some(1 | 2) => {
            crate::stored_session::parse_stored_session(text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
        }
        Some(3) => {
            // The committed watermark owns schema3 state; this saved cache may lag.
        }
        Some(_) => {
            decode_conversation_metadata(text)?;
        }
        None => return Err(ConversationStorageError::InvalidMetadata),
    }
    Ok(())
}

/// Reads supported conversation metadata when present.
pub async fn read_conversation_metadata(
    store: &PrivateStore,
) -> Result<Option<SessionMetadata>, ConversationStorageError> {
    read_conversation_metadata_with_source_length(store, SourceLength::OpenedOnItsOwn).await
}

pub(super) async fn read_conversation_metadata_with_source_length(
    store: &PrivateStore,
    length: SourceLength,
) -> Result<Option<SessionMetadata>, ConversationStorageError> {
    match read_manifest_admission(store, length).await? {
        ManifestAdmission::Absent | ManifestAdmission::Older(_) => Ok(None),
        ManifestAdmission::Conversation(text) => Ok(Some(decode_conversation_metadata(&text)?)),
    }
}

/// Reads a conversation session from metadata, the log, and its sidecars.
pub async fn load_conversation_state_if_present(
    store: &PrivateStore,
    expected_session_id: &SessionId,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    load_conversation_state_at_boundary(store, expected_session_id, None, None).await
}

/// Reads conversation state at an optional recovery boundary and replay window.
pub async fn load_conversation_state_at_boundary(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    recovery: Option<ConversationRecoveryBoundary>,
    replay_window: Option<ConversationReplayWindow>,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    load_conversation_state_core(store, expected_session_id, false, recovery, replay_window).await
}

pub(crate) async fn load_conversation_archive_detail_state(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    tracer: &Tracer,
) -> Result<DurableSessionState, ConversationStorageError> {
    load_conversation_detail_state_inner(store, expected_session_id, tracer, true).await
}

async fn load_conversation_detail_state_inner(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    tracer: &Tracer,
    archive: bool,
) -> Result<DurableSessionState, ConversationStorageError> {
    match load_conversation_state_core_with_history(
        store,
        expected_session_id,
        true,
        None,
        None,
        archive,
        RawMaterialization::Unbounded,
    )
    .await
    {
        Ok(Some(state)) => Ok(state),
        Ok(None) => Err(ConversationStorageError::InvalidMetadata),
        Err(ConversationStorageError::HistoryUnavailable) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "conversation detail history unavailable id={} err=history_unavailable",
                expected_session_id.as_str()
            );
            Err(ConversationStorageError::HistoryUnavailable)
        }
        Err(error) => Err(error),
    }
}

async fn load_conversation_state_core(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    classify_history_errors: bool,
    recovery: Option<ConversationRecoveryBoundary>,
    replay_window: Option<ConversationReplayWindow>,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    load_conversation_state_core_with_history(
        store,
        expected_session_id,
        classify_history_errors,
        recovery,
        replay_window,
        false,
        RawMaterialization::Unbounded,
    )
    .await
}

pub(crate) async fn load_conversation_archive_state_if_present(
    store: &PrivateStore,
    expected_session_id: &SessionId,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    load_conversation_state_core_with_history(
        store,
        expected_session_id,
        false,
        None,
        None,
        true,
        RawMaterialization::Unbounded,
    )
    .await
}

pub(crate) async fn load_raw_conversation_state_if_present(
    store: &PrivateStore,
    expected_session_id: &SessionId,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    load_conversation_state_core_with_history(
        store,
        expected_session_id,
        false,
        None,
        None,
        true,
        RawMaterialization::Value,
    )
    .await
}

pub(crate) async fn load_raw_resume_state(
    store: &PrivateStore,
    expected_session_id: &SessionId,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    load_conversation_state_core_with_history(
        store,
        expected_session_id,
        false,
        None,
        None,
        true,
        RawMaterialization::Resume,
    )
    .await
}

#[derive(Clone, Copy)]
enum RawMaterialization {
    Unbounded,
    Value,
    Resume,
}

async fn load_conversation_state_core_with_history(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    classify_history_errors: bool,
    recovery: Option<ConversationRecoveryBoundary>,
    replay_window: Option<ConversationReplayWindow>,
    archive: bool,
    materialization: RawMaterialization,
) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    let read = read_conversation_state(
        store,
        expected_session_id,
        classify_history_errors,
        recovery,
        replay_window,
        archive,
        materialization,
        Unsettled::Replay,
        AlreadyKnown::default(),
    )
    .await?;
    Ok(match read {
        ConversationRead::State(state) => Some(*state),
        ConversationRead::Absent | ConversationRead::Unsettled(_) => None,
    })
}

/// What the open-turn check learns about a log that the read goes on to need.
struct OpenTurnLook {
    canonical: crate::canonical_checkpoint::Scan,
    seq: u64,
    checkpoint: Option<RecoveryCheckpoint>,
}

/// The checkpoint for `seq`: the one already chosen for it, or the one the
/// directory names.
async fn select_or_reuse(
    store: &PrivateStore,
    seq: u64,
    scan: &crate::canonical_checkpoint::Scan,
    chosen: Option<Option<RecoveryCheckpoint>>,
    manifest: Option<&str>,
) -> Result<Option<RecoveryCheckpoint>, ConversationStorageError> {
    match chosen {
        Some(checkpoint) => Ok(checkpoint),
        None => select_recovery_checkpoint_given(store, seq, scan, manifest).await,
    }
}

/// What `doctor` learns from a conversation session in one read of its log.
pub(crate) enum ConversationRead {
    /// The session has no conversation metadata.
    Absent,
    /// The next writable open has something to settle: an import that stopped
    /// part way, or a log that does not end on a closed boundary.
    ///
    /// For a log that does not end on a closed boundary the read has already
    /// found where a recovery would cut it back to, and says so here, so
    /// nobody has to scan the log again to learn it.
    Unsettled(Option<crate::conversation_recovery::ConversationRecoveryBoundary>),
    /// The log reads back as this state.
    State(Box<DurableSessionState>),
}

/// What to do with a log that does not end on a closed boundary.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsettled {
    /// Replay it as readers do.
    Replay,
    /// Stop and say so, for `doctor`, which reports it as something to sweep.
    Report,
}

/// Reads a conversation session the way `doctor` inspects it: whether the
/// next writable open would settle something, and otherwise whether it reads
/// back, from one read of the log.
///
/// A log whose damage leaves no boundary to cut back to is not settled by an
/// open, so it is replayed and its failure is what is reported.
pub(crate) async fn inspect_conversation_state(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    known: AlreadyKnown,
) -> Result<ConversationRead, ConversationStorageError> {
    if legacy_import_recovery_needed(store).await? {
        return Ok(ConversationRead::Unsettled(None));
    }
    read_conversation_state(
        store,
        expected_session_id,
        false,
        None,
        None,
        true,
        RawMaterialization::Unbounded,
        Unsettled::Report,
        AlreadyKnown {
            imports_settled: true,
            ..known
        },
    )
    .await
}

/// What `doctor` has already learned about a conversation session, so the read
/// that follows does not ask again.
///
/// Each field is the answer to a question the read would otherwise put to the
/// directory itself. The loaders know nothing yet and pass the default.
#[derive(Default)]
pub(crate) struct AlreadyKnown {
    /// The text of `session.json`, as admitted.
    manifest: Option<String>,
    /// What the filesystem said about the log before the read began.
    log: Option<crate::projection::EventFileStat>,
    /// No import is waiting to be settled.
    imports_settled: bool,
}

impl AlreadyKnown {
    pub(crate) fn of(manifest: String, log: crate::projection::EventFileStat) -> Self {
        Self {
            manifest: Some(manifest),
            log: Some(log),
            imports_settled: false,
        }
    }
}

/// What a log says about the session beside its history.
struct LogTotals {
    reply_usage: crate::reply_usage::ReplyUsageState,
    task_contract: crate::task_contract::TaskContractState,
    adopted_transcript: crate::adopted_transcript::AdoptedTranscriptState,
    total_input_tokens: u64,
    total_output_tokens: u64,
}

/// Adds up [`LogTotals`] over `log_text`, a prefix of the log `frames` decoded.
fn log_totals(
    frames: &crate::log_frames::LogFrames<'_>,
    log_text: &str,
) -> Result<LogTotals, ConversationStorageError> {
    let mut reply_usage = crate::reply_usage::ReplyUsageState::default();
    let mut task_contract = crate::task_contract::TaskContractState::default();
    let mut adopted_transcript = crate::adopted_transcript::AdoptedTranscriptState::default();
    let mut total_input_tokens = 0u64;
    let mut total_output_tokens = 0u64;
    for line in log_text.split_inclusive('\n').filter(|line| line.ends_with('\n')) {
        let envelope = frames
            .envelope(line)
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        if let crate::conversation_event::ConversationEvent::TaskContract(record) = &envelope.event {
            task_contract
                .record((**record).clone())
                .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        }
        match &envelope.event {
            crate::conversation_event::ConversationEvent::TranscriptAdopted(record) => {
                adopted_transcript.record((**record).clone());
            }
            crate::conversation_event::ConversationEvent::ContextCheckpoint(_) => {
                adopted_transcript = Default::default();
            }
            _ => {}
        }
        if let crate::conversation_event::ConversationEvent::ReplyUsage(reply) = &envelope.event {
            let usage = reply.usage;
            if reply_usage
                .record(reply.clone())
                .map_err(|_| ConversationStorageError::InvalidMetadata)?
            {
                total_input_tokens = total_input_tokens.saturating_add(usage.input_tokens.unwrap_or(0));
                total_output_tokens = total_output_tokens.saturating_add(usage.output_tokens.unwrap_or(0));
            }
        }
        if let Some(totals) = envelope.compatibility_usage_totals {
            let reported = reply_usage.total();
            if totals.input_tokens < reported.input_tokens.unwrap_or(0)
                || totals.output_tokens < reported.output_tokens.unwrap_or(0)
            {
                return Err(ConversationStorageError::InvalidMetadata);
            }
            total_input_tokens = totals.input_tokens;
            total_output_tokens = totals.output_tokens;
        }
    }
    Ok(LogTotals {
        reply_usage,
        task_contract,
        adopted_transcript,
        total_input_tokens,
        total_output_tokens,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "the loaders above name the combinations; this is the one body they share"
)]
async fn read_conversation_state(
    store: &PrivateStore,
    expected_session_id: &SessionId,
    classify_history_errors: bool,
    recovery: Option<ConversationRecoveryBoundary>,
    replay_window: Option<ConversationReplayWindow>,
    archive: bool,
    materialization: RawMaterialization,
    unsettled: Unsettled,
    known: AlreadyKnown,
) -> Result<ConversationRead, ConversationStorageError> {
    if !known.imports_settled {
        crate::conversation_import::require_settled(store).await?;
    }
    let dir = store.handle().as_ref();
    // `session.json` as `doctor` admitted it, which also answers the checks
    // below that would read it again.
    let manifest = known.manifest;
    let metadata = match &manifest {
        Some(text) => decode_conversation_metadata(text)?,
        None => match read_conversation_metadata(store).await? {
            Some(metadata) => metadata,
            None => return Ok(ConversationRead::Absent),
        },
    };
    if recovery.is_some() && (metadata.read_projection.is_some() || metadata.tool_memory.is_some()) {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    if &metadata.id != expected_session_id {
        return Err(ConversationStorageError::InvalidMetadata);
    }

    let stat = match known.log {
        Some(stat) => stat,
        None => event_file_stat(dir, EVENTS_FILE)
            .await
            .map_err(|_| ConversationStorageError::InvalidMetadata)?,
    };
    let file = open_session_file(dir, EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    let length = recovery.map(|boundary| boundary.bytes).unwrap_or(stat.size);
    let event_bytes = file
        .read_all(usize::try_from(stat.size).unwrap_or(usize::MAX))
        .await
        .map_err(|failure| ConversationStorageError::Durable(DurableError::Host(failure)))?;
    let event_text = String::from_utf8(event_bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    // Every check below reads the same frames, so each is decoded once.
    let mut frames = crate::log_frames::LogFrames::decode(&event_text);
    // What the open-turn check below finds out about the whole log is what the
    // read needs again, so it is kept rather than found a second time.
    let mut open_turn_look = None;
    if unsettled == Unsettled::Report
        && !metadata.needs_logical_reader()
        && let Ok(scan) = crate::conversation_recovery::scan_conversation_recovery_in(&frames, &event_text, stat.size)
    {
        if let Some(last_seq) = scan.open_turn_at_end {
            // The open settles a turn the log leaves open only when no
            // resume checkpoint stands for it.
            let canonical = crate::canonical_checkpoint::Scan::text_in(&frames, &event_text)
                .map_err(|_| ConversationStorageError::InvalidMetadata)?;
            let checkpoint = select_recovery_checkpoint_given(store, last_seq, &canonical, manifest.as_deref()).await?;
            if crate::conversation_recovery::OpenTurnFate::of(checkpoint.as_ref()).settles() {
                // A recovery copies only a log that does not end on a closed boundary.
                return Ok(ConversationRead::Unsettled((!scan.complete).then_some(scan.boundary)));
            }
            open_turn_look = Some(OpenTurnLook {
                canonical,
                seq: last_seq,
                checkpoint,
            });
        } else if !scan.complete {
            return Ok(ConversationRead::Unsettled(Some(scan.boundary)));
        }
    }
    let reads_any = metadata.read_projection.is_some();
    let reads_text = metadata.read_projection.is_some_and(|reader| reader.supports_text());
    let reads_images = metadata.read_projection.is_some_and(|reader| reader.supports_images());
    if !(reads_any && reads_text && reads_images) {
        // One pass over the log answers all three questions.
        let projected = crate::logical_read::projection_frames(&frames, &event_text, length)
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        if (!reads_any && projected.any) || (!reads_text && projected.text) || (!reads_images && projected.image) {
            return Err(ConversationStorageError::InvalidMetadata);
        }
    }
    let history_error = |error| {
        if classify_history_errors {
            map_conversation_history_error(error)
        } else {
            ConversationStorageError::InvalidMetadata
        }
    };
    let log_text = usize::try_from(length)
        .ok()
        .and_then(|length| event_text.get(..length))
        .ok_or_else(|| history_error(crate::conversation_history::ConversationHistoryError::InvalidFrame))?;
    // The check on open turns above may already have scanned this very text.
    let (canonical, earlier_checkpoint) = match open_turn_look {
        Some(look) if log_text.len() == event_text.len() => (look.canonical, Some((look.seq, look.checkpoint))),
        _ => (
            crate::canonical_checkpoint::Scan::text_in(&frames, log_text)
                .map_err(|error| history_error(error.into()))?,
            None,
        ),
    };
    // The history reads below move the frames out, so this one goes first. What
    // it finds wrong is reported only after everything they find.
    let totals = log_totals(&frames, log_text);
    let (active, conversation_seq, open_work_id) = crate::conversation_replay::replay_projected_history_scanned(
        &mut frames,
        &event_text,
        length,
        replay_window,
        matches!(materialization, RawMaterialization::Resume),
        if archive { FrameUse::Shared } else { FrameUse::Last },
    )
    .map_err(history_error)?;
    let mut active_work_id = latest_conversation_work_id_from_history(&active.turns);
    let mut projection = if archive {
        // The archive holds every turn the replay found.
        drop(active);
        crate::conversation_replay::load_projected_conversation_archive_in(
            &mut frames,
            &event_text,
            length,
            matches!(materialization, RawMaterialization::Resume),
        )
        .map_err(history_error)?
    } else {
        active
    };
    let mut history = projection.turns;
    if recovery.is_some() && !projection.reads.is_empty() {
        return Err(ConversationStorageError::InvalidMetadata);
    }

    let publication = canonical.publication.as_ref();
    let published_state = publication
        .map(|value| {
            let encoded = value
                .get("state")
                .and_then(Value::as_str)
                .ok_or(ConversationStorageError::InvalidMetadata)?;
            crate::durable_state_codec::decode_state(encoded, crate::durable_state::DecodeLimits::default())
                .map_err(|_| ConversationStorageError::InvalidMetadata)
        })
        .transpose()?;
    if published_state
        .as_ref()
        .is_some_and(|state| &state.id != expected_session_id)
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let generation = publication.map(publication_generation);
    let permission_current = match &generation {
        Some(generation) => {
            control_matches_generation(
                store,
                PERMISSION_STATE_FILE,
                MAX_PERMISSION_STATE_BYTES + 128,
                generation,
                None,
            )
            .await?
        }
        None => true,
    };
    let recovery_current = match &generation {
        Some(generation) => {
            control_matches_generation(
                store,
                RECOVERY_CHECKPOINT_FILE,
                MAX_RECOVERY_CHECKPOINT_BYTES + 256,
                generation,
                None,
            )
            .await?
        }
        None => true,
    };
    let metadata_current = match &generation {
        Some(generation) => {
            control_matches_generation(
                store,
                MANIFEST_FILE,
                MAX_SESSION_METADATA_BYTES,
                generation,
                manifest.as_deref(),
            )
            .await?
        }
        None => true,
    };
    let permission_state = if permission_current {
        load_conversation_permission_state(store).await?
    } else {
        published_state
            .as_ref()
            .ok_or(ConversationStorageError::InvalidMetadata)?
            .permission_state
            .clone()
    };
    validate_publication_counter(store, &canonical).await?;
    // The checkpoint the open-turn check chose stands when it chose it for this seq.
    let earlier_checkpoint = earlier_checkpoint
        .filter(|(seq, _)| *seq == conversation_seq)
        .map(|(_, checkpoint)| checkpoint);
    let mut recovery_checkpoint = if recovery.is_some() {
        None
    } else if canonical.canonical.is_some() {
        select_or_reuse(
            store,
            conversation_seq,
            &canonical,
            earlier_checkpoint,
            manifest.as_deref(),
        )
        .await?
    } else if !recovery_current {
        let publication_seq = log_text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .rfind(|value| value.get("component_publication").is_some())
            .and_then(|value| value.get("seq").and_then(Value::as_u64));
        if publication_seq == Some(conversation_seq) {
            published_state
                .as_ref()
                .and_then(|state| state.recovery_checkpoint.clone())
        } else {
            None
        }
    } else if recovery.is_none() {
        select_or_reuse(
            store,
            conversation_seq,
            &canonical,
            earlier_checkpoint,
            manifest.as_deref(),
        )
        .await?
    } else {
        None
    };
    // Legacy checkpoints may name spilled images without the V3 inline representation.
    if canonical.canonical.is_some()
        && !metadata.read_projection.is_some_and(|reader| reader.supports_images())
        && recovery_checkpoint.as_ref().is_some_and(|checkpoint| {
            checkpoint
                .execution
                .tool_steps
                .iter()
                .flat_map(|step| &step.tool_results)
                .any(|result| !result.memory.images().is_empty())
        })
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    if matches!(materialization, RawMaterialization::Resume) {
        if recovery_checkpoint.is_some() {
            // The history read above moved the frames out, so this decodes them
            // again: only a resume after a crash mid-turn pays for that.
            let completed = crate::conversation_replay::load_projected_conversation_archive_in(
                &mut frames,
                &event_text,
                length,
                false,
            )
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
            history = completed.turns;
            projection.reads = completed.reads;
        } else {
            active_work_id = latest_conversation_work_id_from_history(&history);
        }
    }
    // Nothing below reads the log, and the result bodies read next go on top of
    // whatever is still held.
    drop(frames);
    drop(event_text);
    if metadata.tool_memory.is_none()
        && (history
            .iter()
            .map(crate::format_requirement::FormatRequirement::turn)
            .chain(
                recovery_checkpoint
                    .as_ref()
                    .map(crate::format_requirement::FormatRequirement::checkpoint),
            )
            .any(|requirement| requirement >= crate::format_requirement::FormatRequirement::ToolMemory))
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let raw = !matches!(materialization, RawMaterialization::Unbounded);
    if raw {
        admit_raw_result_bodies(store, &history, recovery_checkpoint.as_ref()).await?;
    }
    if recovery.is_none() {
        let exact = crate::logical_read::hydrate(store, &mut history, std::mem::take(&mut projection.reads)).await?;
        restore_context_result_bodies_except(store, &mut history, raw, &exact).await?;
    }
    if let Some(checkpoint) = recovery_checkpoint.as_mut() {
        if recovery.is_none() {
            if metadata.read_projection.is_some_and(|reader| reader.supports_images()) {
                crate::logical_read::verify_checkpoint(store, checkpoint).await?;
            } else {
                restore_execution_result_bodies_bounded(store, &mut checkpoint.execution, raw, &[]).await?;
            }
        }
        if checkpoint.user.work_id.is_none() {
            checkpoint.user.work_id = open_work_id.clone();
        }
    }
    let named = event_file_stat(dir, EVENTS_FILE)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let opened = file.stat().await.map_err(DurableError::Host)?;
    if named != stat
        || named.size != opened.size
        || named.device != opened.device
        || named.inode != opened.inode
        || named.mtime_ns != opened.modified_ns
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let last_work_id = if recovery.is_some_and(|boundary| boundary.turn_open) {
        open_work_id
    } else {
        active_work_id
    };
    let context_start = latest_checkpoint_history_index(&history);
    let durable_history = crate::durable_state::DurableHistory::restored(history, context_start)
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    let LogTotals {
        reply_usage,
        task_contract,
        adopted_transcript,
        total_input_tokens,
        total_output_tokens,
    } = totals?;
    let mut state = DurableSessionState {
        component_images: Default::default(),
        id: metadata.id,
        origin_workspace_root: metadata.origin_workspace_root,
        workspace_root: metadata.workspace_root,
        created_at: UnixMillis::new(metadata.created_at_ms),
        updated_at: UnixMillis::new(metadata.updated_at_ms),
        conversation_language: metadata.conversation_language,
        preferences: crate::durable_state::DurableSessionPreferences {
            service_tier: metadata.service_tier,
            model: metadata.model,
            effort: metadata.effort,
            fast_mode: metadata.fast_mode,
            provider: metadata.provider_recorded.then(|| Box::new(metadata.provider)),
        },
        history: durable_history,
        total_input_tokens,
        total_output_tokens,
        reply_usage,
        task_contract,
        adopted_transcript,
        permission_state,
        last_subagent_work_id: last_work_id,
        subagent_child: metadata.subagent_child,
        recovery_checkpoint,
    };
    if let Some(publication) = publication {
        state.component_images = serde_json::from_value(
            publication
                .get("images")
                .cloned()
                .ok_or(ConversationStorageError::InvalidMetadata)?,
        )
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    }
    if !metadata_current {
        let published = published_state
            .as_ref()
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        state.origin_workspace_root = published.origin_workspace_root.clone();
        state.workspace_root = published.workspace_root.clone();
        state.preferences = published.preferences.clone();
        state.created_at = published.created_at;
        state.updated_at = published.updated_at;
        state.conversation_language = published.conversation_language.clone();
        state.subagent_child = published.subagent_child;
    }
    state
        .validate()
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    Ok(ConversationRead::State(Box::new(state)))
}

fn map_conversation_history_error(
    _: crate::conversation_history::ConversationHistoryError,
) -> ConversationStorageError {
    ConversationStorageError::HistoryUnavailable
}

fn latest_conversation_work_id_from_history(history: &[HistoryTurn]) -> Option<trogonai_harness_types::WorkId> {
    history
        .iter()
        .rev()
        .find_map(crate::turn::history_turn_work_id)
        .cloned()
}

pub(crate) async fn journal_publication(
    store: &PrivateStore,
) -> Result<(trogonai_harness_types::ContentHash, Option<Value>), ConversationStorageError> {
    let (digest, scan) = journal_scan(store).await?;
    Ok((digest, scan.publication))
}

async fn journal_scan(
    store: &PrivateStore,
) -> Result<(trogonai_harness_types::ContentHash, crate::canonical_checkpoint::Scan), ConversationStorageError> {
    let file = open_session_file(store.handle().as_ref(), EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    let result = scan_journal_publication(file.as_ref()).await?;
    let named = event_file_stat(store.handle().as_ref(), EVENTS_FILE)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let opened = file.stat().await.map_err(DurableError::Host)?;
    if named.size != opened.size
        || named.device != opened.device
        || named.inode != opened.inode
        || named.mtime_ns != opened.modified_ns
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    validate_publication_counter(store, &result.1).await?;
    Ok(result)
}

async fn scan_journal_publication(
    file: &dyn trogonai_harness_host::PrivateFileHandle,
) -> Result<(trogonai_harness_types::ContentHash, crate::canonical_checkpoint::Scan), ConversationStorageError> {
    let stat = file.stat().await.map_err(DurableError::Host)?;
    let mut offset = 0_u64;
    let mut hasher = ContentHasher::new();
    let mut line = Vec::new();
    let mut publication = crate::canonical_checkpoint::Scan::default();
    while offset < stat.size {
        let limit = usize::try_from((stat.size - offset).min(64 * 1024))
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        let bytes = file.read_range(offset, limit).await.map_err(DurableError::Host)?;
        if bytes.is_empty() || bytes.len() > limit {
            return Err(ConversationStorageError::InvalidMetadata);
        }
        offset = offset
            .checked_add(bytes.len() as u64)
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        hasher.update(&bytes);
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if line
                .len()
                .checked_add(part.len())
                .is_none_or(|length| length > crate::event_log::EVENT_FRAME_MAX_BYTES)
            {
                return Err(ConversationStorageError::InvalidMetadata);
            }
            line.extend_from_slice(part);
            if line.last() == Some(&b'\n') {
                let text = std::str::from_utf8(&line).map_err(|_| ConversationStorageError::InvalidMetadata)?;
                publication
                    .observe(text)
                    .map_err(|_| ConversationStorageError::InvalidMetadata)?;
                line.clear();
            }
        }
    }
    if !line.is_empty() || file.stat().await.map_err(DurableError::Host)? != stat {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    publication
        .finish()
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    Ok((hasher.finish(), publication))
}

fn publication_generation(publication: &Value) -> String {
    publication
        .get("instance")
        .and_then(Value::as_u64)
        .map(|instance| format!("instance-{instance}"))
        .unwrap_or_else(|| trogonai_harness_types::ContentHash::of(publication.to_string().as_bytes()).to_string())
}

pub(crate) async fn reserve_publication_instance(store: &PrivateStore) -> Result<NonZeroU64, ConversationStorageError> {
    let manifest = read_manifest_admission(store, SourceLength::OpenedOnItsOwn).await?;
    reserve_publication_instance_for_manifest(store, &manifest).await
}

async fn reserve_publication_instance_for_manifest(
    store: &PrivateStore,
    manifest: &ManifestAdmission,
) -> Result<NonZeroU64, ConversationStorageError> {
    let instance = next_publication_instance_for_manifest(store, manifest).await?;
    store
        .replace(
            &managed_leaf("component-publication-instance.json")
                .map_err(|_| ConversationStorageError::InvalidMetadata)?,
            instance.to_string().as_bytes(),
        )
        .await?;
    Ok(instance)
}

pub(crate) async fn validate_opened_writer_admission(
    store: &PrivateStore,
    observed: &crate::canonical_checkpoint::Scan,
    scan: &crate::canonical_checkpoint::Scan,
    file: &dyn trogonai_harness_host::PrivateFileHandle,
    opened: trogonai_harness_host::Stat,
) -> Result<(), ConversationStorageError> {
    validate_publication_counter(store, observed).await?;
    if let Some(publication) = &observed.publication {
        let encoded = publication
            .get("state")
            .and_then(Value::as_str)
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        let state = crate::durable_state_codec::decode_state(encoded, crate::durable_state::DecodeLimits::default())
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        let metadata = read_conversation_metadata(store)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        if state.id != metadata.id {
            return Err(ConversationStorageError::InvalidMetadata);
        }
    }
    if let Some(canonical) = &scan.canonical {
        select_recovery_checkpoint(store, scan.last_seq, scan).await?;
        if let Some(bytes) = read_optional_session_file(
            store.handle().as_ref(),
            PERMISSION_STATE_FILE,
            MAX_PERMISSION_STATE_BYTES + 256,
        )
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?
        {
            let value = decode_recovery_control(canonical, PERMISSION_STATE_FILE, &bytes)?;
            let current = value.get("component_generation").is_none()
                || recovery_control_instance(canonical, PERMISSION_STATE_FILE, &bytes, &value)?
                    == Some(canonical.instance);
            if current {
                load_conversation_permission_state(store).await?;
            }
        }
    } else {
        let generation = scan.publication.as_ref().map(publication_generation);
        for (name, cap) in [
            (MANIFEST_FILE, MAX_SESSION_METADATA_BYTES),
            (PERMISSION_STATE_FILE, MAX_PERMISSION_STATE_BYTES + 256),
            (RECOVERY_CHECKPOINT_FILE, MAX_RECOVERY_CHECKPOINT_BYTES + 256),
        ] {
            if let Some(bytes) = read_optional_session_file(store.handle().as_ref(), name, cap)
                .await
                .map_err(|_| ConversationStorageError::InvalidMetadata)?
            {
                let value: Value =
                    serde_json::from_slice(&bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
                if let Some(control) = value.get("component_generation") {
                    let text = control.as_str().ok_or(ConversationStorageError::InvalidMetadata)?;
                    if text.starts_with("instance-") {
                        let instance = numeric_generation(control)?;
                        if scan.numeric_instance().is_none_or(|observed| instance > observed) {
                            return Err(ConversationStorageError::ControlRecordAheadOfLog { file: name });
                        }
                    }
                }
                let current = value.get("component_generation").is_none()
                    || value.get("component_generation").and_then(Value::as_str) == generation.as_deref();
                if current && name == RECOVERY_CHECKPOINT_FILE {
                    select_recovery_checkpoint(store, scan.last_seq, scan).await?;
                }
                if current && name == PERMISSION_STATE_FILE {
                    load_conversation_permission_state(store).await?;
                }
            }
        }
    }
    let named = event_file_stat(store.handle().as_ref(), EVENTS_FILE)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if file.stat().await.map_err(DurableError::Host)? != opened
        || named.size != opened.size
        || named.device != opened.device
        || named.inode != opened.inode
        || named.mtime_ns != opened.modified_ns
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    Ok(())
}

async fn validate_publication_counter(
    store: &PrivateStore,
    scan: &crate::canonical_checkpoint::Scan,
) -> Result<(), ConversationStorageError> {
    if let Some(evidence) = scan.numeric_instance() {
        let counter = read_publication_counter(store)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        if counter < evidence {
            return Err(ConversationStorageError::InvalidMetadata);
        }
    }
    Ok(())
}

async fn capture_hash_predecessor(
    store: &PrivateStore,
) -> Result<Option<crate::canonical_checkpoint::Predecessor>, ConversationStorageError> {
    if read_conversation_metadata(store).await?.is_none() || !entry_exists(store.handle().as_ref(), EVENTS_FILE).await?
    {
        return Ok(None);
    }
    let (_, scan) = journal_scan(store).await?;
    let inherited = scan.canonical.as_ref().and_then(|value| value.predecessor.as_ref());
    let generation = scan
        .publication
        .as_ref()
        .and_then(|publication| {
            publication
                .get("instance")
                .is_none()
                .then(|| trogonai_harness_types::ContentHash::of(publication.to_string().as_bytes()))
        })
        .or_else(|| inherited.map(|value| value.generation));
    let mut witness = generation.map(|generation| crate::canonical_checkpoint::Predecessor {
        generation,
        manifest: None,
        permission: None,
        recovery: None,
    });
    let mut found = false;
    for (name, cap) in [
        (MANIFEST_FILE, MAX_SESSION_METADATA_BYTES),
        (PERMISSION_STATE_FILE, MAX_PERMISSION_STATE_BYTES + 256),
        (RECOVERY_CHECKPOINT_FILE, MAX_RECOVERY_CHECKPOINT_BYTES + 256),
    ] {
        let Some(bytes) = read_optional_session_file(store.handle().as_ref(), name, cap)
            .await
            .map_err(|_| ConversationStorageError::InvalidMetadata)?
        else {
            continue;
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
        let Some(generation) = value.get("component_generation") else {
            continue;
        };
        let text = generation.as_str().ok_or(ConversationStorageError::InvalidMetadata)?;
        if text.starts_with("instance-") {
            numeric_generation(generation)?;
            continue;
        }
        let hash = trogonai_harness_types::ContentHash::parse(text).ok_or(ConversationStorageError::InvalidMetadata)?;
        let witness = witness.as_mut().ok_or(ConversationStorageError::InvalidMetadata)?;
        if hash != witness.generation || inherited.is_some_and(|old| !old.matches(name, &bytes, &value)) {
            return Err(ConversationStorageError::InvalidMetadata);
        }
        let digest = Some(trogonai_harness_types::ContentHash::of(&bytes));
        match name {
            MANIFEST_FILE => witness.manifest = digest,
            PERMISSION_STATE_FILE => witness.permission = digest,
            RECOVERY_CHECKPOINT_FILE => witness.recovery = digest,
            _ => unreachable!(),
        }
        found = true;
    }
    if !found {
        return Ok(None);
    }
    // Capture only controls from a predecessor accepted by the aggregate reader.
    let metadata = read_conversation_metadata(store)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    load_conversation_state_if_present(store, &metadata.id)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    Ok(witness)
}

fn recovery_control_instance(
    canonical: &crate::canonical_checkpoint::Publication,
    name: &str,
    bytes: &[u8],
    value: &Value,
) -> Result<Option<NonZeroU64>, ConversationStorageError> {
    let Some(generation) = value.get("component_generation") else {
        return Ok(None);
    };
    let text = generation.as_str().ok_or(ConversationStorageError::InvalidMetadata)?;
    if text.starts_with("instance-") {
        return numeric_generation(generation).map(Some);
    }
    if canonical
        .predecessor
        .as_ref()
        .is_some_and(|old| old.matches(name, bytes, value))
    {
        return Ok(None);
    }
    Err(ConversationStorageError::InvalidMetadata)
}

fn decode_recovery_control(
    canonical: &crate::canonical_checkpoint::Publication,
    name: &str,
    bytes: &[u8],
) -> Result<Value, ConversationStorageError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if canonical
        .predecessor
        .as_ref()
        .is_some_and(|old| old.matches(name, bytes, &value))
    {
        return Ok(value);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    crate::canonical_checkpoint::strict_json(text).map_err(|_| ConversationStorageError::InvalidMetadata)
}

async fn next_publication_instance(store: &PrivateStore) -> Result<NonZeroU64, ConversationStorageError> {
    let manifest = read_manifest_admission(store, SourceLength::OpenedOnItsOwn).await?;
    next_publication_instance_for_manifest(store, &manifest).await
}

async fn next_publication_instance_for_manifest(
    store: &PrivateStore,
    manifest: &ManifestAdmission,
) -> Result<NonZeroU64, ConversationStorageError> {
    const COUNTER: &str = "component-publication-instance.json";
    let previous = read_optional_session_file(store.handle().as_ref(), COUNTER, 64)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let previous = previous
        .as_ref()
        .map(|bytes| serde_json::from_slice::<NonZeroU64>(bytes).map_err(|_| ConversationStorageError::InvalidMetadata))
        .transpose()?;
    let conversation = matches!(manifest, ManifestAdmission::Conversation(_));
    let predecessor = if conversation {
        capture_hash_predecessor(store).await?
    } else {
        None
    };
    let mut evidence = 0;
    if conversation && entry_exists(store.handle().as_ref(), EVENTS_FILE).await? {
        let (_, scan) = journal_scan(store).await?;
        evidence = scan.numeric_instance().map(NonZeroU64::get).unwrap_or(0);
    }
    for (name, cap) in [
        (MANIFEST_FILE, MAX_SESSION_METADATA_BYTES),
        (PERMISSION_STATE_FILE, MAX_PERMISSION_STATE_BYTES + 256),
        (RECOVERY_CHECKPOINT_FILE, MAX_RECOVERY_CHECKPOINT_BYTES + 256),
    ] {
        let bytes = if name == MANIFEST_FILE {
            match manifest {
                ManifestAdmission::Absent => None,
                ManifestAdmission::Older(text) | ManifestAdmission::Conversation(text) => {
                    Some(text.as_bytes().to_vec())
                }
            }
        } else {
            read_optional_session_file(store.handle().as_ref(), name, cap)
                .await
                .map_err(|_| ConversationStorageError::InvalidMetadata)?
        };
        if let Some(bytes) = bytes {
            let text = std::str::from_utf8(&bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
            let value: Value = serde_json::from_str(text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
            if predecessor
                .as_ref()
                .is_some_and(|old| old.matches(name, &bytes, &value))
            {
                continue;
            }
            let value = crate::canonical_checkpoint::strict_json(text)
                .map_err(|_| ConversationStorageError::InvalidMetadata)?;
            if let Some(generation) = value.get("component_generation") {
                let generation = generation.as_str().ok_or(ConversationStorageError::InvalidMetadata)?;
                if let Some(instance) = generation.strip_prefix("instance-") {
                    let parsed = instance
                        .parse::<NonZeroU64>()
                        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
                    if parsed.to_string() != instance {
                        return Err(ConversationStorageError::InvalidMetadata);
                    }
                    if parsed.get() > evidence {
                        return Err(ConversationStorageError::InvalidMetadata);
                    }
                    evidence = evidence.max(parsed.get());
                } else {
                    return Err(ConversationStorageError::InvalidMetadata);
                }
            }
        }
    }
    let previous = previous.map(NonZeroU64::get).unwrap_or(0);
    if previous < evidence {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let instance = previous
        .checked_add(1)
        .and_then(NonZeroU64::new)
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    Ok(instance)
}

pub(crate) async fn tag_component_control(
    store: &PrivateStore,
    text: &str,
) -> Result<String, ConversationStorageError> {
    let (_, publication) = journal_publication(store).await?;
    let Some(publication) = publication else {
        return Ok(text.to_owned());
    };
    let mut value: Value = serde_json::from_str(text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    value["component_generation"] = Value::String(publication_generation(&publication));
    Ok(value.to_string())
}

async fn control_matches_generation(
    store: &PrivateStore,
    name: &str,
    cap: usize,
    generation: &str,
    known: Option<&str>,
) -> Result<bool, ConversationStorageError> {
    let bytes = match known {
        Some(text) => Some(std::borrow::Cow::Borrowed(text.as_bytes())),
        None => read_optional_session_file(store.handle().as_ref(), name, cap)
            .await
            .map_err(|_| ConversationStorageError::InvalidMetadata)?
            .map(std::borrow::Cow::Owned),
    };
    let Some(bytes) = bytes else {
        return Ok(false);
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    Ok(value.get("component_generation").and_then(Value::as_str) == Some(generation))
}

/// Creates metadata and an empty conversation log.
pub async fn create_conversation_storage(
    store: &PrivateStore,
    metadata: &SessionMetadata,
) -> Result<ConversationWriter, ConversationStorageError> {
    let bytes = encode_session_metadata(metadata)?;
    store
        .replace(
            &managed_leaf(MANIFEST_FILE).map_err(|_| ConversationStorageError::InvalidMetadata)?,
            bytes.as_bytes(),
        )
        .await?;
    let file = create_managed_file(store.handle().as_ref(), EVENTS_FILE).await?;
    ConversationWriter::open(file)
        .await
        .map_err(ConversationStorageError::from)
}

pub(crate) async fn canonical_checkpoint_bytes(
    store: &PrivateStore,
    state: &DurableSessionState,
) -> Result<Option<String>, ConversationStorageError> {
    let Some(checkpoint) = &state.recovery_checkpoint else {
        return Ok(None);
    };
    let exact_images = read_conversation_metadata(store)
        .await?
        .is_some_and(|metadata| metadata.read_projection.is_some_and(|reader| reader.supports_images()));
    let projected = if exact_images {
        crate::logical_read::verify_checkpoint(store, checkpoint).await?;
        checkpoint.clone()
    } else {
        spill_recovery_checkpoint_outputs(store, checkpoint).await?
    };
    Ok(Some(encode_recovery_checkpoint(&projected)?))
}

/// Replaces the complete conversation archive with the history in `state`.
///
/// The replacement is assembled in a temporary log and renamed into place,
/// so readers see either the previous complete archive or the new one.
pub(crate) async fn rewrite_conversation_archive(
    store: &PrivateStore,
    state: &DurableSessionState,
) -> Result<ConversationWriter, ConversationStorageError> {
    rewrite_conversation_archive_inner(store, state, None).await
}

pub(crate) async fn rewrite_projected_conversation_archive(
    store: &PrivateStore,
    state: &DurableSessionState,
    physical: &crate::durable_state::DurableHistory,
) -> Result<ConversationWriter, ConversationStorageError> {
    rewrite_conversation_archive_inner(store, state, Some(physical)).await
}

async fn rewrite_conversation_archive_inner(
    store: &PrivateStore,
    state: &DurableSessionState,
    physical: Option<&crate::durable_state::DurableHistory>,
) -> Result<ConversationWriter, ConversationStorageError> {
    if physical.is_some_and(|history| history.len() != state.history.len()) {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    crate::conversation_import::audit_old_sentinel(store).await?;
    crate::conversation_import::require_settled(store).await?;
    let images = if physical.is_some() {
        crate::logical_read::image_bindings(store, &state.history).await?
    } else {
        crate::logical_read::ImageBindings::new()
    };
    next_publication_instance(store).await?;
    ensure_conversation_format_requirement(store, crate::format_requirement::FormatRequirement::state(state)).await?;
    ensure_metadata_schema(
        store,
        crate::session_metadata::CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION,
    )
    .await?;
    if physical.is_some() {
        let text_projection = crate::logical_read::requires_text_projection(state)
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        ensure_read_projection_requirement(
            store,
            text_projection,
            crate::logical_read::requires_current_projection(state),
        )
        .await?;
    }
    let checkpoint = canonical_checkpoint_bytes(store, state).await?;
    let predecessor = capture_hash_predecessor(store).await?;
    let dir = store.handle().as_ref();
    delete_conversation_migration_file(dir, CONVERSATION_MIGRATION_TEMP_FILE).await?;
    let temp_file = create_managed_file(dir, CONVERSATION_MIGRATION_TEMP_FILE).await?;
    let instance = reserve_publication_instance(store).await?;
    let writer = write_conversation_archive_with_predecessor(
        temp_file,
        state,
        instance,
        checkpoint.as_deref(),
        predecessor.as_ref(),
        physical,
        &images,
    )
    .await?;
    drop(writer);
    rename_migration_file(dir, CONVERSATION_MIGRATION_TEMP_FILE, EVENTS_FILE).await?;
    sync_dir(dir).await?;
    let event_file = open_managed_file(dir, EVENTS_FILE, OpenMode::Writable).await?;
    ConversationWriter::open(event_file)
        .await
        .map_err(ConversationStorageError::from)
}

async fn write_conversation_archive(
    file: Box<dyn trogonai_harness_host::PrivateFileHandle>,
    state: &DurableSessionState,
    instance: NonZeroU64,
    checkpoint: Option<&str>,
) -> Result<ConversationWriter, ConversationStorageError> {
    write_conversation_archive_with_predecessor(
        file,
        state,
        instance,
        checkpoint,
        None,
        None,
        &crate::logical_read::ImageBindings::new(),
    )
    .await
}

async fn write_conversation_archive_with_predecessor(
    file: Box<dyn trogonai_harness_host::PrivateFileHandle>,
    state: &DurableSessionState,
    instance: NonZeroU64,
    checkpoint: Option<&str>,
    predecessor: Option<&crate::canonical_checkpoint::Predecessor>,
    physical: Option<&crate::durable_state::DurableHistory>,
    images: &crate::logical_read::ImageBindings,
) -> Result<ConversationWriter, ConversationStorageError> {
    let totals = crate::conversation_event::CompatibilityUsageTotals::from_state(state)
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut writer = ConversationWriter::open(file).await?;
    for reply in state.reply_usage.receipts() {
        writer
            .append(
                state.updated_at.as_millis(),
                crate::conversation_event::ConversationEvent::ReplyUsage(reply.clone()),
            )
            .await?;
    }
    // A rewritten archive carries the contract forward, or compaction would
    // release the session from it and refund every claim it had spent.
    if let Some(record) = state.task_contract.current() {
        writer
            .append(
                state.updated_at.as_millis(),
                crate::conversation_event::ConversationEvent::TaskContract(Box::new(record.clone())),
            )
            .await?;
    }
    let context_start = state.history.context_start();
    for (index, turn) in state.history.turns().iter().enumerate() {
        if let HistoryTurn::CompactedSummary(summary) = turn {
            let coverage = if index > 0 && index == context_start {
                writer
                    .context_coverage(
                        trogonai_harness_types::history::ContextHistoryCut {
                            turns: summary.removed_turn_count,
                            tool_steps: 0,
                            steering: 0,
                            external_observations: 0,
                        },
                        &[],
                    )
                    .await?
            } else {
                writer.latest_checkpoint_coverage()
            };
            writer
                .append(
                    state.updated_at.as_millis(),
                    crate::conversation_event::ConversationEvent::ContextCheckpoint(
                        crate::conversation_event::ConversationCheckpoint {
                            covers_through_seq: coverage,
                            summary: summary.summary.clone(),
                        },
                    ),
                )
                .await?;
        } else {
            if let Some(physical) = physical {
                let stored = physical
                    .turns()
                    .get(index)
                    .ok_or(ConversationStorageError::InvalidMetadata)?;
                writer
                    .append_projected_history_turn(state.updated_at.as_millis(), turn, stored, images)
                    .await?;
            } else {
                writer.append_history_turn(state.updated_at.as_millis(), turn).await?;
            }
        }
    }
    // The snapshot's adoption belongs to the current context, after its last checkpoint.
    if let Some(record) = state.adopted_transcript.current() {
        writer
            .append(
                state.updated_at.as_millis(),
                crate::conversation_event::ConversationEvent::TranscriptAdopted(Box::new(record.clone())),
            )
            .await?;
    }
    let reported = state.reply_usage.total();
    if totals.input_tokens != reported.input_tokens.unwrap_or(0)
        || totals.output_tokens != reported.output_tokens.unwrap_or(0)
    {
        writer
            .append_with_usage_totals(
                state.updated_at.as_millis(),
                crate::conversation_event::ConversationEvent::ComponentPublication,
                Some(totals),
            )
            .await?;
    }
    writer
        .append_canonical_checkpoint_with_predecessor(state, instance, checkpoint, predecessor)
        .await?;
    Ok(writer)
}

/// Imports a validated legacy snapshot into the conversation format.
#[allow(clippy::too_many_arguments)]
pub async fn import_legacy_snapshot_state(
    writable: WritableSessionDir,
    state: DurableSessionState,
    source_schema_version: u8,
    source_bytes: u64,
    source_generation: Option<EventIdentifier>,
    sessions_display_root: &std::path::Path,
    entropy: &dyn Entropy,
    tracer: &Tracer,
) -> Result<crate::loaded_writable::LoadedWritableSession, ConversationStorageError> {
    let length = if source_schema_version == 3 {
        SourceLength::OpenedOnItsOwn
    } else {
        SourceLength::AskedForByName
    };
    let admitted = admit_metadata(writable.store(), length).await?;
    import_legacy_snapshot_state_admitted(
        writable,
        state,
        LegacyImportSource {
            schema_version: source_schema_version,
            bytes: source_bytes,
            generation: source_generation,
            raw_workspace: None,
        },
        admitted,
        sessions_display_root,
        entropy,
        tracer,
    )
    .await
}

pub(crate) struct LegacyImportSource {
    pub(crate) schema_version: u8,
    pub(crate) bytes: u64,
    pub(crate) generation: Option<EventIdentifier>,
    pub(crate) raw_workspace: Option<crate::layout::WorkspaceRoot>,
}

pub(crate) async fn import_legacy_snapshot_state_admitted(
    writable: WritableSessionDir,
    mut state: DurableSessionState,
    source: LegacyImportSource,
    admitted: AdmittedMetadata,
    sessions_display_root: &std::path::Path,
    entropy: &dyn Entropy,
    tracer: &Tracer,
) -> Result<crate::loaded_writable::LoadedWritableSession, ConversationStorageError> {
    let LegacyImportSource {
        schema_version: source_schema_version,
        bytes: source_bytes,
        generation: source_generation,
        raw_workspace,
    } = source;
    let length = admitted.length;
    crate::conversation_import::preflight(&writable).await?;
    if state.id != *writable.session_id() {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    admitted.verify(writable.store()).await?;
    if let Some(text) = admitted.text() {
        validate_metadata_original(text, writable.session_id().as_str())?;
    }
    next_publication_instance_for_manifest(writable.store(), &admitted.manifest).await?;
    if state.permission_state.schema_version()
        != trogonai_harness_permissions::session_state::SessionPermissions::new().schema_version()
    {
        state.permission_state =
            migrate_v1_to_v2(state.permission_state).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    }
    if state.archive_legacy_recovery() {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "legacy recovery archived session_id={} reason=unverifiable_route_authority",
            state.id.as_str()
        );
    }
    let discarded = discard_empty_legacy_file_evidence(state.history.turns_mut());
    if discarded > 0 {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "legacy import discarded file evidence count={discarded} reason=empty_path"
        );
    }
    project_conversation_snapshot_locators(state.history.turns_mut());

    // The event log keeps every result whole. Only the snapshots before it
    // may have cut one short without saying so.
    let completeness_unknown = u64::from(source_schema_version) < crate::constants::EVENT_LOG_SCHEMA_VERSION;
    if let Some(workspace) = raw_workspace.as_ref() {
        admit_raw_migration_state(writable.store(), &state, workspace, completeness_unknown).await?;
    }

    let store = writable.store().clone();
    let dir = store.handle().as_ref();
    let mut intent = crate::conversation_import::begin(&writable, &admitted).await?;
    let staged = (async {
        let display_path = layout::session_dir(sessions_display_root, writable.session_id());
        let mut capability = SessionChildCapability::init(
            Arc::clone(store.handle()),
            display_path.to_string_lossy(),
            Mode::Writable,
        )
        .await
        .map_err(ExternalizationError::Store)?;
        externalize_conversation_results(&mut state, &mut capability, completeness_unknown).await?;

        let temp_file = create_managed_file(dir, CONVERSATION_MIGRATION_TEMP_FILE).await?;
        let checkpoint = canonical_checkpoint_bytes(&store, &state).await?;
        let instance = reserve_publication_instance_for_manifest(&store, &admitted.manifest).await?;
        let writer = write_conversation_archive(temp_file, &state, instance, checkpoint.as_deref()).await?;
        let conversation_seq = writer.last_seq();
        drop(writer);
        write_conversation_control_state_for_publication(
            &store,
            &state,
            conversation_seq,
            MetadataPublication::MigrationStaging,
            Some(&mut intent),
        )
        .await?;
        let display = DisplayMetadata::derive_from_history(state.history.turns());
        let title = match display {
            DisplayMetadata::Present { title, .. } => Some(title),
            DisplayMetadata::Missing => None,
        };
        let mut metadata = metadata_from_state(&state, title);
        metadata.schema_version = metadata
            .schema_version
            .max(crate::session_metadata::CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION);
        let metadata_bytes = encode_session_metadata(&metadata)?;

        crate::conversation_import::ready(&store, &mut intent).await?;
        crate::conversation_import::write_control(
            &store,
            &mut intent,
            crate::conversation_import::Control::Metadata,
            crate::conversation_import::ControlStage::Staging,
            Some(metadata_bytes.as_bytes()),
        )
        .await?;
        crate::conversation_import::stage_old_archive(&store, &intent).await?;
        crate::conversation_import::audit_old_sentinel(&store).await?;
        rename_migration_file(dir, CONVERSATION_MIGRATION_TEMP_FILE, EVENTS_FILE).await?;
        sync_dir(dir).await?;
        write_conversation_control_state_for_publication(
            &store,
            &state,
            conversation_seq,
            MetadataPublication::Live,
            Some(&mut intent),
        )
        .await?;
        write_conversation_metadata_for_import(&store, &state, Some(&mut intent)).await?;
        Ok::<_, ConversationStorageError>((capability, conversation_seq))
    })
    .await;
    let (capability, _conversation_seq) = match staged {
        Ok(value) => value,
        Err(error) => {
            if let Err(cleanup) = crate::conversation_import::recover(&writable, length).await {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "event=conversation_import_rollback_failed err={cleanup}"
                );
            }
            return Err(error);
        }
    };
    // An error can follow visible phase replacement. Recovery rereads that phase.
    crate::conversation_import::commit(&store, intent).await?;
    let hydrated = load_conversation_state_if_present(&store, &state.id)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    state.history = hydrated.history;

    let event_file = open_managed_file(dir, EVENTS_FILE, OpenMode::Writable).await?;
    let conversation_writer = ConversationWriter::open(event_file).await?;
    delete_legacy_conversation_files(&store, &state.id, source_generation, tracer).await;

    let position = CommitPosition {
        log_generation: EventIdentifier::generate(entropy),
        through_seq: NonZeroU64::new(conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN),
        through_event_id: EventIdentifier::generate(entropy),
        through_event_log_bytes: NonZeroU64::new(conversation_writer.committed_bytes()).unwrap_or(NonZeroU64::MIN),
    };

    Ok(crate::loaded_writable::LoadedWritableSession::imported(
        writable,
        state,
        conversation_writer,
        position,
        capability,
        crate::writable::MigrationSource {
            schema_version: source_schema_version,
            bytes: source_bytes,
        },
    ))
}

async fn delete_legacy_conversation_files(
    store: &PrivateStore,
    session_id: &SessionId,
    source_generation: Option<EventIdentifier>,
    tracer: &Tracer,
) {
    let names = [
        CONVERSATION_MIGRATION_BACKUP_FILE,
        "session.legacy.json",
        "authority.json",
        "authority.pending.json",
        "publication.pending.json",
        "checkpoint.json",
        "commit.lock",
        crate::display_metadata::SIDECAR_FILE,
        "resume-view.bin",
    ];
    for name in names {
        if let Err(error) = delete_conversation_migration_file(store.handle().as_ref(), name).await {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=legacy_session_cleanup_failed session={} err={error}",
                session_id.as_str()
            );
        }
    }
    if let Some(generation) = source_generation {
        let watermark = crate::log_markers::watermark_name(generation);
        let _ = delete_conversation_migration_file(store.handle().as_ref(), &watermark).await;
    }
    let _ = sync_dir(store.handle().as_ref()).await;
}

async fn delete_conversation_migration_file(
    dir: &dyn PrivateDirHandle,
    name: &str,
) -> Result<(), ConversationStorageError> {
    let leaf = managed_leaf(name).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    match dir.remove_child(&leaf).await {
        Ok(()) | Err(HostFailureError::NotFound) => Ok(()),
        Err(failure) => Err(ConversationStorageError::Durable(DurableError::NotWritten(failure))),
    }
}

async fn rename_migration_file(
    dir: &dyn PrivateDirHandle,
    from: &str,
    to: &str,
) -> Result<(), ConversationStorageError> {
    let from_leaf = managed_leaf(from).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let to_leaf = managed_leaf(to).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    dir.rename_child(&from_leaf, &to_leaf)
        .await
        .map_err(|failure| ConversationStorageError::Durable(DurableError::NotWritten(failure)))
}

/// Reads a schema-v3 log and converts it to the conversation format.
pub async fn migrate_schema_v3_locked(
    import: SchemaV3Import,
    writable: WritableSessionDir,
    sessions_display_root: &std::path::Path,
    entropy: &dyn Entropy,
    tracer: &Tracer,
) -> Result<crate::loaded_writable::LoadedWritableSession, ConversationStorageError> {
    let source_bytes = import.source_bytes;
    let generation = import.generation;
    import_legacy_snapshot_state(
        writable,
        import.take_state(),
        3,
        source_bytes,
        Some(generation),
        sessions_display_root,
        entropy,
        tracer,
    )
    .await
}

pub(crate) async fn migrate_schema_v3_raw_locked(
    import: SchemaV3Import,
    writable: WritableSessionDir,
    workspace: &crate::layout::WorkspaceRoot,
    sessions_display_root: &std::path::Path,
    entropy: &dyn Entropy,
    tracer: &Tracer,
) -> Result<crate::loaded_writable::LoadedWritableSession, ConversationStorageError> {
    let admitted = admit_metadata(writable.store(), SourceLength::OpenedOnItsOwn).await?;
    let source = LegacyImportSource {
        schema_version: 3,
        bytes: import.source_bytes,
        generation: Some(import.generation),
        raw_workspace: Some(workspace.clone()),
    };
    import_legacy_snapshot_state_admitted(
        writable,
        import.take_state(),
        source,
        admitted,
        sessions_display_root,
        entropy,
        tracer,
    )
    .await
}

fn add_raw_materialization_bytes(total: &mut usize, bytes: usize) -> Result<(), ConversationStorageError> {
    *total = total
        .checked_add(bytes)
        .filter(|total| *total <= crate::store_types::MAX_SESSION_BYTES)
        .ok_or(ConversationStorageError::RawStateTooLarge)?;
    Ok(())
}

pub(crate) async fn admit_raw_result_bodies(
    store: &PrivateStore,
    history: &[HistoryTurn],
    checkpoint: Option<&RecoveryCheckpoint>,
) -> Result<(), ConversationStorageError> {
    let mut total = 0usize;
    let mut image_handles = Vec::new();
    for execution in history
        .iter()
        .filter_map(HistoryTurn::execution)
        .chain(checkpoint.map(|checkpoint| &checkpoint.execution))
    {
        for result in execution.tool_steps.iter().flat_map(|step| &step.tool_results) {
            let bytes = match result.memory.output().handle() {
                Some(handle) if result.memory.was_truncated() => format_stored_result_output(
                    handle,
                    result.memory.output().preview().unwrap_or(&result.output),
                    result.memory.stored_output_bytes(),
                )
                .len()
                .max(result.output.len()),
                Some(_) => result.memory.stored_output_bytes().max(result.output.len()),
                None => result.output.len(),
            };
            add_raw_materialization_bytes(&mut total, bytes)?;
            for image in result.memory.images() {
                add_raw_materialization_bytes(&mut total, image.data.len())?;
            }
            if result.memory.images().is_empty()
                && let Some(handle) = result.memory.image_handle()
            {
                image_handles.push(handle);
            }
        }
    }
    if image_handles.is_empty() {
        return Ok(());
    }
    let mut capability = SessionChildCapability::init(store.handle().clone(), ".".to_owned(), Mode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    for handle in image_handles {
        let name = ManagedName::new(handle).map_err(|_| ConversationStorageError::InvalidMetadata)?;
        let stat = capability
            .stat_entry(ManagedChildKind::ToolResults, &name)
            .await
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        let bytes = usize::try_from(stat.size).map_err(|_| ConversationStorageError::RawStateTooLarge)?;
        add_raw_materialization_bytes(&mut total, bytes)?;
    }
    Ok(())
}

async fn admit_raw_migration_state(
    store: &PrivateStore,
    state: &DurableSessionState,
    workspace: &crate::layout::WorkspaceRoot,
    completeness_unknown: bool,
) -> Result<(), ConversationStorageError> {
    admit_raw_result_bodies(store, state.history.turns(), state.recovery_checkpoint.as_ref()).await?;
    let mut planned = state.clone();
    restore_context_result_bodies_bounded(store, planned.history.turns_mut(), true).await?;
    if let Some(checkpoint) = &mut planned.recovery_checkpoint {
        restore_execution_result_bodies_bounded(store, &mut checkpoint.execution, true, &[]).await?;
    }
    crate::execution_externalization::plan_raw_migration_results(&mut planned, completeness_unknown)?;
    admit_raw_resume_encoding(&planned, workspace)
}

pub(crate) fn admit_raw_conversation_resume_encoding(
    state: &DurableSessionState,
    workspace: &crate::layout::WorkspaceRoot,
) -> Result<(), ConversationStorageError> {
    let mut planned = state.clone();
    if planned
        .recovery_checkpoint
        .as_ref()
        .is_some_and(|checkpoint| checkpoint.cause == ModelRecoveryCause::CompactionPrepared)
    {
        let checkpoint = planned
            .recovery_checkpoint
            .take()
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        let mut turn = checkpoint.interrupted_turn();
        crate::execution_externalization::plan_raw_resumed_turn(&mut turn)?;
        planned.history.push(turn);
        planned.last_subagent_work_id = latest_conversation_work_id_from_history(planned.history.turns());
    }
    admit_raw_resume_encoding(&planned, workspace)
}

pub(crate) fn admit_raw_resume_encoding(
    state: &DurableSessionState,
    workspace: &crate::layout::WorkspaceRoot,
) -> Result<(), ConversationStorageError> {
    let mut planned = state.clone();
    if &planned.workspace_root != workspace {
        planned.workspace_root = workspace.clone();
        planned.updated_at = UnixMillis::new(i64::MAX);
    }
    let schema = trogonai_harness_permissions::session_state::SessionPermissions::new().schema_version();
    if planned.permission_state.schema_version() != schema
        && let Ok(migrated) = migrate_v1_to_v2(planned.permission_state.clone())
    {
        planned.permission_state = migrated;
    }
    let mut encoded = String::new();
    crate::durable_state_codec::encode_state(&mut encoded, &planned)
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if encoded.len() > crate::store_types::MAX_SESSION_BYTES {
        return Err(ConversationStorageError::RawStateTooLarge);
    }
    Ok(())
}

async fn restore_context_result_bodies_bounded(
    store: &PrivateStore,
    history: &mut [HistoryTurn],
    raw: bool,
) -> Result<(), ConversationStorageError> {
    restore_context_result_bodies_except(store, history, raw, &[]).await
}

async fn restore_context_result_bodies_except(
    store: &PrivateStore,
    history: &mut [HistoryTurn],
    raw: bool,
    exact: &[(usize, usize, usize)],
) -> Result<(), ConversationStorageError> {
    for (turn_index, turn) in history.iter_mut().enumerate() {
        let execution = match turn {
            HistoryTurn::Assistant(entry) => &mut entry.execution,
            HistoryTurn::Interrupted(entry) => &mut entry.execution,
            HistoryTurn::CompactedSummary(_) => continue,
        };
        let positions: Vec<_> = exact
            .iter()
            .filter(|(turn, _, _)| *turn == turn_index)
            .map(|(_, step, result)| (*step, *result))
            .collect();
        restore_execution_result_bodies_bounded(store, execution, raw, &positions).await?;
    }
    Ok(())
}

async fn restore_execution_result_bodies_bounded(
    store: &PrivateStore,
    execution: &mut ExecutionMemory,
    raw: bool,
    exact: &[(usize, usize)],
) -> Result<(), ConversationStorageError> {
    let mut capability: Option<SessionChildCapability> = None;
    for (step_index, step) in execution.tool_steps.iter_mut().enumerate() {
        for (result_index, result) in step.tool_results.iter_mut().enumerate() {
            if exact.contains(&(step_index, result_index)) {
                continue;
            }
            if let Some(handle) = result.memory.output().handle().map(str::to_owned)
                && (result.memory.was_truncated() || result.output.len() != result.memory.stored_output_bytes())
            {
                let preview = result.memory.output().preview().unwrap_or(result.output.as_str());
                let body = if result.memory.was_truncated() {
                    format_stored_result_output(&handle, preview, result.memory.stored_output_bytes())
                } else {
                    match read_stored_result_body(
                        store,
                        &mut capability,
                        &handle,
                        result.memory.stored_output_bytes(),
                        raw,
                    )
                    .await
                    {
                        Ok(body) => body,
                        Err(error) => {
                            trace_log!(
                                Tracer::disabled(),
                                TRACE_SCOPE,
                                "event=context_result_unavailable handle={handle} err={error:?}; marking content unavailable"
                            );
                            UNAVAILABLE_RESULT.to_owned()
                        }
                    }
                };
                let unavailable = body == UNAVAILABLE_RESULT;
                result.output = body;
                if unavailable {
                    result.memory = result
                        .memory
                        .clone()
                        .marking_truncated()
                        .stored(handle, result.output.clone());
                }
            }

            if result.memory.images().is_empty()
                && let Some(handle) = result.memory.image_handle().map(str::to_owned)
            {
                match read_stored_tool_images(store, &mut capability, &handle, raw).await {
                    Ok(images) => result.memory = result.memory.clone().carrying(images),
                    Err(error) => {
                        trace_log!(
                            Tracer::disabled(),
                            TRACE_SCOPE,
                            "event=context_tool_images_unavailable handle={handle} err={error:?}; retaining image handle"
                        );
                        let cause = match error {
                            ChildStoreError::NotFound => Some(ImageUnavailableCause::Missing),
                            ChildStoreError::Corrupt => Some(ImageUnavailableCause::Corrupt),
                            _ => None,
                        };
                        result.memory = result.memory.clone().marking_images_unavailable_because(cause);
                    }
                }
            }
        }
    }
    Ok(())
}

/// The read-only capability stored artifacts are read through, opened the first time one is read.
async fn read_capability<'a>(
    store: &PrivateStore,
    capability: &'a mut Option<SessionChildCapability>,
) -> Result<&'a mut SessionChildCapability, ChildStoreError> {
    let opened = match capability.take() {
        Some(opened) => opened,
        None => SessionChildCapability::init(store.handle().clone(), ".".to_owned(), Mode::ReadOnly).await?,
    };
    Ok(capability.insert(opened))
}

async fn read_stored_tool_images(
    store: &PrivateStore,
    capability: &mut Option<SessionChildCapability>,
    handle: &str,
    raw: bool,
) -> Result<Vec<trogonai_harness_types::ToolImage>, ChildStoreError> {
    if raw {
        crate::execution_externalization::load_externalized_tool_images_bounded(
            read_capability(store, capability).await?,
            handle,
            crate::store_types::MAX_SESSION_BYTES,
        )
        .await
    } else {
        load_externalized_tool_images(read_capability(store, capability).await?, handle).await
    }
}

pub(crate) fn format_stored_result_output(handle: &str, preview: &str, stored_bytes: usize) -> String {
    format!(
        "<tool_result_preview handle=\"{handle}\" stored_bytes=\"{stored_bytes}\">\n\
         {preview}\n\
         </tool_result_preview>\n\
         <tool_result_handle>{handle}</tool_result_handle>\n\
         Full result is stored outside session JSON. \
         Use read_tool_result with this handle to inspect a byte range or literal query."
    )
}

async fn read_stored_result_body(
    store: &PrivateStore,
    capability: &mut Option<SessionChildCapability>,
    handle: &str,
    stored_bytes: usize,
    raw: bool,
) -> Result<String, ChildStoreError> {
    let capability = read_capability(store, capability).await?;
    let name = ManagedName::new(handle)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await?;
    let limit = if raw {
        stored_bytes.min(crate::store_types::MAX_SESSION_BYTES)
    } else {
        stored_bytes
    };
    let bytes = file.read_to_end(limit).await?;
    if bytes.len() != stored_bytes {
        return Err(ChildStoreError::NotFound);
    }
    String::from_utf8(bytes).map_err(|_| ChildStoreError::NotFound)
}

/// Loads durable state from a validated conversation recovery boundary.
pub async fn load_conversation_recovery_state(
    store: &PrivateStore,
    session_id: &SessionId,
    boundary: ConversationRecoveryBoundary,
) -> Result<DurableSessionState, ConversationStorageError> {
    if read_conversation_metadata(store)
        .await?
        .is_some_and(|metadata| metadata.needs_logical_reader())
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let mut state = load_conversation_state_at_boundary(store, session_id, Some(boundary), None)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    let dir = store.handle().as_ref();
    let stat = event_file_stat(dir, EVENTS_FILE)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let file = open_session_file(dir, EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    let bytes = file
        .read_all(usize::try_from(stat.size).unwrap_or(usize::MAX))
        .await
        .map_err(|failure| ConversationStorageError::Durable(DurableError::Host(failure)))?;
    let text = String::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let archive = load_conversation_archive_from_text(&text, boundary.bytes, boundary.turn_open)
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let context_start = latest_checkpoint_history_index(&archive);
    state.history = crate::durable_state::DurableHistory::restored(archive, context_start)
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    state.recovery_checkpoint = None;
    Ok(state)
}

#[cfg(test)]
#[path = "conversation_storage_recovery_checkpoint_tests.rs"]
mod recovery_checkpoint_tests;

#[cfg(test)]
#[path = "conversation_storage_publication_range_tests.rs"]
mod publication_range_tests;
