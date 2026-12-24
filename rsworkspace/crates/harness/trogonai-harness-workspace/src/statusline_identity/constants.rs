use crate::access::MAX_PATH_BYTES;
use trogonai_harness_host::Metadata;

/// How much of a workspace path may appear in the footer after escaping.
pub(super) const MAX_ENCODED_WORKSPACE_BYTES: usize = MAX_PATH_BYTES * 4;

/// How much of a branch label may appear in the footer after escaping.
pub(super) const MAX_ENCODED_BRANCH_BYTES: usize = 512;

pub(super) const LINK_METADATA: Metadata = Metadata {
    is_dir: false,
    is_file: false,
    len: 0,
    modified: None,
};
