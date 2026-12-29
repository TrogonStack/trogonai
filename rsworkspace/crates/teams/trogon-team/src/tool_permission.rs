//! Durable one-use human tool-permission decision for a managed Team turn.
//!
//! One stream holds the Agent's request, the Person's terminal choice, and at
//! most one consume of an approve-once decision. The trusted host supplies live
//! attachment and Person authorization; this module never looks them up. Expiry
//! is derived on reads and enforced when deciding or consuming. Snapshots never
//! authorize progress. Digests replace raw arguments and sensitive text. Live
//! authority must be rechecked before a host consumes an approval.

mod codec;
mod constants;
mod consume;
mod decide;
mod domain;
mod error;
mod events;
mod request;
mod state;
mod withdraw;

pub use constants::{TOOL_PERMISSION_HISTORY_LIMIT, TOOL_PERMISSION_MAX_LIFETIME_MS};
pub use consume::{ConsumeToolPermission, ConsumeToolPermissionParams};
pub use decide::{DecideToolPermission, DecideToolPermissionParams};
pub use domain::{
    AgentId, AttachmentId, CallerId, ManagedSessionId, NativeSessionId, PersonId, ToolCallId, ToolPermissionDecision,
    ToolPermissionScope, ToolPermissionStreamId, UnixMillis,
};
pub use error::ToolPermissionError;
pub use events::{
    ToolPermissionConsumed, ToolPermissionDecided, ToolPermissionEvent, ToolPermissionRequested,
    ToolPermissionWithdrawn,
};
pub use request::{RequestToolPermission, RequestToolPermissionParams};
pub use state::{ToolPermissionPhase, ToolPermissionSnapshot, ToolPermissionState, ToolPermissionStatus};
pub use withdraw::WithdrawToolPermission;
