#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Production host runtime for compiled WASM Trogon decider components.
//!
//! This crate loads a compiled `trogon:decider@0.8.0` component, structurally
//! enforces that it declares zero imports, and executes commands against it
//! end to end: replaying stream history into a fresh guest session, deciding
//! the command, appending the resulting events, and best-effort snapshotting
//! guest state.
//!
//! # Host execution
//!
//! Pass [`Wasm::new`] a loaded module and use it as the adapter in
//! [`trogon_decider_runtime::DeciderRuntime::new`]. The runtime handles admission,
//! authorization, append and conflict retry. The adapter reads the command
//! descriptor, rebuilds guest state, and returns the events encoded by the
//! guest. Its state remains in the guest until the session is dropped.
//!
//! # Zero-import enforcement
//!
//! `trogon-decider-sim` enforces zero imports for tests by shelling out to
//! `wasm-tools`, a dev-time binary that production hosts will not have
//! installed. This crate enforces the same contract structurally instead: at
//! load time it instantiates the component against an empty
//! `wasmtime::component::Linker`. A component that declares any import fails
//! resolution against that empty linker, so only a zero-import component can
//! load. See [`module::LoadWasmDeciderError::ForbiddenImports`].
//!
//! # Snapshot identity
//!
//! [`trogon_decider_runtime::SnapshotType::snapshot_type`] is a static function, so it
//! cannot see a runtime-loaded module's identity. This crate uses one fixed
//! [`OpaqueSnapshotPayload`] snapshot type for every WASM module and instead
//! folds module identity into the snapshot id: see [`WasmSnapshotId`]. A
//! module version bump changes the id every snapshot lookup uses, so an old
//! snapshot is simply not found and execution falls back to a full replay.
//!
//! # Snapshot cadence and recovery
//!
//! [`WithSnapshotStore::new`] takes a host-selected
//! [`trogon_decider_runtime::SnapshotCadence`] for the whole execution, including retries.
//! `Never` allows reading snapshots while disabling all writes, including repairs.
//!
//! The default policy fails the command if a snapshot cannot be read, lies ahead
//! of the stream, or fails to restore in the guest. The last case surfaces as
//! [`WasmCommandError::InvalidSnapshot`]. A policy can match
//! [`SnapshotRestoreError::DecodeFailed`] or [`SnapshotRestoreError::InvalidState`]
//! to choose which failures warrant a full replay. Opt into recovery for all three with
//! [`WithSnapshotStore::with_snapshot_failure_policy`] and
//! [`trogon_decider_runtime::DiscardAndReplaySnapshotFailure`]. Recovery respects
//! replay limits and refreshes an enabled snapshot after a successful append.
//!
//! # Runtime rollout
//!
//! [`DeciderRegistry`] is immutable once built: swapping in a new module
//! version means building and installing a whole new registry. Callers that
//! need to change routes while commands are in flight, without dropping
//! executions already dispatched against the old routes, should build a
//! [`DeciderRegistryHandle`] instead (via [`DeciderRegistryBuilder::build_handle`]
//! or [`DeciderRegistryHandle::from`]). See its type-level docs for the
//! atomicity guarantee the handle provides and for what a version swap means
//! for a stream's snapshots.

mod command_spec;
mod command_type;
mod constants;
mod engine;
mod execution;
mod guest_command_diagnostic;
mod module;
mod module_name;
mod module_version;
mod opaque_snapshot;
mod registry;
mod snapshot_id;

#[cfg(test)]
mod test_doubles;
#[cfg(test)]
mod test_fixture;

pub use command_spec::WasmCommandSpec;
pub use command_type::{CommandType, CommandTypeError};
pub use constants::{
    DEFAULT_EPOCH_TICK_INTERVAL, DEFAULT_EPOCH_TICKS_PER_CALL, DEFAULT_FUEL_PER_CALL, DEFAULT_MAX_CONCURRENT_SESSIONS,
    DEFAULT_MAX_INSTANCES_PER_SESSION, DEFAULT_MAX_MEMORIES_PER_SESSION, DEFAULT_MAX_MEMORY_BYTES,
    DEFAULT_MAX_TABLE_ELEMENTS, DEFAULT_MAX_TABLES_PER_SESSION,
};
pub use engine::{WasmDeciderEngine, WasmEngineConfig, WasmEngineError};
pub use execution::{
    ReplayContext, Wasm, WasmCommandError, WasmCommandSuccess, WasmExecutionSnapshots, WasmLoadReplayError,
    WasmLoadReplayResult, WasmSnapshotFailureContext, WasmSnapshotFailurePolicy, WithSnapshotStore,
};
pub use guest_command_diagnostic::GuestCommandDiagnostic;
pub use module::{InvalidDescriptorError, LoadWasmDeciderError, WasmDeciderModule};
pub use module_name::{ModuleName, ModuleNameError};
pub use module_version::{ModuleVersion, ModuleVersionError};
pub use opaque_snapshot::OpaqueSnapshotPayload;
pub use registry::{
    ActivatedRoute, DeciderRegistry, DeciderRegistryBuilder, DeciderRegistryHandle, RegisterModuleError, RetiredRoute,
    RouteInfo, UnknownCommandTypeError,
};
pub use snapshot_id::WasmSnapshotId;
pub use trogon_decider_wit::host::{ErrorDetails, EvolveError, SnapshotRestoreError};
