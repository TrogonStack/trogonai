use std::num::NonZeroUsize;
use trogonai_harness_host::DirectoryEntryLimit;

pub(super) const COMPLETION_ENTRY_LIMIT: DirectoryEntryLimit =
    DirectoryEntryLimit::new(NonZeroUsize::new(4096).expect("positive completion capacity"));
