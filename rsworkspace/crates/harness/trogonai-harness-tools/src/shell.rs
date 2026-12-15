//! The tool a model runs shell commands through.

mod arguments;
mod call;
mod call_types;
mod classification;
mod correction;
mod decode;
mod delivery;
mod errors;
mod evidence;
mod fields;
mod input;
mod model_projection;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod native;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod process_provider;
mod resolution;
mod schema;
mod snapshot;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod startup_snapshot;
mod tool;
mod tty;
mod validation;

pub use arguments::{argument_problem, effective_interact_yield_time};
pub use call::call;
pub use call_types::{ShellCallError, ShellCallResult, ShellExecutionContext};
pub use classification::{is_captured_command, is_process_local, presentation, reads_only};
pub use correction::{request_correction, request_correction_for};
pub use decode::{decode, decode_for, try_decode, try_decode_for};
pub use delivery::{
    FinishAction, FinishError, PublishedMetadata, finish_prepared, finish_prepared_with_accepted,
    publish_snapshot_metadata,
};
pub use errors::{runtime_failure, unavailable};
pub use evidence::{ObservedState, ShellContent, ShellEvidence, ShellSessionId};
pub use fields::{
    FieldContract, INTERACTIVE_FIELDS, SESSION_FIELDS, ShellSurface, contract, contract_for,
    correction as field_correction, elide_known_nulls, is_public_field, names_interactive_field,
};
pub use input::{Action, Input, PUBLIC_FIELD_NAMES, ShellInput, ShellKind};
pub use model_projection::{model_snapshot_content, rewrites_output};
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub use native::{NewShellTerminalSourceError, ShellTerminalSource, TerminalOwnerSession};
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub use process_provider::NativeShellProcesses;
pub use resolution::{command_environment, resolve_cwd, validate_run_resolved};
pub use schema::{
    DESCRIPTION, SESSION_DESCRIPTION, description_for, input_schema, input_schema_for, process_input_schema,
    session_input_schema,
};
pub use snapshot::{
    SnapshotFormatError, format_snapshot, format_snapshot_with_limit, snapshot_failed, snapshot_state_name,
    status_from_outcome, stop_result_failed,
};
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub use startup_snapshot::{NativeStartupFileStamps, install_native_shell_snapshots};
pub use tool::{ShellTool, shell_process_only_spec};
pub use tty::{ReleaseAgentWriteLeaseError, ShellTerminalWiring, release_agent_write_lease};
pub use validation::validate;
