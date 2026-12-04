use super::*;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OriginalMetadata {
    Absent,
    External { witness: ArchiveWitness },
}

impl OriginalMetadata {
    pub(super) fn image(self) -> FileImage {
        match self {
            Self::Absent => FileImage::Absent,
            Self::External { witness } => FileImage::Present(witness),
        }
    }
}

macro_rules! intent_wire {
    ($name:ident, $original:ident, $original_type:ty) => {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct $name {
            protocol: Protocol,
            session_id: String,
            phase: Phase,
            $original: $original_type,
            old_archive: Option<ArchiveWitness>,
            new_archive: Option<ArchiveWitness>,
            staging_ownership: StagingOwnership,
            metadata: ControlPreimage,
            permissions: ControlPreimage,
            recovery: ControlPreimage,
            resource: Option<WriteResource>,
        }
    };
}

intent_wire!(V3Intent, previous_metadata, Option<String>);
intent_wire!(V4Intent, original_metadata, OriginalMetadata);

macro_rules! read_wire {
    ($wire:expr, $previous:expr, $original:expr) => {
        ImportIntent {
            protocol: $wire.protocol,
            session_id: $wire.session_id,
            phase: $wire.phase,
            previous_metadata: $previous,
            original_metadata: $original,
            old_archive: $wire.old_archive,
            new_archive: $wire.new_archive,
            staging_ownership: $wire.staging_ownership,
            metadata: $wire.metadata,
            permissions: $wire.permissions,
            recovery: $wire.recovery,
            resource: $wire.resource,
        }
    };
}

pub(super) fn decode(bytes: &[u8]) -> Result<ImportIntent, ConversationStorageError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ConversationStorageError::MigrationIncomplete)?;
    let value =
        crate::canonical_checkpoint::strict_json(text).map_err(|_| ConversationStorageError::MigrationIncomplete)?;
    match value.get("protocol").and_then(serde_json::Value::as_str) {
        Some("canonical_checkpoint_import_controls_resources_v3") => {
            let wire: V3Intent =
                serde_json::from_slice(bytes).map_err(|_| ConversationStorageError::MigrationIncomplete)?;
            if matches!(
                wire.resource,
                Some(WriteResource {
                    target: ResourceTarget::MetadataPreimage,
                    ..
                })
            ) {
                return Err(ConversationStorageError::MigrationIncomplete);
            }
            Ok(read_wire!(wire, wire.previous_metadata, None))
        }
        Some("canonical_checkpoint_import_controls_resources_v4") => {
            let wire: V4Intent =
                serde_json::from_slice(bytes).map_err(|_| ConversationStorageError::MigrationIncomplete)?;
            Ok(read_wire!(wire, None, Some(wire.original_metadata)))
        }
        _ => Err(ConversationStorageError::MigrationIncomplete),
    }
}

macro_rules! write_wire {
    ($name:ident, $intent:expr, $field:ident, $original:expr) => {
        $name {
            protocol: $intent.protocol,
            session_id: $intent.session_id.clone(),
            phase: $intent.phase,
            $field: $original,
            old_archive: $intent.old_archive,
            new_archive: $intent.new_archive,
            staging_ownership: $intent.staging_ownership,
            metadata: $intent.metadata,
            permissions: $intent.permissions,
            recovery: $intent.recovery,
            resource: $intent.resource,
        }
    };
}

pub(super) fn encode(intent: &ImportIntent) -> Result<Vec<u8>, ConversationStorageError> {
    match intent.protocol {
        Protocol::CanonicalCheckpointImportControlsResourcesV3 => serde_json::to_vec(&write_wire!(
            V3Intent,
            intent,
            previous_metadata,
            intent.previous_metadata.clone()
        )),
        Protocol::CanonicalCheckpointImportControlsResourcesV4 => serde_json::to_vec(&write_wire!(
            V4Intent,
            intent,
            original_metadata,
            intent
                .original_metadata
                .ok_or(ConversationStorageError::MigrationIncomplete)?
        )),
    }
    .map_err(|_| ConversationStorageError::InvalidMetadata)
}

#[cfg(test)]
#[path = "conversation_import_wire_tests.rs"]
mod tests;
