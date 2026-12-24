use crate::constants::BACKUP;
use crate::constants::CONTROLS;
use crate::constants::INTENT;
use crate::constants::INTENT_MAX_BYTES;
use crate::constants::METADATA_PREIMAGE;
use crate::constants::PERMISSIONS_PREIMAGE;
use crate::constants::RECOVERY_PREIMAGE;
use crate::constants::WRITE_RESOURCE;
use serde::{Deserialize, Serialize};
use trogonai_harness_host::private_state::DurableError;
use trogonai_harness_host::{Mode, Opened, PrivateStore};
use trogonai_harness_types::{ContentHash, ContentHasher};

use crate::authority::{open_session_file, read_optional_session_file};
use crate::conversation_storage::{
    AdmittedMetadata, ConversationStorageError, journal_publication, read_conversation_metadata,
    read_conversation_metadata_with_source_length, validate_import_metadata_preimage,
};

#[path = "conversation_import_original.rs"]
mod original;
#[path = "conversation_import_wire.rs"]
mod wire;
use crate::log::{WritableSessionDir, entry_exists, managed_leaf, sync_dir};
use crate::log_markers::{
    AUTHORITY_FILE, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES, AUTHORITY_MAX_BYTES, EVENTS_FILE, MANIFEST_FILE,
    OpenMode, PUBLICATION_INTENT_FILE,
};
use crate::migration::SourceLength;
use crate::session_metadata::{
    CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION, CONVERSATION_MIGRATION_BACKUP_FILE, CONVERSATION_MIGRATION_TEMP_FILE,
    MAX_PERMISSION_STATE_BYTES, MAX_RECOVERY_CHECKPOINT_BYTES, MAX_SESSION_METADATA_BYTES, PERMISSION_STATE_FILE,
    RECOVERY_CHECKPOINT_FILE,
};
use wire::OriginalMetadata;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Protocol {
    #[serde(rename = "canonical_checkpoint_import_controls_resources_v3")]
    CanonicalCheckpointImportControlsResourcesV3,
    #[serde(rename = "canonical_checkpoint_import_controls_resources_v4")]
    CanonicalCheckpointImportControlsResourcesV4,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Capturing,
    Preparing,
    Rollback,
    Restored,
    Committed,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchiveWitness {
    bytes: u64,
    checksum: ContentHash,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum FileImage {
    Absent,
    Present(ArchiveWitness),
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum StagingOwnership {
    Unclaimed,
    Reserved,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ControlPreimage {
    original: FileImage,
    staging: Option<FileImage>,
    live: Option<FileImage>,
}
impl ControlPreimage {
    fn untouched(original: FileImage) -> Self {
        Self {
            original,
            staging: None,
            live: None,
        }
    }
    fn owns(self, image: FileImage) -> bool {
        image == self.original || self.staging == Some(image) || self.live == Some(image)
    }
    fn final_image(self) -> FileImage {
        self.live.or(self.staging).unwrap_or(self.original)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Control {
    Metadata,
    Permissions,
    Recovery,
}
impl Control {
    fn name(self) -> &'static str {
        match self {
            Self::Metadata => MANIFEST_FILE,
            Self::Permissions => PERMISSION_STATE_FILE,
            Self::Recovery => RECOVERY_CHECKPOINT_FILE,
        }
    }
    fn preimage(self) -> Option<&'static str> {
        match self {
            Self::Metadata => None,
            Self::Permissions => Some(PERMISSIONS_PREIMAGE),
            Self::Recovery => Some(RECOVERY_PREIMAGE),
        }
    }
    fn cap(self) -> usize {
        match self {
            Self::Metadata => MAX_SESSION_METADATA_BYTES,
            Self::Permissions => MAX_PERMISSION_STATE_BYTES + 256,
            Self::Recovery => MAX_RECOVERY_CHECKPOINT_BYTES + 1024,
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ResourceTarget {
    MetadataPreimage,
    PermissionsPreimage,
    RecoveryPreimage,
    Metadata,
    Permissions,
    Recovery,
}
impl ResourceTarget {
    fn control(self) -> Control {
        match self {
            Self::PermissionsPreimage | Self::Permissions => Control::Permissions,
            Self::RecoveryPreimage | Self::Recovery => Control::Recovery,
            Self::MetadataPreimage | Self::Metadata => Control::Metadata,
        }
    }
    fn is_preimage(self) -> bool {
        matches!(
            self,
            Self::MetadataPreimage | Self::PermissionsPreimage | Self::RecoveryPreimage
        )
    }
    fn name(self) -> &'static str {
        match self {
            Self::MetadataPreimage => METADATA_PREIMAGE,
            Self::PermissionsPreimage => PERMISSIONS_PREIMAGE,
            Self::RecoveryPreimage => RECOVERY_PREIMAGE,
            Self::Metadata | Self::Permissions | Self::Recovery => self.control().name(),
        }
    }
    fn original_restore(control: Control) -> Self {
        match control {
            Control::Metadata => Self::Metadata,
            Control::Permissions => Self::Permissions,
            Control::Recovery => Self::Recovery,
        }
    }
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WriteResource {
    target: ResourceTarget,
    expected: ArchiveWitness,
}

#[derive(Clone, Copy)]
pub(super) enum ControlStage {
    Staging,
    Live,
}

#[derive(Clone, Copy)]
enum ControlSelection {
    Owned,
    Original,
    Final,
}

pub(super) struct ImportIntent {
    protocol: Protocol,
    session_id: String,
    phase: Phase,
    previous_metadata: Option<String>,
    original_metadata: Option<OriginalMetadata>,
    old_archive: Option<ArchiveWitness>,
    new_archive: Option<ArchiveWitness>,
    staging_ownership: StagingOwnership,
    metadata: ControlPreimage,
    permissions: ControlPreimage,
    recovery: ControlPreimage,
    resource: Option<WriteResource>,
}
impl ImportIntent {
    fn external_metadata(&self) -> bool {
        self.protocol == Protocol::CanonicalCheckpointImportControlsResourcesV4
    }
    fn control(&self, control: Control) -> ControlPreimage {
        match control {
            Control::Metadata => self.metadata,
            Control::Permissions => self.permissions,
            Control::Recovery => self.recovery,
        }
    }
    fn control_mut(&mut self, control: Control) -> &mut ControlPreimage {
        match control {
            Control::Metadata => &mut self.metadata,
            Control::Permissions => &mut self.permissions,
            Control::Recovery => &mut self.recovery,
        }
    }
}

pub(super) async fn audit_old_sentinel(store: &PrivateStore) -> Result<(), ConversationStorageError> {
    for name in [CONVERSATION_MIGRATION_BACKUP_FILE, "session.v3.backup"] {
        if entry_exists(store.handle().as_ref(), name).await? {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    Ok(())
}
pub(super) async fn needed(store: &PrivateStore) -> Result<bool, ConversationStorageError> {
    for name in [
        INTENT,
        BACKUP,
        PERMISSIONS_PREIMAGE,
        RECOVERY_PREIMAGE,
        METADATA_PREIMAGE,
        WRITE_RESOURCE,
    ] {
        if entry_exists(store.handle().as_ref(), name).await? {
            return Ok(true);
        }
    }
    Ok(read_initial_fence(store).await?.is_some())
}
pub(super) async fn require_settled(store: &PrivateStore) -> Result<(), ConversationStorageError> {
    if needed(store).await? {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(())
}
async fn require_no_publication_intent(store: &PrivateStore) -> Result<(), ConversationStorageError> {
    for name in [PUBLICATION_INTENT_FILE, "publication.pending.json"] {
        if entry_exists(store.handle().as_ref(), name).await? {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    Ok(())
}
pub(super) async fn preflight(writable: &WritableSessionDir) -> Result<(), ConversationStorageError> {
    if writable.is_parked() {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let store = writable.store();
    audit_old_sentinel(store).await?;
    require_settled(store).await?;
    require_no_publication_intent(store).await?;
    for name in [AUTHORITY_INTENT_FILE, CONVERSATION_MIGRATION_TEMP_FILE] {
        if entry_exists(store.handle().as_ref(), name).await? {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    Ok(())
}

fn bytes_image(bytes: Option<&[u8]>) -> FileImage {
    match bytes {
        None => FileImage::Absent,
        Some(bytes) => {
            let mut hash = ContentHasher::new();
            hash.update(bytes);
            FileImage::Present(ArchiveWitness {
                bytes: bytes.len() as u64,
                checksum: hash.finish(),
            })
        }
    }
}
async fn witness_limited(
    store: &PrivateStore,
    name: &str,
    cap: Option<usize>,
) -> Result<Option<ArchiveWitness>, ConversationStorageError> {
    let dir = store.handle().as_ref();
    let Some(file) = open_session_file(dir, name, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)?
    else {
        return Ok(None);
    };
    let stat = file.stat().await.map_err(DurableError::Host)?;
    if !stat.is_lone_file() || cap.is_some_and(|cap| stat.size > cap as u64) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let mut hasher = ContentHasher::new();
    let mut offset = 0_u64;
    while offset < stat.size {
        let limit = usize::try_from((stat.size - offset).min(64 * 1024))
            .map_err(|_| ConversationStorageError::MigrationIncomplete)?;
        let bytes = file.read_range(offset, limit).await.map_err(DurableError::Host)?;
        if bytes.is_empty() || bytes.len() > limit {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        offset = offset
            .checked_add(bytes.len() as u64)
            .ok_or(ConversationStorageError::MigrationIncomplete)?;
        hasher.update(&bytes);
    }
    if file.stat().await.map_err(DurableError::Host)? != stat
        || dir
            .stat_child(&managed_leaf(name).map_err(|_| ConversationStorageError::InvalidMetadata)?)
            .await
            .map_err(DurableError::Host)?
            != Some(stat)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(Some(ArchiveWitness {
        bytes: stat.size,
        checksum: hasher.finish(),
    }))
}
async fn witness(store: &PrivateStore, name: &str) -> Result<Option<ArchiveWitness>, ConversationStorageError> {
    witness_limited(store, name, None).await
}
async fn image(store: &PrivateStore, control: Control) -> Result<FileImage, ConversationStorageError> {
    Ok(witness_limited(store, control.name(), Some(control.cap()))
        .await?
        .map_or(FileImage::Absent, FileImage::Present))
}
async fn read_bytes(store: &PrivateStore, name: &str, cap: usize) -> Result<Option<Vec<u8>>, ConversationStorageError> {
    read_optional_session_file(store.handle().as_ref(), name, cap)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)
}
fn legacy_reader_fence(intent: &ImportIntent) -> Result<Vec<u8>, ConversationStorageError> {
    #[derive(Serialize)]
    struct ReaderFence<'a> {
        schema_version: u8,
        storage_format: &'static str,
        session_id: &'a str,
    }
    let bytes = serde_json::to_vec(&ReaderFence {
        schema_version: 2,
        storage_format: "conversation_import_v7",
        session_id: &intent.session_id,
    })
    .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if bytes.len() > AUTHORITY_INTENT_MAX_BYTES {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    Ok(bytes)
}
#[derive(Clone, Copy, Deserialize, Serialize)]
enum InitialFenceFormat {
    #[serde(rename = "conversation_import_v7_first_effect_v1")]
    FirstEffectV1,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum InitialFencePhase {
    #[serde(rename = "initializing")]
    Initializing,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InitialFence {
    schema_version: u8,
    storage_format: InitialFenceFormat,
    session_id: String,
    phase: InitialFencePhase,
    old_archive: FileImage,
    metadata: FileImage,
    permissions: FileImage,
    recovery: FileImage,
    authority: FileImage,
    publication_counter: FileImage,
}

impl InitialFence {
    fn from_intent(intent: &ImportIntent, authority: FileImage, publication_counter: FileImage) -> Self {
        Self {
            schema_version: 2,
            storage_format: InitialFenceFormat::FirstEffectV1,
            session_id: intent.session_id.clone(),
            phase: InitialFencePhase::Initializing,
            old_archive: intent.old_archive.map_or(FileImage::Absent, FileImage::Present),
            metadata: intent.metadata.original,
            permissions: intent.permissions.original,
            recovery: intent.recovery.original,
            authority,
            publication_counter,
        }
    }

    fn matches_intent(&self, intent: &ImportIntent) -> bool {
        self.session_id == intent.session_id
            && self.old_archive == intent.old_archive.map_or(FileImage::Absent, FileImage::Present)
            && self.metadata == intent.metadata.original
            && self.permissions == intent.permissions.original
            && self.recovery == intent.recovery.original
    }
}

fn decode_initial_fence(bytes: &[u8]) -> Result<Option<InitialFence>, ConversationStorageError> {
    if bytes.len() > AUTHORITY_INTENT_MAX_BYTES {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ConversationStorageError::MigrationIncomplete)?;
    crate::canonical_checkpoint::strict_json(text).map_err(|_| ConversationStorageError::MigrationIncomplete)?;
    let fence: InitialFence = match serde_json::from_slice(bytes) {
        Ok(fence) => fence,
        Err(_) if crate::authority::parse_authority_transition(bytes).is_ok() => return Ok(None),
        Err(_) => return Err(ConversationStorageError::MigrationIncomplete),
    };
    if fence.schema_version != 2 {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    for (value, cap) in [
        (fence.permissions, Control::Permissions.cap()),
        (fence.recovery, Control::Recovery.cap()),
        (fence.authority, AUTHORITY_MAX_BYTES),
        (fence.publication_counter, 64),
    ] {
        if matches!(value, FileImage::Present(witness) if witness.bytes > cap as u64) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    Ok(Some(fence))
}

async fn read_initial_fence(store: &PrivateStore) -> Result<Option<InitialFence>, ConversationStorageError> {
    let Some(bytes) = read_bytes(store, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES).await? else {
        return Ok(None);
    };
    decode_initial_fence(&bytes)
}

async fn authority_image(store: &PrivateStore) -> Result<FileImage, ConversationStorageError> {
    Ok(witness_limited(store, AUTHORITY_FILE, Some(AUTHORITY_MAX_BYTES))
        .await?
        .map_or(FileImage::Absent, FileImage::Present))
}

async fn publication_counter_image(store: &PrivateStore) -> Result<FileImage, ConversationStorageError> {
    let bytes = read_bytes(store, "component-publication-instance.json", 64).await?;
    if let Some(bytes) = &bytes {
        serde_json::from_slice::<std::num::NonZeroU64>(bytes)
            .map_err(|_| ConversationStorageError::MigrationIncomplete)?;
    }
    let image = witness_limited(store, "component-publication-instance.json", Some(64))
        .await?
        .map_or(FileImage::Absent, FileImage::Present);
    if bytes_image(bytes.as_deref()) != image {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(image)
}

async fn write_initial_fence(
    store: &PrivateStore,
    intent: &ImportIntent,
    admitted: Option<&AdmittedMetadata>,
) -> Result<(), ConversationStorageError> {
    let fence = InitialFence::from_intent(
        intent,
        authority_image(store).await?,
        publication_counter_image(store).await?,
    );
    let bytes = serde_json::to_vec(&fence).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if bytes.len() > AUTHORITY_INTENT_MAX_BYTES {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    if let Some(admitted) = admitted {
        admitted.verify(store).await?;
    }
    store
        .replace(
            &managed_leaf(AUTHORITY_INTENT_FILE).map_err(|_| ConversationStorageError::InvalidMetadata)?,
            &bytes,
        )
        .await?;
    Ok(())
}

async fn bootstrap_initial_fence(
    writable: &WritableSessionDir,
    fence: InitialFence,
    length: SourceLength,
) -> Result<(), ConversationStorageError> {
    let store = writable.store();
    if fence.session_id != writable.session_id().as_str() {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    audit_old_sentinel(store).await?;
    require_no_publication_intent(store).await?;
    for name in [
        INTENT,
        BACKUP,
        METADATA_PREIMAGE,
        PERMISSIONS_PREIMAGE,
        RECOVERY_PREIMAGE,
        WRITE_RESOURCE,
        CONVERSATION_MIGRATION_TEMP_FILE,
    ] {
        if entry_exists(store.handle().as_ref(), name).await? {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    let admitted = crate::conversation_storage::admit_metadata(store, length).await?;
    if bytes_image(admitted.text().map(str::as_bytes)) != fence.metadata {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if let Some(text) = admitted.text() {
        crate::conversation_storage::validate_metadata_original(text, &fence.session_id)?;
    }
    if witness(store, EVENTS_FILE)
        .await?
        .map_or(FileImage::Absent, FileImage::Present)
        != fence.old_archive
        || image(store, Control::Permissions).await? != fence.permissions
        || image(store, Control::Recovery).await? != fence.recovery
        || authority_image(store).await? != fence.authority
        || publication_counter_image(store).await? != fence.publication_counter
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let intent = ImportIntent {
        protocol: Protocol::CanonicalCheckpointImportControlsResourcesV4,
        session_id: fence.session_id,
        phase: Phase::Capturing,
        previous_metadata: None,
        original_metadata: Some(match fence.metadata {
            FileImage::Absent => OriginalMetadata::Absent,
            FileImage::Present(witness) => OriginalMetadata::External { witness },
        }),
        old_archive: match fence.old_archive {
            FileImage::Absent => None,
            FileImage::Present(witness) => Some(witness),
        },
        new_archive: None,
        staging_ownership: StagingOwnership::Unclaimed,
        metadata: ControlPreimage::untouched(fence.metadata),
        permissions: ControlPreimage::untouched(fence.permissions),
        recovery: ControlPreimage::untouched(fence.recovery),
        resource: None,
    };
    admitted.verify(store).await?;
    write_intent(store, &intent).await
}

async fn write_intent(store: &PrivateStore, intent: &ImportIntent) -> Result<(), ConversationStorageError> {
    let bytes = wire::encode(intent)?;
    if bytes.len() > INTENT_MAX_BYTES {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    store
        .replace(
            &managed_leaf(INTENT).map_err(|_| ConversationStorageError::InvalidMetadata)?,
            &bytes,
        )
        .await?;
    Ok(())
}

fn validate_original_resource(
    intent: &ImportIntent,
    target: ResourceTarget,
    expected: ArchiveWitness,
) -> Result<(), ConversationStorageError> {
    let control = target.control();
    // A forward image has no durable exact-byte source for partial-write recovery.
    if (matches!(target, ResourceTarget::MetadataPreimage) && !intent.external_metadata())
        || (!(intent.external_metadata() && matches!(control, Control::Metadata))
            && expected.bytes > control.cap() as u64)
        || FileImage::Present(expected) != intent.control(control).original
        || if target.is_preimage() {
            intent.phase != Phase::Capturing
        } else {
            !matches!(intent.phase, Phase::Preparing | Phase::Rollback)
        }
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(())
}

async fn validate_resource(store: &PrivateStore, intent: &ImportIntent) -> Result<(), ConversationStorageError> {
    let Some(resource) = intent.resource else {
        if entry_exists(store.handle().as_ref(), WRITE_RESOURCE).await? {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        return Ok(());
    };
    if intent.external_metadata() && matches!(resource.target.control(), Control::Metadata) {
        return original::validate_resource(store, intent).await;
    }
    validate_original_resource(intent, resource.target, resource.expected)?;
    let control = resource.target.control();
    let expected = FileImage::Present(resource.expected);
    let name = managed_leaf(WRITE_RESOURCE).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let Some(file) = open_session_file(store.handle().as_ref(), WRITE_RESOURCE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)?
    else {
        return Ok(());
    };
    let stat = file.stat().await.map_err(DurableError::Host)?;
    if !stat.is_private_file() || stat.size > resource.expected.bytes {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let bytes = file.read_all(control.cap()).await.map_err(DurableError::Host)?;
    if bytes_image(Some(&bytes)) != expected {
        // A short original can be verified from its unchanged live source or saved preimage.
        if expected != intent.control(control).original || bytes.len() as u64 >= resource.expected.bytes {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        let original = if resource.target.is_preimage() {
            if image(store, control).await? != expected {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
            read_bytes(store, control.name(), control.cap()).await?
        } else {
            match control.preimage() {
                Some(name) => read_bytes(store, name, control.cap()).await?,
                None => intent.previous_metadata.as_ref().map(|text| text.as_bytes().to_vec()),
            }
        };
        let Some(original) = original else {
            return Err(ConversationStorageError::MigrationIncomplete);
        };
        if bytes_image(Some(&original)) != expected || !original.starts_with(&bytes) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    if bytes.len() as u64 != stat.size
        || file.stat().await.map_err(DurableError::Host)? != stat
        || store.handle().stat_child(&name).await.map_err(DurableError::Host)? != Some(stat)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(())
}
async fn abandon_resource(store: &PrivateStore, intent: &mut ImportIntent) -> Result<(), ConversationStorageError> {
    validate_resource(store, intent).await?;
    if intent.resource.is_some() {
        remove(store, WRITE_RESOURCE).await?;
        sync_dir(store.handle().as_ref()).await?;
        intent.resource = None;
        write_intent(store, intent).await?;
    }
    Ok(())
}
async fn replace_original_resource(
    store: &PrivateStore,
    intent: &mut ImportIntent,
    target: ResourceTarget,
    bytes: &[u8],
) -> Result<(), ConversationStorageError> {
    if bytes.len() > target.control().cap() {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let FileImage::Present(expected) = bytes_image(Some(bytes)) else {
        unreachable!();
    };
    validate_original_resource(intent, target, expected)?;
    if intent.resource.is_some()
        || entry_exists(store.handle().as_ref(), WRITE_RESOURCE).await?
        || (target.is_preimage() && entry_exists(store.handle().as_ref(), target.name()).await?)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let destination = managed_leaf(target.name()).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    store.check_replaceable(&destination).await?;
    intent.resource = Some(WriteResource { target, expected });
    write_intent(store, intent).await?;
    let name = managed_leaf(WRITE_RESOURCE).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut file = match store
        .handle()
        .open_or_create_child_file(&name, Mode::PRIVATE_FILE)
        .await
        .map_err(DurableError::NotWritten)?
    {
        Opened::Created(file) => file,
        Opened::Existing(_) => return Err(ConversationStorageError::MigrationIncomplete),
    };
    file.set_permissions(Mode::PRIVATE_FILE)
        .await
        .map_err(|_| DurableError::PermissionsUnsupported)?;
    let stat = file.stat().await.map_err(DurableError::NotWritten)?;
    if !stat.is_private_file()
        || stat.size != 0
        || store
            .handle()
            .stat_child(&name)
            .await
            .map_err(DurableError::NotWritten)?
            != Some(stat)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    file.write_all(bytes).await.map_err(DurableError::NotWritten)?;
    file.sync().await.map_err(DurableError::NotWritten)?;
    let stat = file.stat().await.map_err(DurableError::NotWritten)?;
    if !stat.is_private_file()
        || stat.size != expected.bytes
        || store
            .handle()
            .stat_child(&name)
            .await
            .map_err(DurableError::NotWritten)?
            != Some(stat)
        || witness_limited(store, WRITE_RESOURCE, Some(target.control().cap())).await? != Some(expected)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    drop(file);
    if target.is_preimage() && entry_exists(store.handle().as_ref(), target.name()).await? {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if target.is_preimage() {
        store
            .handle()
            .rename_child_exclusive(&name, &destination)
            .await
            .map_err(DurableError::NotWritten)?;
    } else {
        rename(store, WRITE_RESOURCE, target.name()).await?;
    }
    store.sync().await?;
    if witness_limited(store, target.name(), Some(target.control().cap())).await? != Some(expected) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    intent.resource = None;
    write_intent(store, intent).await?;
    Ok(())
}

pub(super) async fn begin(
    writable: &WritableSessionDir,
    admitted: &AdmittedMetadata,
) -> Result<ImportIntent, ConversationStorageError> {
    preflight(writable).await?;
    let store = writable.store();
    admitted.verify(store).await?;
    let metadata_original = bytes_image(admitted.text().map(str::as_bytes));
    let mut intent = ImportIntent {
        protocol: Protocol::CanonicalCheckpointImportControlsResourcesV4,
        session_id: writable.session_id().as_str().to_owned(),
        phase: Phase::Capturing,
        metadata: ControlPreimage::untouched(metadata_original),
        previous_metadata: None,
        original_metadata: Some(match metadata_original {
            FileImage::Absent => OriginalMetadata::Absent,
            FileImage::Present(witness) => OriginalMetadata::External { witness },
        }),
        old_archive: witness(store, EVENTS_FILE).await?,
        new_archive: None,
        staging_ownership: StagingOwnership::Unclaimed,
        resource: None,
        permissions: ControlPreimage::untouched(image(store, Control::Permissions).await?),
        recovery: ControlPreimage::untouched(image(store, Control::Recovery).await?),
    };
    write_initial_fence(store, &intent, Some(admitted)).await?;
    admitted.verify(store).await?;
    write_intent(store, &intent).await?;
    if matches!(metadata_original, FileImage::Present(_)) {
        original::replace(store, &mut intent, ResourceTarget::MetadataPreimage, Some(admitted)).await?;
    }
    admitted.verify(store).await?;
    for control in [Control::Permissions, Control::Recovery] {
        let bytes = read_bytes(store, control.name(), control.cap()).await?;
        if bytes_image(bytes.as_deref()) != intent.control(control).original
            || image(store, control).await? != intent.control(control).original
        {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        if let Some(bytes) = bytes {
            let target = match control {
                Control::Permissions => ResourceTarget::PermissionsPreimage,
                Control::Recovery => ResourceTarget::RecoveryPreimage,
                Control::Metadata => unreachable!(),
            };
            replace_original_resource(store, &mut intent, target, &bytes).await?;
        }
    }
    admitted.verify(store).await?;
    validate_preimages(store, &intent, true).await?;
    intent.staging_ownership = StagingOwnership::Reserved;
    intent.phase = Phase::Preparing;
    write_intent(store, &intent).await?;
    Ok(intent)
}

pub(super) async fn write_control(
    store: &PrivateStore,
    intent: &mut ImportIntent,
    control: Control,
    stage: ControlStage,
    bytes: Option<&[u8]>,
) -> Result<(), ConversationStorageError> {
    if !matches!(
        (intent.phase, stage),
        (Phase::Preparing, ControlStage::Staging) | (Phase::Rollback, ControlStage::Staging | ControlStage::Live)
    ) || bytes.is_some_and(|bytes| bytes.len() > control.cap())
        || intent.resource.is_some()
        || entry_exists(store.handle().as_ref(), WRITE_RESOURCE).await?
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let previous = intent.control(control);
    if !previous.owns(control_image(store, intent, control).await?) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let next = bytes_image(bytes);
    let slot = match stage {
        ControlStage::Staging => &mut intent.control_mut(control).staging,
        ControlStage::Live => &mut intent.control_mut(control).live,
    };
    if slot.is_some_and(|value| value != next) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    *slot = Some(next);
    write_intent(store, intent).await?;
    match bytes {
        Some(bytes) => {
            store
                .replace(
                    &managed_leaf(control.name()).map_err(|_| ConversationStorageError::InvalidMetadata)?,
                    bytes,
                )
                .await?;
        }
        None => {
            remove(store, control.name()).await?;
            sync_dir(store.handle().as_ref()).await?;
        }
    }
    Ok(())
}

pub(super) async fn ready(store: &PrivateStore, intent: &mut ImportIntent) -> Result<(), ConversationStorageError> {
    if intent.phase != Phase::Preparing || witness(store, EVENTS_FILE).await? != intent.old_archive {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let new = witness(store, CONVERSATION_MIGRATION_TEMP_FILE)
        .await?
        .ok_or(ConversationStorageError::MigrationIncomplete)?;
    if Some(new) == intent.old_archive {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    intent.new_archive = Some(new);
    intent.phase = Phase::Rollback;
    write_intent(store, intent).await
}
pub(super) async fn stage_old_archive(
    store: &PrivateStore,
    intent: &ImportIntent,
) -> Result<(), ConversationStorageError> {
    audit_old_sentinel(store).await?;
    let metadata = read_conversation_metadata(store)
        .await?
        .ok_or(ConversationStorageError::MigrationIncomplete)?;
    if intent.phase != Phase::Rollback
        || !(metadata.schema_version == CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION
            || (metadata.schema_version >= crate::session_metadata::TOOL_MEMORY_METADATA_SCHEMA_VERSION
                && metadata.tool_memory.is_some()
                && metadata.read_projection.is_none()))
        || metadata.id.as_str() != intent.session_id
        || witness(store, EVENTS_FILE).await? != intent.old_archive
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if intent.old_archive.is_some() {
        rename(store, EVENTS_FILE, BACKUP).await?;
        sync_dir(store.handle().as_ref()).await?;
    }
    Ok(())
}
async fn remove(store: &PrivateStore, name: &str) -> Result<(), ConversationStorageError> {
    let leaf = managed_leaf(name).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    match store.handle().remove_child(&leaf).await {
        Ok(()) | Err(trogonai_harness_host::HostFailureError::NotFound) => Ok(()),
        Err(error) => Err(DurableError::NotWritten(error).into()),
    }
}
async fn rename(store: &PrivateStore, from: &str, to: &str) -> Result<(), ConversationStorageError> {
    store
        .handle()
        .rename_child(
            &managed_leaf(from).map_err(|_| ConversationStorageError::InvalidMetadata)?,
            &managed_leaf(to).map_err(|_| ConversationStorageError::InvalidMetadata)?,
        )
        .await
        .map_err(DurableError::NotWritten)?;
    Ok(())
}
async fn validate_preimages(
    store: &PrivateStore,
    intent: &ImportIntent,
    required: bool,
) -> Result<(), ConversationStorageError> {
    if intent.external_metadata() {
        let actual = original::preimage(store).await?;
        if actual != intent.metadata.original && (required || actual != FileImage::Absent) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    for (control, preimage) in [
        (Control::Permissions, PERMISSIONS_PREIMAGE),
        (Control::Recovery, RECOVERY_PREIMAGE),
    ] {
        let actual = witness_limited(store, preimage, Some(control.cap()))
            .await?
            .map_or(FileImage::Absent, FileImage::Present);
        let expected = intent.control(control).original;
        if actual != expected && (required || actual != FileImage::Absent) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    Ok(())
}
async fn control_image(
    store: &PrivateStore,
    intent: &ImportIntent,
    control: Control,
) -> Result<FileImage, ConversationStorageError> {
    if intent.external_metadata() && matches!(control, Control::Metadata) {
        return Ok(witness(store, MANIFEST_FILE)
            .await?
            .map_or(FileImage::Absent, FileImage::Present));
    }
    image(store, control).await
}
async fn validate_controls(
    store: &PrivateStore,
    intent: &ImportIntent,
    selection: ControlSelection,
) -> Result<(), ConversationStorageError> {
    for control in CONTROLS {
        let expected = intent.control(control);
        let actual = control_image(store, intent, control).await?;
        let accepted = match selection {
            ControlSelection::Owned => expected.owns(actual),
            ControlSelection::Original => actual == expected.original,
            ControlSelection::Final => actual == expected.final_image(),
        };
        if !accepted {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    Ok(())
}
async fn restore_control(
    store: &PrivateStore,
    intent: &mut ImportIntent,
    control: Control,
) -> Result<(), ConversationStorageError> {
    let original = intent.control(control).original;
    if control_image(store, intent, control).await? == original {
        return Ok(());
    }
    if intent.external_metadata() && matches!(control, Control::Metadata) {
        if matches!(original, FileImage::Absent) {
            remove(store, MANIFEST_FILE).await?;
            sync_dir(store.handle().as_ref()).await?;
        } else {
            original::replace(store, intent, ResourceTarget::Metadata, None).await?;
        }
        return Ok(());
    }
    let bytes = match control.preimage() {
        Some(name) => read_bytes(store, name, control.cap()).await?,
        None => intent.previous_metadata.as_ref().map(|text| text.as_bytes().to_vec()),
    };
    if bytes_image(bytes.as_deref()) != original {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    match bytes {
        Some(bytes) => {
            replace_original_resource(store, intent, ResourceTarget::original_restore(control), &bytes).await?;
        }
        None => {
            remove(store, control.name()).await?;
            sync_dir(store.handle().as_ref()).await?;
        }
    }
    Ok(())
}
async fn validate_fence(store: &PrivateStore, intent: &ImportIntent) -> Result<(), ConversationStorageError> {
    require_no_publication_intent(store).await?;
    let Some(bytes) = read_bytes(store, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES).await? else {
        return if matches!(intent.phase, Phase::Preparing | Phase::Rollback) {
            Err(ConversationStorageError::MigrationIncomplete)
        } else {
            Ok(())
        };
    };
    if bytes == legacy_reader_fence(intent)? {
        return Ok(());
    }
    let fence = decode_initial_fence(&bytes)?.ok_or(ConversationStorageError::MigrationIncomplete)?;
    if !fence.matches_intent(intent) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let authority = authority_image(store).await?;
    if authority != fence.authority && !(intent.phase == Phase::Committed && authority == FileImage::Absent) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(())
}
async fn clear_resources(store: &PrivateStore, intent: &ImportIntent) -> Result<(), ConversationStorageError> {
    if intent.resource.is_some() || entry_exists(store.handle().as_ref(), WRITE_RESOURCE).await? {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    validate_preimages(store, intent, false).await?;
    if intent.external_metadata() {
        remove(store, METADATA_PREIMAGE).await?;
        sync_dir(store.handle().as_ref()).await?;
    }
    for name in [PERMISSIONS_PREIMAGE, RECOVERY_PREIMAGE] {
        remove(store, name).await?;
        sync_dir(store.handle().as_ref()).await?;
    }
    let temp = witness(store, CONVERSATION_MIGRATION_TEMP_FILE).await?;
    if temp.is_some() && intent.staging_ownership != StagingOwnership::Reserved {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if temp.is_some() && intent.new_archive.is_some() && temp != intent.new_archive {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    remove(store, CONVERSATION_MIGRATION_TEMP_FILE).await?;
    sync_dir(store.handle().as_ref()).await?;
    if intent.phase == Phase::Restored
        && let Some(bytes) = read_bytes(store, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES).await?
        && bytes != legacy_reader_fence(intent)?
    {
        let fence = decode_initial_fence(&bytes)?.ok_or(ConversationStorageError::MigrationIncomplete)?;
        if !fence.matches_intent(intent)
            || witness(store, EVENTS_FILE).await? != intent.old_archive
            || authority_image(store).await? != fence.authority
        {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        validate_controls(store, intent, ControlSelection::Original).await?;
        audit_old_sentinel(store).await?;
        require_no_publication_intent(store).await?;
        for name in [
            BACKUP,
            METADATA_PREIMAGE,
            PERMISSIONS_PREIMAGE,
            RECOVERY_PREIMAGE,
            WRITE_RESOURCE,
            CONVERSATION_MIGRATION_TEMP_FILE,
        ] {
            if entry_exists(store.handle().as_ref(), name).await? {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
        }
        write_initial_fence(store, intent, None).await?;
        remove(store, INTENT).await?;
        sync_dir(store.handle().as_ref()).await?;
        remove(store, AUTHORITY_INTENT_FILE).await?;
        sync_dir(store.handle().as_ref()).await?;
        return Ok(());
    }
    remove(store, AUTHORITY_INTENT_FILE).await?;
    sync_dir(store.handle().as_ref()).await?;
    remove(store, INTENT).await?;
    sync_dir(store.handle().as_ref()).await?;
    Ok(())
}
async fn finish_restored(store: &PrivateStore, intent: &ImportIntent) -> Result<(), ConversationStorageError> {
    if witness(store, EVENTS_FILE).await? != intent.old_archive || witness(store, BACKUP).await?.is_some() {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    validate_controls(store, intent, ControlSelection::Original).await?;
    sync_dir(store.handle().as_ref()).await?;
    clear_resources(store, intent).await
}
async fn rollback(store: &PrivateStore, mut intent: ImportIntent) -> Result<(), ConversationStorageError> {
    audit_old_sentinel(store).await?;
    validate_fence(store, &intent).await?;
    validate_controls(store, &intent, ControlSelection::Owned).await?;
    validate_preimages(store, &intent, intent.phase != Phase::Capturing).await?;
    let current = witness(store, EVENTS_FILE).await?;
    let backup = witness(store, BACKUP).await?;
    if intent.phase == Phase::Rollback {
        if let Some(saved) = backup {
            if Some(saved) != intent.old_archive || current.is_some_and(|value| Some(value) != intent.new_archive) {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
        } else if current != intent.old_archive && !(intent.old_archive.is_none() && current == intent.new_archive) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    } else if current != intent.old_archive || backup.is_some() {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    abandon_resource(store, &mut intent).await?;
    if intent.phase == Phase::Rollback {
        if backup.is_some() {
            if current.is_some() {
                remove(store, EVENTS_FILE).await?;
            }
            rename(store, BACKUP, EVENTS_FILE).await?;
        } else if current != intent.old_archive {
            remove(store, EVENTS_FILE).await?;
        }
    }
    // Reader requirements cannot fall until the old archive and controls are durable.
    sync_dir(store.handle().as_ref()).await?;
    if witness(store, EVENTS_FILE).await? != intent.old_archive {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    for control in [Control::Permissions, Control::Recovery] {
        restore_control(store, &mut intent, control).await?;
    }
    sync_dir(store.handle().as_ref()).await?;
    for control in [Control::Permissions, Control::Recovery] {
        if image(store, control).await? != intent.control(control).original {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    restore_control(store, &mut intent, Control::Metadata).await?;
    sync_dir(store.handle().as_ref()).await?;
    validate_controls(store, &intent, ControlSelection::Original).await?;
    intent.phase = Phase::Restored;
    write_intent(store, &intent).await?;
    finish_restored(store, &intent).await
}
async fn cleanup_committed(store: &PrivateStore, intent: &ImportIntent) -> Result<(), ConversationStorageError> {
    audit_old_sentinel(store).await?;
    validate_fence(store, intent).await?;
    let metadata = read_conversation_metadata(store)
        .await?
        .ok_or(ConversationStorageError::MigrationIncomplete)?;
    if !(metadata.schema_version == CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION
        || (metadata.schema_version >= crate::session_metadata::TOOL_MEMORY_METADATA_SCHEMA_VERSION
            && metadata.tool_memory.is_some()
            && metadata.read_projection.is_none()))
        || metadata.id.as_str() != intent.session_id
        || witness(store, EVENTS_FILE).await? != intent.new_archive
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    journal_publication(store).await?;
    validate_controls(store, intent, ControlSelection::Final).await?;
    let backup = witness(store, BACKUP).await?;
    if backup.is_some() && backup != intent.old_archive {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    validate_preimages(store, intent, false).await?;
    remove(store, BACKUP).await?;
    sync_dir(store.handle().as_ref()).await?;
    remove(store, AUTHORITY_FILE).await?;
    sync_dir(store.handle().as_ref()).await?;
    clear_resources(store, intent).await
}
pub(super) async fn commit(store: &PrivateStore, mut intent: ImportIntent) -> Result<(), ConversationStorageError> {
    if intent.phase != Phase::Rollback {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    validate_controls(store, &intent, ControlSelection::Final).await?;
    intent.phase = Phase::Committed;
    write_intent(store, &intent).await?;
    cleanup_committed(store, &intent).await
}
pub(super) async fn recover(
    writable: &WritableSessionDir,
    length: SourceLength,
) -> Result<bool, ConversationStorageError> {
    if writable.is_parked() {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let store = writable.store();
    read_conversation_metadata_with_source_length(store, length).await?;
    let bytes = match read_bytes(store, INTENT, INTENT_MAX_BYTES).await? {
        Some(bytes) => bytes,
        None => {
            let Some(fence) = read_initial_fence(store).await? else {
                require_settled(store).await?;
                return Ok(false);
            };
            bootstrap_initial_fence(writable, fence, length).await?;
            read_bytes(store, INTENT, INTENT_MAX_BYTES)
                .await?
                .ok_or(ConversationStorageError::MigrationIncomplete)?
        }
    };
    let intent = wire::decode(&bytes)?;
    if !intent.external_metadata() && entry_exists(store.handle().as_ref(), METADATA_PREIMAGE).await? {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if intent.external_metadata()
        && (intent.previous_metadata.is_some()
            || intent.original_metadata.map(OriginalMetadata::image) != Some(intent.metadata.original))
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if (intent.phase == Phase::Capturing && intent.staging_ownership != StagingOwnership::Unclaimed)
        || (matches!(intent.phase, Phase::Preparing | Phase::Rollback | Phase::Committed)
            && intent.staging_ownership != StagingOwnership::Reserved)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if intent.session_id != writable.session_id().as_str()
        || intent
            .previous_metadata
            .as_ref()
            .is_some_and(|bytes| bytes.len() > MAX_SESSION_METADATA_BYTES)
        || (!intent.external_metadata()
            && intent.metadata.original != bytes_image(intent.previous_metadata.as_deref().map(str::as_bytes)))
        || (intent.new_archive.is_some() && intent.old_archive == intent.new_archive)
        || (matches!(intent.phase, Phase::Rollback | Phase::Committed) && intent.new_archive.is_none())
        || (matches!(intent.phase, Phase::Capturing | Phase::Preparing) && intent.new_archive.is_some())
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    for control in CONTROLS {
        let saved = intent.control(control);
        let bounded_original = if intent.external_metadata() && matches!(control, Control::Metadata) {
            None
        } else {
            Some(saved.original)
        };
        for value in [bounded_original, saved.staging, saved.live].into_iter().flatten() {
            if matches!(value, FileImage::Present(witness) if witness.bytes > control.cap() as u64) {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
        }
        if intent.phase == Phase::Capturing && (saved.staging.is_some() || saved.live.is_some()) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        if intent.phase == Phase::Preparing && saved.live.is_some() {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
    }
    if matches!(intent.phase, Phase::Capturing | Phase::Preparing | Phase::Rollback)
        && let Some(previous) = &intent.previous_metadata
    {
        validate_import_metadata_preimage(previous)?;
    }
    if intent.external_metadata()
        && matches!(intent.phase, Phase::Capturing | Phase::Preparing | Phase::Rollback)
        && let FileImage::Present(_) = intent.metadata.original
    {
        let name = if intent.phase == Phase::Capturing {
            MANIFEST_FILE
        } else {
            METADATA_PREIMAGE
        };
        crate::conversation_storage::validate_metadata_original_at(store, name, length, &intent.session_id).await?;
    }
    validate_fence(store, &intent).await?;
    validate_resource(store, &intent).await?;
    match intent.phase {
        Phase::Capturing | Phase::Preparing | Phase::Rollback => rollback(store, intent).await?,
        Phase::Restored => finish_restored(store, &intent).await?,
        Phase::Committed => cleanup_committed(store, &intent).await?,
    }
    Ok(true)
}
