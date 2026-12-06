//! Everything the person in front of the runtime is in the middle of.

#![forbid(unsafe_code)]

pub mod app_callbacks;
pub mod app_commands;
pub mod app_input_runtime;
pub mod app_permission_runtime;
pub mod app_provider_runtime;
pub mod app_provider_set;
pub mod app_session_runtime;
pub mod app_worker_runtime;
pub mod constants;
pub mod input_approval_runtime;
pub mod input_completion_runtime;
pub mod input_history_runtime;
pub mod input_limit_feedback;
pub mod input_paste_runtime;
pub mod input_submit_runtime;
pub mod provider_picker_runtime;
pub mod runtime;

pub use runtime::Runtime;
