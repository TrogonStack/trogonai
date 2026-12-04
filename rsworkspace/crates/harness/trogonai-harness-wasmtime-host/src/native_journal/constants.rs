//! Constants for the `native_journal` module.

use trogonai_harness_host::journal::{MAX_LOAD_BYTES, MAX_LOAD_EVENTS};

pub(super) const HEADER: &[u8; 8] = b"TGJRNL01";
pub(super) const MAX_RECORD: usize = MAX_LOAD_BYTES + MAX_LOAD_EVENTS * 8 + 128;

pub(super) const MAX_BLOB_FILES: usize = 128;
