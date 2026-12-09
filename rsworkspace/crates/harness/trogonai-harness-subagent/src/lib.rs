#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! The subagent domain: what a child session is, and what may be asked of one.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the manager, the stores that persist what it decides, the tool host, the managed owner and the projections each name the others' error and value types, so the coupling runs both ways by design"
    )
)]
#![doc(html_no_source)]

pub mod admission;
pub mod approval_persistence;
pub mod approval_registry;
pub mod authority;
pub mod child_limit;
pub mod child_state;
pub mod child_visibility;
pub mod child_worktree;
pub mod command;
pub mod communication;
pub mod communication_manager;
pub mod communication_store;
pub mod configuration;
pub mod control_store;
pub mod create_store;
pub mod event;
pub mod execution;
pub mod fingerprint;
pub mod lifecycle;
pub mod limits;
pub mod live_metrics;
pub mod managed_owner;
pub mod manager;
pub mod model_contract;
pub mod name;
pub mod notification;
pub mod operation;
pub mod outcome;
pub mod paging;
pub mod parent_delivery_projector;
pub mod provider;
pub mod queue;
pub mod relationship_index;
pub mod resume_admission;
pub mod text;
pub mod tool_host;
pub mod ui_projection;
pub mod ui_projection_chat;
pub mod validation;
pub mod work_events;

pub use admission::{AdmissionError, AdmissionInput, AdmissionSnapshot};
pub use child_worktree::{ChildWorktree, WorktreeReport};
pub use command::{
    Command, CommandInput, ConfigureCommand, ConfigureInput, CreateCommand, CreateInput, InspectCommand, InspectInput,
    InspectSection, InspectWait, InspectWaitInput, InspectWaitUntil, LifecycleCommand, LifecycleInput, MessageCommand,
    MessageInput, MessageMilestoneInput, MessageSendInput, RelationshipAction, RelationshipCommand, RelationshipInput,
};
pub use configuration::{ChildAccess, ChildIsolation, Configuration};
pub use event::{Event, EventKind};
pub use fingerprint::{
    OperationFingerprint, OperationFingerprintInput, OperationRequestFingerprintInput, RequestFingerprint,
};
pub use lifecycle::{LifecycleAction, Mode, State, TransitionError, next_lifecycle_state, state_after_restart};
pub use live_metrics::{LiveMetrics, Snapshot as LiveMetricsSnapshot};
pub use name::{OperationId, SubagentName};
pub use notification::{NotificationPolicy, NotificationPolicyInput, StopCondition, TerminalEvents};
pub use operation::{
    BoundOperationIdentity, OperationIdentityAuthority, OperationIdentitySource, OperationReceipt, OutcomeCode,
    ReceiptIdentity,
};
pub use outcome::{ErrorCode, MAX_ERROR_CODE_BYTES, Outcome, OutcomeReport, OutcomeStatus};
pub use paging::{Cursor, PageDecision, PageLimit, PageWindow, decide_page};
pub use provider::SubagentProvider;
pub use queue::{QueueStatus, QueuedMessage};
pub use text::{CancellationReason, RootUserEvidence};
pub use validation::ValidationError;

/// Typed scheduler persistence capabilities.
pub mod scheduler_persistence;

pub mod relationship_persistence;

/// Typed Manager backend issuance.
pub mod manager_persistence;
