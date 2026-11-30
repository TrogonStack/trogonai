//! Constants for the `artifact_service` module.

pub(crate) const MAX_ARTIFACT_BYTES: usize = 8 * 1024 * 1024;

pub(super) const MAX_ARTIFACT_SCOPES: usize = 64;

pub(super) const MAX_OPEN_ARTIFACTS: usize = 1_024;

pub(super) const MAX_RETAINED_ARTIFACTS: usize = 1_024;

pub(super) const MAX_RETAINED_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

pub(super) const MAX_ARTIFACT_MEDIA_TYPE_BYTES: usize = 1_024;

pub(super) const MAX_RETAINED_ARTIFACT_MEDIA_TYPE_BYTES: usize = 256 * 1024;

pub(super) const MAX_SEARCH_HITS: u32 = 1_000;
