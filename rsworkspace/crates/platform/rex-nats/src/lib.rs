#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![doc = include_str!("../README.md")]

pub mod authorizer;
pub mod config;
pub mod constants;
pub mod event_sink;
pub mod events;
pub mod projection;
mod projection_state;
pub mod rex_client;
mod rex_wire;
pub mod service;
pub mod signals;
pub mod subjects;

mod adapter;

pub use adapter::{Adapter, AdapterError};
pub use authorizer::{
    AuthorizationRequest, Authorizer, Decision, DefaultAuthorizer, DenyAllAuthorizer, Grant, GrantParseError, GrantSet,
};
pub use config::{ConfigError, GrantConfig, RexNatsConfig, Settings};
pub use event_sink::{
    EventSink, EventSinkError, JetStreamEventSink, NormalizedEvent, PublishReceipt, StreamValidationError,
    expected_stream_config, validate_event_stream,
};
pub use events::{
    EnrichmentError, EventContext, EventEnrichment, EventNormalizer, HeldState, NoEnrichment, NormalizeError,
};
pub use projection::{
    EventPipeline, HostRevision, InMemoryProjection, PipelineError, Projection, ProjectionConfig, ProjectionError,
    ProjectionState, RebuildOutcome, RebuildReason, RexBlockState, RexClientStateSource, RexSessionState, RexState,
    SnapshotId, SnapshotPage, SnapshotRequest, StateEpoch, StateSource, StateSourceError,
};
pub use rex_client::{
    AdapterRexMapping, KeyLoweringError, Reconnect, ReconnectSignal, RexAdapterMethod, RexClient, RexClientError,
    RexConnection, RexControlClient, RexEndpoint, RexEvent, RexEventStream, RexMethod, RexMethodError, RexReply,
    RexRequest, SessionCreateRequest, SessionNewSplitRequest, SessionNewWindowRequest, TerminalBlobReadRequest,
    TerminalFormatRequest, TerminalWriteRequest, adapter_method_mappings, lower_block_event, lower_key_stroke,
    lower_key_strokes,
};
pub use service::{RexAdapterService, RexAdapterServiceConfig, ServiceError as RexAdapterServiceError};
pub use signals::{CoreSignalPublisher, SignalError, SignalPublisher};
pub use subjects::{
    AdapterMethod, BlockKey, EventKind, EventSubject, EventTarget, EventTargetKind, HostAlias, RequestSubject,
    SessionKey, SignalKind, SignalSubject, SubjectError, SubjectTarget, TargetKind, WindowKey,
};
