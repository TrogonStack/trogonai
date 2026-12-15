//! The runtime terminal domain.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the terminal engine, native session, tmux session and host modules each name the others' error and value types and call back into one another, so the coupling runs both ways by design"
    )
)]

pub mod action_executor;
pub mod attention;
pub mod authority;
pub mod checkpoint;
pub mod client;
mod constants;
pub mod cursor;
pub mod direct_runtime;
pub mod engine;
pub mod frame;
pub mod host;
pub mod host_policy;
pub mod input;
pub mod lifecycle;
pub mod limits;
pub mod managed_observer;
pub mod message;
pub mod monitor;
pub mod native_session;
pub mod operation;
pub mod protocol;
pub mod recovery;
pub mod render;
pub mod request;
pub mod result;
pub mod shell;
pub mod store;
pub mod text;
pub mod tmux_session;
pub mod ui_projection;

pub use action_executor::execute;
pub use attention::{
    ActorRole, Attention, AttentionState, InvalidAttentionState, InvalidAttentionStateError, WriteLease,
};
pub use authority::{
    AllowedControls, AuthorityClaim, AuthorityGeneration, AuthorityGenerationExhausted,
    AuthorityGenerationExhaustedError, AuthorityGrant, EmptyProof, EmptyProofError, HolderProof, InvalidAuthorityGrant,
    InvalidAuthorityGrantError, InvalidProcessOwner, InvalidProcessOwnerError, OwnerCatalogAuthorityClaim,
    OwnerCatalogPrincipal, OwnerCatalogProof, Principal, ProcessOwner, RepeatedProbeAuthority, TerminalLifetime,
    TransportRole,
};
pub use checkpoint::{
    CheckpointChecksum, CheckpointEnvelope, CheckpointMismatch, CheckpointMismatchError, CheckpointTooLarge,
    CheckpointTooLargeError, ScreenRecovery, ScreenUnavailableReason,
};
pub use cursor::{
    InvalidRawGap, InvalidRawGapError, InvalidRawRange, InvalidRawRangeError, RawCursor, RawGap, RawRange,
};
pub use frame::{
    FrameHeader, FrameReadError, HEADER_LEN, InvalidFrameHeader, InvalidFrameHeaderError, InvalidFramePayload,
    InvalidFramePayloadError, UnreadableFrame, UnreadableFrameError, UnsendableFrame, UnsendableFrameError,
    decode_frame, encode_frame, project_result_for_capabilities, read_frame, write_frame,
};
pub use host_policy::{
    ConnectionEvidence, IdentityEvidence, IdleFacts, LockEvidence, OUTCOME_CAPACITY, PendingRequestRefused,
    PendingRequestRefusedError, PendingRequests, QUEUE_CAPACITY, QueueAdmission, QueueFacts, Reconciliation, RunState,
    classify_queue_admission, classify_reconciliation, idle_eligible,
};
pub use input::{
    ClosePolicy, ControlInput, InvalidControlInput, InvalidControlInputError, InvalidWritePayload,
    InvalidWritePayloadError, NamedKey, Signal, WritePayload,
};
pub use lifecycle::{Action, InvalidLifecycleTransition, InvalidLifecycleTransitionError, Lifecycle, LifecycleEvent};
pub use limits::bounded_text;
pub use message::{
    CorrelationId, HostEvent, HostMessage, InvalidMessageEnvelope, InvalidMessageEnvelopeError, MessageEnvelope,
    MessageKind, MessageKindMismatch, MessageKindMismatchError, MessagePayload,
};
pub use monitor::{MonitorLifetime, NotifySchedule};
pub use operation::{
    AuthorityPreparation, HeldClaim, MissingTerminalAuthority, MissingTerminalAuthorityError, ProofSource,
    TerminalBackend, UnmintableAuthority, UnmintableAuthorityError, mint_start_persistence,
};
pub use protocol::{
    IncompatibilityReason, InvalidProtocolHello, InvalidProtocolHelloError, InvalidProtocolRange,
    InvalidProtocolRangeError, NegotiatedProtocol, Negotiation, ProtocolCapabilities, ProtocolHello,
    ProtocolIncompatibility, ProtocolRange,
};
pub use recovery::{
    CheckpointEvidence, Decision, Disposition, HostEvidence, ProcessEvidence, RecordEvidence, RecoveryFacts, reconcile,
};
pub use render::{
    CellColor, CellKind, CellStyle, CursorShape, Dimensions, InvalidDimensions, InvalidDimensionsError,
    InvalidRenderSnapshot, InvalidRenderSnapshotError, MAX_RENDER_CELLS, RenderCell, RenderCursor, RenderSnapshot,
    TerminalModes,
};
pub use request::{
    ActionRequest, CloseRequest, InspectRequest, InvalidSessionTimeout, InvalidSessionTimeoutError, ListFilters,
    MisplacedPersistence, MisplacedPersistenceError, NotAHumanGrant, NotAHumanGrantError, ReadRequest, ResizeRequest,
    ScreenRequest, SessionTimeout, SignalRequest, StartPersistence, StartRequest, StartTarget, StartWait, WaitRequest,
    WriteIntent, WriteRequest,
};
pub use result::{
    ActionOutcome, ActionResult, CloseResult, InspectResult, InvalidOutputPosition, InvalidOutputPositionError,
    InvalidReadResult, InvalidReadResultError, ListResult, OutputPosition, ReadResult, ResizeResult, ReturnOutcome,
    ScreenResult, SessionFacts, SignalResult, StartResult, StructuredError, StructuredErrorCode, TooManyAcceptedBytes,
    TooManyAcceptedBytesError, TooManySessions, TooManySessionsError, WaitResult, WriteResult,
};
pub use shell::{Backend, PersistenceLevel, PollSchedule, ReturnCondition, ShellSpec};
pub use text::{
    AbsolutePath, AuthorityText, CommandText, MatchPattern, NotAbsolutePath, NotAbsolutePathError, NotBoundedText,
    NotBoundedTextError, ShellPath,
};
pub use ui_projection::{BackgroundStatus, Projection, Row, RowLabel, background_status};
