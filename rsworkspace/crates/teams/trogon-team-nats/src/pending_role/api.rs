use std::num::NonZeroU32;

use async_nats::jetstream;
use futures::{StreamExt as _, stream};
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandId, Decider, Evolve, ReadFrom, ReadStreamRequest,
    ReplayLimit, StreamAppend, read_stream_for_execution,
};

use super::PendingRoleError;
use super::aggregate::PendingRoleAggregate;
use super::config::PendingRoleStoreConfig;
use super::constants::{ENQUEUE_NAMESPACE, LIMIT};
use super::decider::{
    AcceptPendingRole, AcceptPendingRoleError, AttemptPendingRole, AttemptPendingRoleError, EnqueuePendingRole,
    EnqueuePendingRoleError, ExpirePendingRole, ExpirePendingRoleError, already_enqueued,
};
use super::event::PendingRoleEvent;
use super::store::PendingRoleJetStreamStore;
use super::stream_id::PendingRoleStreamId;
use super::types::{PendingRoleKey, PendingRoleRequest, PendingRoleView};

/// Durable, tenant-scoped queue of pending private role requests.
#[derive(Clone)]
pub struct PendingRoleRequests {
    store: PendingRoleJetStreamStore,
}

impl PendingRoleRequests {
    /// Opens (or validates) the protected pending-role history for `tenant`.
    pub async fn open(js: jetstream::Context, tenant: &str, capacity: NonZeroU32) -> Result<Self, PendingRoleError> {
        let config = PendingRoleStoreConfig::new(tenant, capacity)?;
        Ok(Self {
            store: PendingRoleJetStreamStore::open(js, &config).await?,
        })
    }

    /// Replays protected history for one key. Missing keys return `None`.
    pub async fn get(&self, key: &PendingRoleKey) -> Result<Option<PendingRoleView>, PendingRoleError> {
        let stream = PendingRoleStreamId::new(key.clone())?;
        Ok(self.load(&stream).await?.view())
    }

    /// Enqueues a pending request. Exact retries with the same terms return the original view.
    pub async fn enqueue(
        &self,
        key: &PendingRoleKey,
        request: PendingRoleRequest,
    ) -> Result<PendingRoleView, PendingRoleError> {
        let stream = PendingRoleStreamId::new(key.clone())?;
        let decided = EnqueuePendingRole::new(stream.clone(), request)?;
        let command_id = CommandId::derive(&ENQUEUE_NAMESPACE, stream.to_string().as_bytes());
        match CommandExecution::new(&self.store, &decided)
            .with_command_id(command_id)
            .with_replay_limit(ReplayLimit::new(LIMIT))
            .execute()
            .await
        {
            Ok(result) => result.state.view().ok_or(PendingRoleError::Unavailable),
            Err(CommandError::Decide(EnqueuePendingRoleError::AlreadyApplied)) => {
                let state = self.load(&stream).await?;
                already_enqueued(&state, decided.request())?;
                state.view().ok_or(PendingRoleError::Unavailable)
            }
            Err(CommandError::Decide(EnqueuePendingRoleError::Pending(error))) => Err(error),
            Err(CommandError::Append(source)) => {
                let state = self.load(&stream).await?;
                if state.is_present() {
                    already_enqueued(&state, decided.request())?;
                    state.view().ok_or(PendingRoleError::Unavailable)
                } else if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict {
                    Err(PendingRoleError::Conflict)
                } else {
                    Err(PendingRoleError::Unavailable)
                }
            }
            Err(CommandError::PreconditionConflict(_)) => Err(PendingRoleError::Conflict),
            Err(CommandError::ReplayLimitExceeded(_)) => Err(PendingRoleError::HistoryLimit),
            Err(CommandError::ReadStream(_)) => Err(PendingRoleError::Unavailable),
            Err(_) => Err(PendingRoleError::Unavailable),
        }
    }

    /// Records a delivery attempt when the schedule is due.
    pub async fn attempt(
        &self,
        key: &PendingRoleKey,
        expected_revision: u64,
        now_ms: u64,
    ) -> Result<PendingRoleView, PendingRoleError> {
        let stream = PendingRoleStreamId::new(key.clone())?;
        let decided = AttemptPendingRole::new(stream, expected_revision, now_ms)?;
        self.execute_mutation(&decided).await
    }

    /// Accepts a pending request with the durable message id.
    pub async fn accept(
        &self,
        key: &PendingRoleKey,
        expected_revision: u64,
        message_id: &str,
    ) -> Result<PendingRoleView, PendingRoleError> {
        let stream = PendingRoleStreamId::new(key.clone())?;
        let decided = AcceptPendingRole::new(stream, expected_revision, message_id)?;
        self.execute_mutation(&decided).await
    }

    /// Expires a pending request that is due or attempt-exhausted.
    pub async fn expire(
        &self,
        key: &PendingRoleKey,
        expected_revision: u64,
        now_ms: u64,
    ) -> Result<PendingRoleView, PendingRoleError> {
        let stream = PendingRoleStreamId::new(key.clone())?;
        let decided = ExpirePendingRole::new(stream, expected_revision, now_ms)?;
        self.execute_mutation(&decided).await
    }

    /// Lists request keys under `project`, sorted. Fails closed when more than `limit` exist.
    pub async fn list(&self, project: &str, limit: usize) -> Result<Vec<PendingRoleKey>, PendingRoleError> {
        if limit == 0 {
            return Err(PendingRoleError::Invalid);
        }
        self.store.list_keys(project, limit).await
    }

    /// Replay a bounded Project listing and return only this Agent's pending
    /// keys. All its Sessions share a single Team delegation allowance.
    pub async fn pending_for_agent(
        &self,
        project: &str,
        team: &str,
        agent: &str,
        limit: usize,
    ) -> Result<Vec<PendingRoleKey>, PendingRoleError> {
        let keys = self.list(project, limit).await?;
        let mut reads = stream::iter(keys.into_iter().filter(|key| key.team_id == team))
            .map(|key| async move {
                let view = self.get(&key).await?.ok_or(PendingRoleError::InvalidHistory)?;
                Ok::<_, PendingRoleError>((key, view))
            })
            .buffered(super::constants::DELEGATION_SCAN_CONCURRENCY);
        let mut pending = Vec::new();
        while let Some(result) = reads.next().await {
            let (key, view) = result?;
            if view.request.agent_id == agent && view.status == super::types::PendingRoleStatus::Pending {
                pending.push(key);
            }
        }
        Ok(pending)
    }

    async fn execute_mutation<C>(&self, command: &C) -> Result<PendingRoleView, PendingRoleError>
    where
        C: Decider<StreamId = PendingRoleStreamId, State = PendingRoleAggregate, Event = PendingRoleEvent> + Sync,
        C::DecideError: IntoPendingRoleError,
    {
        match CommandExecution::new(&self.store, command)
            .with_replay_limit(ReplayLimit::new(LIMIT))
            .execute()
            .await
        {
            Ok(result) => result.state.view().ok_or(PendingRoleError::Unavailable),
            Err(CommandError::Decide(error)) => Err(error.into_pending_role_error()),
            Err(CommandError::Append(source))
                if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict =>
            {
                Err(PendingRoleError::Conflict)
            }
            Err(CommandError::PreconditionConflict(_)) => Err(PendingRoleError::Conflict),
            Err(CommandError::ReplayLimitExceeded(_)) => Err(PendingRoleError::HistoryLimit),
            Err(CommandError::ReadStream(_)) | Err(CommandError::Append(_)) | Err(CommandError::Overloaded(_)) => {
                Err(PendingRoleError::Unavailable)
            }
            Err(_) => Err(PendingRoleError::InvalidHistory),
        }
    }

    async fn load(&self, stream: &PendingRoleStreamId) -> Result<PendingRoleAggregate, PendingRoleError> {
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(LIMIT.get() + 2),
        )
        .await
        .map_err(|_| PendingRoleError::Unavailable)?;
        if read.events.len() as u64 > LIMIT.get() + 1 {
            return Err(PendingRoleError::HistoryLimit);
        }
        let mut state = PendingRoleAggregate::default();
        let mut previous = None;
        for event in read.events {
            if event.stream_id() != stream.to_string() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(PendingRoleError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<PendingRoleEvent>()
                .map_err(|_| PendingRoleError::InvalidHistory)?
                .into_decoded()
                .ok_or(PendingRoleError::InvalidHistory)?;
            state = state.evolve(&decoded).map_err(|error| match error {
                PendingRoleError::Invalid => PendingRoleError::InvalidHistory,
                other => other,
            })?;
        }
        if previous != read.current_position {
            return Err(PendingRoleError::InvalidHistory);
        }
        Ok(state)
    }
}

trait IntoPendingRoleError {
    fn into_pending_role_error(self) -> PendingRoleError;
}

impl IntoPendingRoleError for AttemptPendingRoleError {
    fn into_pending_role_error(self) -> PendingRoleError {
        match self {
            AttemptPendingRoleError::Pending(error) => error,
        }
    }
}

impl IntoPendingRoleError for AcceptPendingRoleError {
    fn into_pending_role_error(self) -> PendingRoleError {
        match self {
            AcceptPendingRoleError::Pending(error) => error,
        }
    }
}

impl IntoPendingRoleError for ExpirePendingRoleError {
    fn into_pending_role_error(self) -> PendingRoleError {
        match self {
            ExpirePendingRoleError::Pending(error) => error,
        }
    }
}
