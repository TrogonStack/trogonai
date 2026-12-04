//! Typed JSON mirrors of the wasmCloud v2 `wasmcloud.runtime.v2` protobuf messages a washlet speaks
//! over its NATS host API, for only the messages this worker needs.
//!
//! Source: `proto/wasmcloud/runtime/v2/{workload,workload_service,host_heartbeat,wit_interface}.proto`
//! of wasmCloud/wasmCloud, identical for these messages at tags `v2.7.0` (the `wash` 2.7.0 host
//! these were verified against) and `v2.12.3` (the runtime Cosmonic Desktop 0.5.33 ships).
//!
//! The mapping is the protobuf JSON one the host uses: lowerCamelCase field names, enums as their
//! proto names, 64-bit integers as strings, and default values omitted when encoding and optional
//! when decoding.

mod component;
mod host_heartbeat;
mod local_resources;
mod service;
mod u64_string;
mod wit_interface;
mod wit_world;
mod workload;
mod workload_start_request;
mod workload_state;
mod workload_status;
mod workload_status_request;
mod workload_status_response;

pub use component::Component;
pub use host_heartbeat::HostHeartbeat;
pub use local_resources::LocalResources;
pub use service::Service;
pub use wit_interface::WitInterface;
pub use wit_world::WitWorld;
pub use workload::Workload;
pub use workload_start_request::WorkloadStartRequest;
pub use workload_state::WorkloadState;
pub use workload_status::WorkloadStatus;
pub use workload_status_request::{WorkloadStatusRequest, WorkloadStopRequest};
pub use workload_status_response::{WorkloadStartResponse, WorkloadStatusResponse, WorkloadStopResponse};
