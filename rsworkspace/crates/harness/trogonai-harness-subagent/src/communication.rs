//! The durable record of everything a child session and its parent said to each
//! other, and everything either of them is still waiting on.
//!
//! One [`Ledger`] belongs to one child. It holds the deliveries that child has
//! produced, a cursor per reader of those deliveries, the reporting timers still
//! running, the approvals still outstanding, and the tool grants the child has
//! been given. Every mutation on it is a pure function of the record and its
//! argument: nothing here reads a clock, touches a file, or allocates a session.
//! That is what makes the record replayable, and it is why the capacity rules
//! below are written as byte budgets rather than as "whatever fits".

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the ledger, its deliveries, approvals, budgets and canonical encoding each name the others' types and charge rules, so the coupling runs both ways by design"
    )
)]

mod approval;
mod budget;
pub(crate) mod canonical;
mod cursor;
mod delivery;
mod fingerprint;
mod ledger;
mod parent;
mod replay;
mod text;
mod work;

use trogonai_harness_workspace::MAX_PATH_BYTES;

use crate::limits::{MAX_ADMISSION_ITEMS, MAX_MESSAGE_BYTES, MAX_PAGE_LIMIT};

pub use approval::{
    AdmissionGrants, Approval, ApprovalContext, ApprovalDecision, ApprovalInput, ApprovalKind, ApprovalRejection,
    ApprovalResolution, ApprovalResponse, ApprovalStatus, ApprovalSubject, Invalidation, LiveAuthority,
    RegisterApproval, RelationshipApproval, ResolvedStatus, ToolAuthorityDecision,
};
pub use budget::CanonicalBudgetUsage;
pub use cursor::{ConsumerCursor, PartialMessage, Projection, RetentionTarget};
pub use delivery::{
    AppendResult, Delivery, DeliveryInput, DeliveryKind, DeliveryPayload, Page, PageLimit, TerminalState, ToolActivity,
    ToolActivityPhase,
};
pub use fingerprint::{
    IdentityFingerprint, PreparedFingerprint, stable_approval_id, stable_delivery_id, stable_interval_delivery_id,
    stable_tool_activity_id,
};
pub use ledger::{InvalidLedger, InvalidLedgerError, Ledger, MutationError};
pub use parent::{
    BoundaryDecision, ParentAcknowledgement, ParentApprovalPart, ParentDeliveryKind, ParentDeliveryPart,
    ParentDeliveryPayload, ParentDeliveryState, ParentMessagePart, ParentPage, RenderError, render_trusted_context,
};
pub use replay::{OperationReplay, ReplayWindow};
pub use text::{
    ActivityToolName, ApprovalProjection, ConsumerId, DeliveryContent, NotBoundedText, NotBoundedTextError,
};
pub use work::{PollDecision, WorkNotification};

pub(crate) use canonical::wire_record_json;
pub(crate) use ledger::LedgerParts;

mod constants;

pub use constants::{
    CAPACITY_CONTRACT_VERSION, MAX_ACTIVE_WORK_NOTIFICATION_BYTES, MAX_ACTIVE_WORK_NOTIFICATIONS,
    MAX_APPROVAL_PROJECTION_BYTES, MAX_APPROVALS, MAX_AUTHORITY_GRANT_BYTES, MAX_AUTHORITY_GRANTS,
    MAX_CONSUMER_CURSOR_BYTES, MAX_CONSUMERS, MAX_DELIVERIES, MAX_DELIVERY_CONTENT_BYTES, MAX_DELIVERY_PAGE,
    MAX_IRREDUCIBLE_CANONICAL_BYTES, MAX_LIVE_APPROVAL_BYTES, MAX_LIVE_APPROVALS,
    MAX_RETAINED_DELIVERY_CANONICAL_BYTES, MAX_RETENTION_TARGET_BYTES, MAX_RETENTION_TARGETS,
    MAX_TRUSTED_CONTEXT_BYTES,
};
