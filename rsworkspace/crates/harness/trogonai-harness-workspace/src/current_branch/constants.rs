use trogonai_harness_host::Metadata;

pub(super) const MAX_BRANCH_BYTES: usize = 255;

pub(super) const LINK_METADATA: Metadata = Metadata {
    is_dir: false,
    is_file: false,
    len: 0,
    modified: None,
};
