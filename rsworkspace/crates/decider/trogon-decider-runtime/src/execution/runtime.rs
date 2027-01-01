//! Reusable execution policy and the command-scoped invocation.

mod attempt;
mod command_options;
mod invocation;
mod prepared;

pub use attempt::Attempt;
use command_options::CommandOptions;
pub use invocation::{Invocation, Start};
pub use prepared::Prepared;

use std::borrow::Borrow;

use tracing::Instrument;
use trogon_semconv::{attribute, span};
use trogon_std::{NowV7, UuidV7Generator};

use super::{AdmissionError, ObservedExecution, PreconditionConflictError, Snapshots, WithoutSnapshots, metrics};
use crate::{
    AppendFailure, AppendStreamRequest, CommandAdmission, CommandAuthorizer, ConflictRetryLimit, ReplayBounds,
    ReplayChunkSize, ReplayLimit, StreamAppend, StreamPosition, WithoutAdmission, WithoutAuthorization,
    WritePrecondition,
};

/// The store, execution adapter and policies shared by commands. Each invocation
/// has its own identity, principal and write conditions. Each attempt rebuilds
/// its own state, including on a retry.
#[derive(Clone)]
pub struct DeciderRuntime<
    E,
    D,
    S = WithoutSnapshots,
    G = UuidV7Generator,
    A = WithoutAdmission,
    Auth = WithoutAuthorization,
> {
    store: E,
    adapter: D,
    snapshots: S,
    generator: G,
    admission: A,
    authorizer: Auth,
    bounds: ReplayBounds,
    retry: Option<ConflictRetryLimit>,
}

impl<E, D> DeciderRuntime<E, D> {
    /// Takes an owned or borrowed store and an adapter such as [`super::Native`].
    pub fn new(store: E, adapter: D) -> Self {
        Self {
            store,
            adapter,
            snapshots: WithoutSnapshots,
            generator: UuidV7Generator,
            admission: WithoutAdmission,
            authorizer: WithoutAuthorization,
            bounds: ReplayBounds::default(),
            retry: None,
        }
    }
}

impl<E, D, S, G, A, Auth> DeciderRuntime<E, D, S, G, A, Auth> {
    /// Borrows the underlying store for reads outside command execution.
    pub fn store(&self) -> &E {
        &self.store
    }

    /// Attaches the snapshot store and policy used on every attempt.
    pub fn with_snapshot<Next>(self, snapshots: Next) -> DeciderRuntime<E, D, Next, G, A, Auth> {
        DeciderRuntime {
            store: self.store,
            adapter: self.adapter,
            snapshots,
            generator: self.generator,
            admission: self.admission,
            authorizer: self.authorizer,
            bounds: self.bounds,
            retry: self.retry,
        }
    }

    /// Sets the source of event IDs when neither an explicit event ID nor a command ID is available.
    pub fn with_event_id_generator<Next: NowV7>(self, generator: Next) -> DeciderRuntime<E, D, S, Next, A, Auth> {
        DeciderRuntime {
            store: self.store,
            adapter: self.adapter,
            snapshots: self.snapshots,
            generator,
            admission: self.admission,
            authorizer: self.authorizer,
            bounds: self.bounds,
            retry: self.retry,
        }
    }

    /// Holds one permit from admission through the final attempt.
    pub fn with_admission<Next: CommandAdmission>(self, admission: Next) -> DeciderRuntime<E, D, S, G, Next, Auth> {
        DeciderRuntime {
            store: self.store,
            adapter: self.adapter,
            snapshots: self.snapshots,
            generator: self.generator,
            admission,
            authorizer: self.authorizer,
            bounds: self.bounds,
            retry: self.retry,
        }
    }

    /// Checks the invocation's principal before reading history or starting a guest.
    pub fn with_authorizer<Next>(self, authorizer: Next) -> DeciderRuntime<E, D, S, G, A, Next> {
        DeciderRuntime {
            store: self.store,
            adapter: self.adapter,
            snapshots: self.snapshots,
            generator: self.generator,
            admission: self.admission,
            authorizer,
            bounds: self.bounds,
            retry: self.retry,
        }
    }

    /// Limits total replayed events per attempt, including skipped events.
    pub fn with_replay_limit(mut self, limit: impl Into<Option<ReplayLimit>>) -> Self {
        self.bounds = ReplayBounds::new(limit.into(), self.bounds.chunk_size());
        self
    }

    /// Bounds each read while pinning the entire replay to the first read's tail.
    pub fn with_replay_chunk_size(mut self, size: impl Into<Option<ReplayChunkSize>>) -> Self {
        self.bounds = ReplayBounds::new(self.bounds.limit(), size.into());
        self
    }

    /// Retries classified write conflicts only when the runtime supplied the
    /// revision for a [`WritePrecondition::StreamUnchanged`] command. A retry
    /// reloads history and may produce a different decision or a rejection.
    pub fn with_conflict_retry(mut self, limit: impl Into<Option<ConflictRetryLimit>>) -> Self {
        self.retry = limit.into();
        self
    }

    /// Starts a command. Await it directly or set request metadata first.
    pub fn execute<'a, C>(
        &'a self,
        command: &'a C,
    ) -> Invocation<impl Start<Future = impl Future<Output = ObservedExecution<Result<D::Success, D::Error>>> + Send>>
    where
        C: Sync,
        D: ExecutionAdapter<E, C, S, G> + Sync,
        D::Pending: Send,
        D::StreamId: Sync,
        E: StreamAppend<D::StreamId>,
        S: Sync,
        G: Sync,
        A: CommandAdmission + Sync,
        Auth: CommandAuthorizer<C> + Sync,
    {
        Invocation {
            options: CommandOptions::default(),
            start: move |options| self.run(command, options),
        }
    }

    async fn run<'a, C>(
        &'a self,
        command: &'a C,
        options: CommandOptions,
    ) -> ObservedExecution<Result<D::Success, D::Error>>
    where
        D: ExecutionAdapter<E, C, S, G>,
        E: StreamAppend<D::StreamId>,
        A: CommandAdmission,
        Auth: CommandAuthorizer<C>,
    {
        let span = tracing::info_span!(
            span::DECIDER_EXECUTE_COMMAND,
            stream_id = tracing::field::Empty,
            write_precondition = tracing::field::Empty,
            decision_outcome = tracing::field::Empty,
        );
        let mut observed = None;
        let result = self
            .run_admitted(command, options, &mut observed)
            .instrument(span.clone())
            .await;
        let outcome = match &result {
            Ok(_) => attribute::DecisionOutcome::Decided,
            Err(error) => D::failure_outcome(error),
        };
        span.record(attribute::DECISION_OUTCOME, outcome.as_str());
        ObservedExecution { result, observed }
    }

    async fn run_admitted<'a, C>(
        &'a self,
        command: &'a C,
        options: CommandOptions,
        observed: &mut Option<StreamPosition>,
    ) -> Result<D::Success, D::Error>
    where
        D: ExecutionAdapter<E, C, S, G>,
        E: StreamAppend<D::StreamId>,
        A: CommandAdmission,
        Auth: CommandAuthorizer<C>,
    {
        let _permit = self.admission.admit().map_err(AdmissionError::Overloaded)?;
        self.authorizer
            .authorize_execution(options.principal.as_ref(), command)
            .map_err(AdmissionError::Unauthorized)?;

        let declared = match (options.expect_empty, self.adapter.write_precondition(command)) {
            (false, declared) => declared,
            (true, WritePrecondition::StreamExists) => {
                return Err(
                    AdmissionError::PreconditionConflict(PreconditionConflictError::ExistingWithEmptyStream).into(),
                );
            }
            (true, _) => WritePrecondition::NoStream,
        };
        let mut retries = match (declared, options.expected_revision, self.retry) {
            (WritePrecondition::StreamUnchanged, None, Some(limit)) => limit.as_u32(),
            _ => 0,
        };
        let context = Attempt {
            store: &self.store,
            command,
            snapshots: &self.snapshots,
            generator: &self.generator,
            bounds: self.bounds,
            declared,
            expected_revision: options.expected_revision,
            headers: options.headers,
            command_id: options.command_id,
        };
        loop {
            *observed = None;
            let Prepared {
                stream,
                precondition,
                events,
                pending,
            } = self.adapter.prepare(&context, observed).await?;
            let stream_id = stream.borrow();
            let append = self
                .store
                .append_stream(AppendStreamRequest {
                    stream_id,
                    stream_write_precondition: precondition,
                    events,
                })
                .await;
            match append {
                Ok(response) => {
                    return Ok(self
                        .adapter
                        .committed(&context, stream_id, pending, response.stream_position));
                }
                Err(error)
                    if retries > 0 && self.store.classify_append_failure(&error) == AppendFailure::WriteConflict =>
                {
                    retries -= 1;
                    metrics().conflict_retries.add(1, &[]);
                    tracing::debug!(
                        retries,
                        "another writer advanced the stream; re-reading and deciding again"
                    );
                }
                Err(error) => return Err(D::append_error(error)),
            }
        }
    }
}

impl<'a, E, D, S, P, Spawn, F, G, A, Auth> DeciderRuntime<E, D, Snapshots<'a, S, P, Spawn, F>, G, A, Auth> {
    /// Schedules native snapshot writes after a successful append.
    pub fn with_task_runtime<Next>(
        self,
        scheduler: Next,
    ) -> DeciderRuntime<E, D, Snapshots<'a, S, P, Next, F>, G, A, Auth> {
        self.map_snapshots(|snapshots| snapshots.schedule_snapshot_tasks_with(scheduler))
    }

    /// Chooses how to recover from an unusable native snapshot.
    pub fn with_snapshot_failure_policy<Next>(
        self,
        policy: Next,
    ) -> DeciderRuntime<E, D, Snapshots<'a, S, P, Spawn, Next>, G, A, Auth> {
        self.map_snapshots(|snapshots| snapshots.with_snapshot_failure_policy(policy))
    }

    fn map_snapshots<Next>(
        self,
        f: impl FnOnce(Snapshots<'a, S, P, Spawn, F>) -> Next,
    ) -> DeciderRuntime<E, D, Next, G, A, Auth> {
        DeciderRuntime {
            store: self.store,
            adapter: self.adapter,
            snapshots: f(self.snapshots),
            generator: self.generator,
            admission: self.admission,
            authorizer: self.authorizer,
            bounds: self.bounds,
            retry: self.retry,
        }
    }
}

/// Implements the command-specific part of [`DeciderRuntime::execute`].
///
/// Each attempt starts with fresh state. The adapter replays the stream,
/// resolves the write condition and prepares events. Only the runtime appends
/// the batch, so native and WASM commands follow the same retry rules.
pub trait ExecutionAdapter<E, C, S, G>
where
    E: StreamAppend<Self::StreamId>,
{
    /// Stream identifier accepted by the store.
    type StreamId: ?Sized;
    /// Provisional result retained until the append succeeds.
    type Pending;
    /// Result returned to the caller after a successful append.
    type Success;
    /// Failures exposed to the caller, including admission and storage errors.
    type Error: From<AdmissionError>;

    /// Returns the concurrency requirement declared by the command.
    fn write_precondition(&self, command: &C) -> WritePrecondition;
    /// Classifies failures for the command execution span.
    fn failure_outcome(error: &Self::Error) -> attribute::DecisionOutcome;
    /// Preserves the store error after any eligible retries are exhausted.
    fn append_error(error: E::Error) -> Self::Error;
    /// Returns a borrowed or owned stream ID and the decision for this attempt.
    /// Set `observed` as soon as the stream's high-watermark is known.
    fn prepare(
        &self,
        context: &Attempt<'_, E, C, S, G>,
        observed: &mut Option<StreamPosition>,
    ) -> impl Future<Output = Result<Prepared<impl Borrow<Self::StreamId> + Send, Self::Pending>, Self::Error>> + Send;
    /// Publishes any scheduled snapshot and returns the acknowledged result.
    fn committed(
        &self,
        context: &Attempt<'_, E, C, S, G>,
        stream_id: &Self::StreamId,
        pending: Self::Pending,
        position: StreamPosition,
    ) -> Self::Success;
}
