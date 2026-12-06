use core::mem::size_of;

use trogonai_harness_contracts::MAX_EXTERNAL_SCOPE_TAIL_BYTES;
use trogonai_harness_text::{
    MAX_ENCODED_LABEL_BYTES, MAX_ENCODED_PATH_BYTES, MAX_ENCODED_PREVIEW_BYTES, MAX_PREVIEW_LINES, PreviewRow,
};

use super::PermissionRequest;

/// How long a projection of a call's arguments may be.
pub const MAX_TOOL_ARGUMENTS_PREVIEW_BYTES: usize = MAX_ENCODED_LABEL_BYTES;

/// How long the sentence explaining why the question is being asked may be.
pub const MAX_EXPLANATION_BYTES: usize = 256;

/// How long the name of the subagent asking may be.
pub const MAX_SUBAGENT_ORIGIN_BYTES: usize = 128;

/// The largest a file request can be and still be shown.
///
/// Rust's const arithmetic makes an overflow here a compile error, so the sum is written as a
/// sum.
pub const MAX_FILE_REQUEST_FOOTPRINT_BYTES: usize = size_of::<PermissionRequest>()
    + MAX_ENCODED_LABEL_BYTES
    + MAX_SUBAGENT_ORIGIN_BYTES
    + MAX_EXPLANATION_BYTES
    + MAX_TOOL_ARGUMENTS_PREVIEW_BYTES
    + MAX_ENCODED_PATH_BYTES
    + MAX_EXTERNAL_SCOPE_TAIL_BYTES
    + MAX_PREVIEW_LINES * size_of::<PreviewRow<String>>()
    + MAX_ENCODED_PREVIEW_BYTES;
