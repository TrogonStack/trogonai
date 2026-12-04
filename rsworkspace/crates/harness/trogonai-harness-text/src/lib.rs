//! Text primitives for the boundary between the harness and a language model.
//!
//! No allocator plumbing and no I/O, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

#![forbid(unsafe_code)]

pub mod ascii;
pub mod assistant;
pub mod base64;
pub mod boundary;
pub mod capability_retrieval;
pub mod capped;
pub mod command_output;
pub mod command_token;
pub mod composer;
pub mod cursor;
pub mod diff;
pub mod draft;
pub mod estimate;
pub mod excerpt;
pub mod fold;
pub mod head_tail;
pub mod json_comparison;
pub mod lexical_relevance;
pub mod loop_notices;
pub mod markdown;
pub mod markdown_ansi;
pub mod markdown_block;
pub mod markdown_block_render;
pub mod markdown_inline;
pub mod markdown_payload;
pub mod markdown_stream;
pub mod markup;
pub mod menu_query;
pub mod model_safe;
pub mod output_rewrite;
pub mod picker_path;
pub mod quoted;
pub mod read_tool_result_projection;
pub mod read_view;
pub mod recovery_prompts;
pub mod redact;
pub mod request_union;
pub mod secrets;
pub mod subagent_request_arguments;
pub mod terminal;
pub mod terminal_controls;
pub mod terminal_link;
pub mod terminal_request_arguments;
pub mod theme;
pub mod tool_history_projection;
pub mod tool_history_summary;
pub mod unicode_classes;
mod unicode_classes_data;
mod unicode_data;
pub mod width;

pub use assistant::sanitize_assistant_text;
pub use boundary::{
    HeadRounding, HeadTailBudget, backward_boundary, forward_boundary, line_safe_prefix, normalize_line_endings,
    prefix_by_bytes, utf8_prefix_end, utf8_suffix_start,
};
pub use capability_retrieval::{
    DEFAULT_LIMIT as CAPABILITY_DEFAULT_LIMIT, Document as CapabilityDocument, Domain as CapabilityDomain,
    Kind as CapabilityKind, MAX_CURSOR_BYTES as CAPABILITY_MAX_CURSOR_BYTES, MAX_LIMIT as CAPABILITY_MAX_LIMIT,
    Match as CapabilityMatch, Page as CapabilityPage, RelevancePolicy as CapabilityRelevancePolicy,
    Request as CapabilityRequest, RetrieveError as CapabilityRetrieveError,
    ValidationError as CapabilityValidationError, retrieve as retrieve_capabilities,
};
pub use capped::{Capped, Capping};
pub use command_output::{Charge, CommandOutputProjector, DIRECT_OUTPUT_LIMIT_BYTES, OutputBudget};
pub use command_token::{invokes, invokes_with_arguments};
pub use composer::{Composer, Selection, SelectionEdge};
pub use cursor::{TextCursor, is_word_character};
pub use diff::{
    ArithmeticOverflowError, BoundedDiffProjection, BoundedPreviewError, CONTEXT_LINES, DIFF_BLOCK_END_PREFIX,
    DIFF_BLOCK_START_PREFIX, DiffBlockId, DiffEntry, DiffEntryPayload, DiffLine, DiffStatOverflowError,
    FileChangeFullView, FileChangePreview, FileReview, FormatStyles, FullDiff, InvalidPreviewOptionsError, LineOp,
    MAX_ENCODED_LABEL_BYTES, MAX_ENCODED_LINE_BYTES, MAX_ENCODED_PATH_BYTES, MAX_ENCODED_PREVIEW_BYTES,
    MAX_PREVIEW_LINES, MAX_REQUEST_PROJECTION_BYTES, PreviewLine, PreviewOp, PreviewOptions, PreviewPath, PreviewRow,
    PreviewSummary, PreviewValidationError, ProjectedLine, REVIEW_CONTEXT_LINES, ReviewRow, ReviewViewport, Stats,
    build_bounded_preview, capture_review_lines, compute, format_change_full_diff, format_change_payload,
    format_change_preview, format_persisted_change_payload, format_review_rows, format_unified, marked_diff_block_id,
    wrap_with_markers,
};
pub use draft::{CursorMove, Deletion, Draft, InsertOutcome, fits_replacing, fits_within};
pub use estimate::StreamingEstimator;
pub use fold::{eq_ignore_case, fold};
pub use head_tail::{Clipped, HEAD_SHARE, HeadTailBuffer, HeadTailParts, clip_head_tail};
pub use json_comparison::{serialized_equal, values_equal};
pub use lexical_relevance::{
    MAX_QUERY_BYTES as LEXICAL_MAX_QUERY_BYTES, MAX_QUERY_TOKENS as LEXICAL_MAX_QUERY_TOKENS,
    PrepareError as LexicalPrepareError, PreparedQuery as LexicalPreparedQuery, Score as LexicalScore,
    contains_complete_identity, order as lexical_order, score as lexical_score,
};
pub use loop_notices::{REPEATED_MALFORMED_ARGUMENTS, REPEATED_SHELL_EXECUTION_FAILURE};
pub use markup::{ModelBody, ModelScalar, decode_model_text};
pub use model_safe::{ModelText, is_model_safe};
pub use output_rewrite::{AppliedRewrite, RewriteRule, RewrittenOutput, rewrite_command_output};
pub use picker_path::{
    AtPathDecodeError, AtPathEncodeError, AtPathEncodeOptions, AtPathIterator, AtPathQuery, AtPathStatus, AtPathToken,
    PickerPath, contains_position, decode, decode_into, encode, is_representable, parse_at, path_needs_quotes,
    query_at, token_end,
};
pub use quoted::{escaped, write_escaped};
pub use read_tool_result_projection::project_read_tool_result_request_messages;
pub use recovery_prompts::{
    ASSISTANT_PREFILL_RECOVERY, CONTINUE_AFTER_CONFIRMED_TOOL, CONTINUE_RESPONSE, RECONCILE_TOOL, REGENERATE_TOOL,
    RecoveryConversationKind, recovery_conversation_prompt,
};
pub use redact::DisplayUrl;
pub use request_union::{
    AdvertisedFunctionSchema, is_single_required_object_union_field, read_tool_result_request_schema_advertised,
    request_union_schema_advertised, subagent_request_normalization_eligible, subagent_request_schema_advertised,
    terminal_request_normalization_eligible, terminal_request_schema_advertised,
};
pub use secrets::{Masked, Redaction, SecretKind, mask_secrets};
pub use subagent_request_arguments::{
    legacy_subagent_action, normalize_subagent_request_arguments, normalize_subagent_request_tool_calls,
    project_subagent_result_content,
};
pub use terminal::{
    Escaped, InvalidUtf8Error, PathTail, PathTailError, ProseDisplay, TerminalSafe, TerminalSafeEncoder, Utf8Validator,
    is_terminal_safe, utf8_sequence_len, visible_width_when_escaped,
};
pub use terminal_controls::{TerminalControlFilter, strip_terminal_controls};
pub use terminal_request_arguments::{
    InvalidShellWriteLeaseInput, legacy_terminal_action, normalize_terminal_request_arguments,
    normalize_terminal_request_tool_calls, project_legacy_terminal_exec_arguments, project_read_tool_result_arguments,
    project_terminal_request_arguments, shell_write_lease_session_id,
};
pub use tool_history_projection::{
    InvalidToolHistoryProjection, ToolHistoryProjectionError, complete_projected_tool_exchanges,
    project_subagent_request_messages, project_terminal_request_messages,
};
pub use tool_history_summary::{legacy_terminal_tool_summary, subagent_history_summary};
pub use width::{Column, DisplayUnit, clipped_label, visible_width, visible_width_ignoring_ansi};

/// Turns a byte buffer assembled from boundary-aligned slices back into text.
///
/// Every cut point in this crate lands on an ASCII delimiter or an end of input,
/// so the lossy branch is unreachable. It exists because the alternative is a
/// panic reachable from tool output, which is the one input nobody controls.
pub(crate) fn into_text(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}
