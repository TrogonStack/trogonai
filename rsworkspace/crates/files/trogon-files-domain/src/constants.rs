//! Crate-wide constants.

use std::num::NonZeroU64;
use std::time::Duration;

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

/// Longest delivery budget a `StartFileImportAttempt` may carry. The worker
/// supplies the budget, so the cap bounds how far past its own `started_at` a
/// misconfigured worker can place an attempt's deadline.
///
/// The bound is relative to `started_at`, which the worker also supplies and
/// the decider cannot check against service time. A worker that sends a
/// `started_at` in the future moves the deadline out by the same amount, so the
/// cap limits attempt lifetime only for workers trusted to report their own
/// clock (ADR#0108, section 6).
pub const MAX_DELIVERY_BUDGET: Duration = Duration::from_secs(24 * 60 * 60);

/// The reason space Files owns, as `ErrorInfo.domain` next to each error's
/// `reason_code()`. The proto package of the commands, so a caller can find the
/// reasons it groups without being told where to look.
pub const FILES_ERROR_DOMAIN: &str = "trogonai.files.imports.v1alpha1";

/// Prefix of every object name a Files worker writes (ADR#0108, section 7).
pub const IMPORT_OBJECT_PREFIX: &str = "imports";

const COMMAND_SNAPSHOT_EVERY: NonZeroU64 = NonZeroU64::new(32).unwrap();

/// Cadence every `FileImport` command declares.
pub const COMMAND_SNAPSHOT_CADENCE: SnapshotCadence = SnapshotCadence::EveryEvents(COMMAND_SNAPSHOT_EVERY);

pub(crate) const FILE_NAME_MAX_LEN: usize = 1024;
pub(crate) const MEDIA_TYPE_MAX_LEN: usize = 255;
pub(crate) const TENANT_ACCOUNT_MAX_LEN: usize = 256;
pub(crate) const DOWNLOAD_URL_MAX_LEN: usize = 2048;
pub(crate) const HTTPS_SCHEME: &str = "https://";
pub(crate) const STORAGE_REF_MAX_LEN: usize = 1024;
pub(crate) const SHA256_ALGORITHM: &str = "sha256";
/// UUID version of a delivery nonce.
pub(crate) const UUID_V7: usize = 7;
pub(crate) const SHA256_LEN: usize = 32;
pub(crate) const SLACK_ID_MAX_LEN: usize = 128;
pub(crate) const GITHUB_NAME_MAX_LEN: usize = 128;
pub(crate) const REVISION_MAX_LEN: usize = 128;
pub(crate) const CONNECTION_SEGMENT_MAX_CHARS: usize = 256;
pub(crate) const REQUESTER_REF_MAX_LEN: usize = 256;
