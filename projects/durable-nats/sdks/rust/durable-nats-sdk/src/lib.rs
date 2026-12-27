//! # durable-nats-sdk
//!
//! Client-side SDK for the `durable-nats` durable execution server.
//!
//! ## Quick start
//!
//! ```no_run
//! # async fn example() -> anyhow::Result<()> {
//! use durable_nats_sdk::client::{Client, ClientConfig};
//!
//! // Connect to the durable-nats server
//! let client = Client::connect(ClientConfig::new("nats://127.0.0.1:4222", "http://127.0.0.1:8080")).await?;
//!
//! // Start a workflow instance
//! let handle = client
//!     .workflows()
//!     .start("my-workflow-1", "my-function", &serde_json::json!({"key": "value"}))
//!     .await?;
//!
//! // Wait for the result
//! let _value = handle.await_result().await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Architecture
//!
//! ```text
//! Client (client.rs)
//!   ├── ObjectHandle (objects.rs)    - keyed state, views and command receipts
//!   ├── WorkflowClient (client.rs)    - workflows().start() / workflows().get()
//!   ├── PromiseClient (promises.rs)   - low-level promise CRUD + handle polling/listener
//!   ├── ScheduleClient (schedules.rs) - cron schedule CRUD
//!   ├── SignalClient (signals.rs)     - durable signal inbox send/receive/bind/receipt/close
//!   ├── replay (replay.rs)            : read-only replay debugger
//!   ├── engine (engine.rs)            : responding-instance discovery
//!   ├── Worker (worker.rs)            - heartbeat, retry, acquire/fulfill/suspend
//!   │     └── DurableEngine (durable.rs) - child-ID sequencing, cache preload, suspend
//!   │     └── Context (context.rs)    - ctx.step / ctx.sleep / ctx.rpc / ctx.detached
//!   └── Transport (network.rs)        - typed JSON over Network trait
//!         ├── NatsNetwork             - async-nats publish/subscribe
//!         └── LocalNetwork            - in-process state machine (no Docker needed)
//! ```

pub mod cancellation;
mod canonical;
pub mod client;
pub mod codec;
pub mod connect_network;
pub mod context;
pub mod durable;
pub mod engine;
pub mod error;
pub mod events;
pub mod local_network;
pub mod network;
pub mod objects;
pub mod promises;
#[cfg(feature = "payload-protection")]
pub mod protection;
pub mod provider;
pub mod recorded;
pub mod replay;
pub mod retry;
pub mod schedules;
pub mod signals;
pub mod wire;
pub mod worker;

#[doc(hidden)]
pub mod __test_resource_counters;

// Re-export the most commonly used items at the crate root.
pub use cancellation::{
    CancelChildSummary, CancelCleanup, CancelDetachedSummary, CancelEffect, CancelLease,
    CancelOptions, CancelReason, CancelReconciliation, CancelRequestResult, CancelRunOptions,
    CancelWorkerAck, CancellationClient, CancellationNotice, CancellationRecord, CancellationStage,
    CancellationStatus, CancellationWinner, CleanupHookResult, CleanupOutcome, EffectCertainty,
    IntoCleanupEffect, ReconcileOptions, ReconcileOutcome, RunCancellation,
    DEFAULT_CLEANUP_TIMEOUT, RUN_CANCELLATION_CAPABILITY,
};
pub use client::{Client, ClientConfig, StartOptions, WorkflowStartOptions};
pub use context::{ChildOptions, Race, RaceOutcome};
pub use engine::{
    discover, discover_engine, EngineInfo, EngineRequirements, ENGINE_INFO_CAPABILITY,
    ENGINE_INFO_KIND, ENGINE_INFO_SCOPE, SETTLEMENT_SEQUENCE_CAPABILITY,
    TASK_RETRY_ACCOUNTING_CAPABILITY,
};
pub use error::{ClientError, PayloadLimitKind, Result, PAYLOAD_TOO_LARGE_CODE};
pub use events::{
    HandlerOutcome, OwnershipLossReason, WorkerEventObserver, WorkerEventStats,
    WorkerOperationalEvent, DEFAULT_OBSERVER_QUEUE_CAPACITY, OBSERVER_SHUTDOWN_BOUND,
    SUSPENSION_TRACKING_CAPACITY,
};
pub use objects::{
    ActorAddress, ActorClient, ActorContext, ActorInspection, ActorInspectionEntry,
    ActorInstruction, ActorInvocation, ActorMessage, ActorStatus, ActorWorker, ObjectContext,
    ObjectDefinition, ObjectHandle, ObjectTurnOptions, ObjectViewContext,
    OBJECT_COORDINATION_CAPABILITY, OBJECT_INVOKE_CAPABILITY, OBJECT_STATE_CAPABILITY,
    OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY,
};
#[cfg(feature = "payload-protection")]
pub use protection::{KeyAlias, KeyEntry, OriginProtection, PayloadCodec, PayloadProtection};
pub use provider::ProviderKey;
pub use recorded::{
    EpochMillis, UnitInterval, Uuid, FLUSH_FUNCTION, NOW_FUNCTION, RANDOM_FUNCTION,
    RESERVED_PREFIX, UUID_FUNCTION,
};
pub use signals::{
    SignalBindOptions, SignalClient, SignalReceiveOptions, SignalSendOptions,
    SIGNAL_INBOX_CAPABILITY,
};
pub use worker::{WorkerClosedReason, WorkerReadiness, WorkerTransport};
