//! Admission bounds for the RAP host profile.

use trogonai_harness_agent::external_work::MAX_EXTERNAL_RESULT_BYTES;

/// Encoded request ceiling, enforced before JSON decoding.
pub const MAX_CALLBACK_BODY_BYTES: usize = 96 * 1024;
/// Maximum decoded plain text in one terminal completion.
pub const MAX_CALLBACK_TEXT_BYTES: usize = MAX_EXTERNAL_RESULT_BYTES;
/// Maximum streamed discovery body, independent of Content-Length.
pub const MAX_TOOLSET_BYTES: usize = 96 * 1024;
/// Maximum tools in a completely validated discovery response.
pub const MAX_TOOLSET_TOOLS: usize = 32;
/// Maximum nested JSON schema objects in the declared validation profile.
pub const MAX_SCHEMA_DEPTH: usize = 32;
/// Maximum encoded invocation body in this pilot.
pub const MAX_INVOCATION_BYTES: usize = 64 * 1024;
