#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The built-in tools.

#![forbid(unsafe_code)]

pub mod browser_shell;
pub mod browser_workspace;
pub mod builtin_tools;
pub mod capability_search;
pub mod entries;
/// The line-numbered excerpt a file read hands to the model.
///
/// Defined beside the other model-boundary text so a tool component can render
/// the same excerpt without depending on this crate.
pub mod excerpt;
pub mod fs;
pub mod github;
pub mod html_to_markdown;
pub mod http_fetch;
pub mod http_response;
pub mod install_skill;
pub mod lsp;
pub mod managed_artifacts;
pub mod mcp_meta;
pub mod mcp_run_script;
pub mod memory;
pub mod open;
pub mod read_tool_result;
pub mod result_store;
pub mod search;
pub mod session_history;
pub mod session_replay;
pub mod shell;
pub mod skill;
pub mod skill_search;
pub mod subagent;
pub mod terminal;
mod tool_schema;
pub mod url_policy;
pub mod web_content;
pub mod web_fetch;
pub mod web_fetch_args;
pub mod web_fetch_output;
pub mod web_search;
pub mod web_search_args;
pub mod web_search_output;

pub use browser_workspace::MODEL_CONTEXT;
pub use builtin_tools::{
    READ_ONLY_TOOL_NAMES, builtin_registry, builtin_registry_sharing, builtin_tools, builtin_tools_sharing,
    read_only_tools,
};
pub use entries::FileInfoTool;
pub use excerpt::{Excerpt, FileSnapshot, LineWindow, ReadLimits, SnapshotExtent, WindowError};
pub use github::{
    Draft, GitSnapshot, MalformedDraft, MalformedDraftError, NotGitRepositoryError, Published, Workflow, build_prompt,
    git_snapshot, publish,
};
pub use html_to_markdown::{DEFAULT_MAX_OUTPUT_BYTES, Options as MarkdownOptions, convert as html_to_markdown};
pub use http_response::{
    BodyFraming, FieldLine, FieldLines, HttpVersion, MAX_BODY_BYTES, MAX_HEADER_BYTES, ParsedHead, ResponseError,
    StatusLine, parse_head,
};
pub use managed_artifacts::{ManagedArtifact, ManagedArtifacts};
pub use memory::{MemoryAction, MemoryRequest, MemoryTool};
pub use open::OpenFileTool;
pub use read_tool_result::{
    READ_DEFAULT_BYTES, READ_MAX_BYTES, READ_TOOL_RESULT_RISK, ReadToolResultInput, ReadToolResultTool,
};
pub use result_store::SessionToolResults;
pub use search::SemanticSearchTool;
pub use session_history::SessionHistoryTool;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub use shell::NativeShellProcesses;
pub use shell::{
    Action as ShellAction, FieldContract as ShellFieldContract, Input as ShellCallInput, ShellInput, ShellKind,
    ShellTool,
};
pub use skill::{SkillArguments, SkillTool};
pub use url_policy::{
    MAX_URL_BYTES, Redirect, Scheme, UrlRejection, UrlRejectionError, ValidatedUrl, is_public_address, normalize,
    redirect_target,
};
pub use web_content::classify;
pub use web_fetch_args::{WEB_FETCH_RISK, WebFetchInput};
pub use web_fetch_output::{
    ArtifactReference, FetchFailure, FetchView, MAX_FAILURE_BODY_PREVIEW_BYTES, artifact_state, failure_body,
    format_output as format_fetch_output, output_bytes,
};
pub use web_search::{WEB_SEARCH_UNAVAILABLE, WebSearchProgressSink, WebSearchTool};
pub use web_search_args::{MIN_QUERY_CHARACTERS, WEB_SEARCH_RISK};
pub use web_search_output::{MAX_OUTPUT_CHARS, format_output};

#[cfg(test)]
mod test_support;
