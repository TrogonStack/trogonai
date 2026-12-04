/// The index is never read beyond this size.
pub(crate) const MAX_INDEX_BYTES: u64 = 128 * 1024 * 1024;

pub(super) const MODE_TYPE_MASK: u32 = 0o170_000;

pub(super) const MODE_GITLINK: u32 = 0o160_000;
