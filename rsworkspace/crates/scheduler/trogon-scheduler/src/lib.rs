#![cfg_attr(dylint_lib = "trogon_dylint_lints", deny(redundant_error_mapping))]
#![cfg_attr(
    any(test, feature = "test-support"),
    allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]
#![cfg_attr(
    all(dylint_lib = "trogon_dylint_lints", feature = "postgres"),
    expect(
        acyclic_modules,
        reason = "a query reads the rows its projection writes and the projector is defined against the query's row types"
    )
)]

//! Generic scheduling control plane backed by native NATS scheduled messages.

#[cfg(feature = "command-host")]
pub mod command_host;
pub mod commands;
pub mod config;
pub mod constants;
pub mod error;
pub mod kv;
pub mod leadership;
pub mod nats;
pub mod processor;
mod projections;
pub mod queries;
#[cfg(feature = "command-host")]
pub mod query_host;
mod schedule_owner;
pub mod store;
pub(crate) mod telemetry;

#[cfg(any(test, feature = "test-support"))]
pub mod mocks;

pub use commands::{
    CreateSchedule, CreateScheduleDecideError, EvolveError, PauseSchedule, PauseScheduleError,
    RecordScheduleOccurrence, RecordScheduleOccurrenceError, RemoveSchedule, RemoveScheduleError, ResumeSchedule,
    ResumeScheduleError, ScheduleNextOccurrence, ScheduleNextOccurrenceError, ScheduleOutcome,
};
pub use config::ScheduleWriteCondition;
pub use constants::{SCHEDULES_BUCKET, SCHEDULES_CHECKPOINT_KEY};
pub use error::{ScheduleSpecError, SchedulerError};
#[cfg(feature = "postgres")]
pub use projections::{
    PostgresRootCert, PostgresSchedulesProjection, PostgresTls, PostgresTlsError, PostgresUrl, PostgresUrlError,
    SchedulesProjector, UnverifiedSslMode,
};

/// Query entry points for the Postgres projection.
#[cfg(feature = "postgres")]
pub mod projection_queries;
pub use queries::read_model::{
    MessageContent, MessageEnvelope, MessageHeaders, MessageHeadersError, Schedule, ScheduleDetails,
    ScheduleEventDelivery, ScheduleEventSamplingSource, ScheduleEventSchedule, ScheduleEventStatus,
};
pub use queries::{GetSchedule, GetScheduleCommand, ListSchedules, ListSchedulesCommand, ScheduleId, ScheduleIdError};
pub use queries::{get_schedule, get_schedule_for_owner, list_schedules, list_schedules_for_owner};
pub use schedule_owner::ScheduleOwner;
pub use store::{Store, connect_store, open_command_snapshot_bucket};
pub use trogon_decider_runtime::{
    AdmissionError, CommandError, CommandResult, CommandSuccess, DecisionError, EncodeError, ReplayError, StoreError,
    StreamWritePrecondition,
};
pub use trogonai_proto::scheduler::schedules::{
    DeliveryKind, ScheduleEventCase, ScheduleEventPayloadError, ScheduleKind, ScheduleStatusKind, SourceKind,
    projections_v1, state_v1, v1,
};
