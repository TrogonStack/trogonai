//! Crate-wide constants.

use std::num::NonZeroU64;

use trogon_decider::SnapshotCadence;
use uuid::Uuid;

/// Namespace of every `FileImportId` (ADR#0108, section 2).
///
/// Fixed forever: changing it would give every existing import a new id, so
/// the same provider file would be downloaded and stored again.
pub const FILE_IMPORT_ID_NAMESPACE: Uuid = Uuid::from_bytes(*b"trogonai-files-1");

/// Version 1 size cap for one imported file, recorded on the import as
/// `max_bytes` when it is requested.
pub const MAX_IMPORT_BYTES: u64 = 8 * 1024 * 1024;

/// Prefix of every object name a Files worker writes (ADR#0108, section 7).
pub const IMPORT_OBJECT_PREFIX: &str = "imports";

const COMMAND_SNAPSHOT_EVERY: NonZeroU64 = NonZeroU64::new(32).unwrap();

/// Cadence every `FileImport` command declares.
pub const COMMAND_SNAPSHOT_CADENCE: SnapshotCadence = SnapshotCadence::EveryEvents(COMMAND_SNAPSHOT_EVERY);
