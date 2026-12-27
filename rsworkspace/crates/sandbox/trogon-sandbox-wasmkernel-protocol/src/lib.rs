//! Framed messages between the wasmkernel worker and its per-lease host process.
//!
//! The worker writes [`WorkerMessage`] frames to the host's stdin and reads [`HostMessage`] frames from its stdout.
//! This crate has no wasmtime dependency, so the worker can speak the protocol without linking the engine.

mod capacities;
mod command;
mod command_error;
mod constants;
mod env;
mod env_error;
mod error_code;
mod exit;
mod exited;
mod frame;
mod frame_error;
mod frame_prefix;
mod guest_path;
mod guest_path_error;
mod host_message;
mod opened;
mod output_limit;
mod payload_carrier;
mod protocol_version;
mod request_id;
mod run_request;
mod time_limit;
mod time_limit_error;
mod who;
mod worker_message;

pub use capacities::Capacities;
pub use command::Command;
pub use command_error::CommandError;
pub use env::Env;
pub use env_error::EnvError;
pub use error_code::ErrorCode;
pub use exit::Exit;
pub use exited::Exited;
pub use frame::Frame;
pub use frame_error::FrameError;
pub use frame_prefix::FramePrefix;
pub use guest_path::GuestPath;
pub use guest_path_error::GuestPathError;
pub use host_message::HostMessage;
pub use opened::Opened;
pub use output_limit::OutputLimit;
pub use payload_carrier::PayloadCarrier;
pub use protocol_version::ProtocolVersion;
pub use request_id::RequestId;
pub use run_request::RunRequest;
pub use time_limit::TimeLimit;
pub use time_limit_error::TimeLimitError;
pub use who::Who;
pub use worker_message::WorkerMessage;
