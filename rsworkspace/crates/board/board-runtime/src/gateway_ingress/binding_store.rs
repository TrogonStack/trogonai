use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use board_domain::board::Permission;
use std::time::Duration;

use board_domain::gateway_ingress::{
    BindGatewayLocation, DismissGatewayPoison, ExpireGatewayPoison, GatewayBinding, GatewayBindingEvent,
    GatewayBindingState, GatewayIngressError, GatewayIngressEvent, GatewayIngressState, GatewayIntegration,
    GatewayPoisonDelivery, GatewayPoisonReplayOutcome, ProviderLocation, RecordGatewayPoison, ReplayGatewayPoison,
    UnbindGatewayLocation, gateway_binding_stream_id, gateway_poison_stream_id, poison_record_replayable,
    poison_record_resolved,
};
use trogon_decider::Evolve;
use trogon_decider_nats::{
    JetStreamStore, SnapshotStoreError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, read_snapshot, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DiscardAndReplaySnapshotFailure, EventDecodeOutcome,
    FrequencySnapshot, Headers, ReadFrom, ReadStreamRequest, Snapshots, StreamRead, TokioSnapshotTaskScheduler,
};
use trogonai_proto::board::gateway_ingress::{GatewayIngressEventCase, state_v1, v1};

use crate::access::{AccessError, Caller};
use crate::clock::clock_ms;
use crate::gateway_ingress::{
    gateway_binding_command_id, gateway_poison_action_command_id, gateway_poison_command_id, is_duplicate_event_id,
};
use crate::snapshot::PAGE;
use crate::{Store, board_id};
use board_domain::gateway_ingress::GATEWAY_INGRESS_SUBJECT_SCOPE;

#[derive(Clone, Copy)]
enum GatewayStreamKind {
    Binding,
    Poison,
}

#[derive(Clone)]
struct GatewayIngressResolver {
    scope: SubjectScope,
    kind: GatewayStreamKind,
}

impl GatewayIngressResolver {
    fn new(kind: GatewayStreamKind) -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(GATEWAY_INGRESS_SUBJECT_SCOPE)?,
            kind,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum GatewayIngressResolveError {
    #[error("invalid gateway ingress stream id")]
    InvalidId,
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for GatewayIngressResolver {
    type Error = GatewayIngressResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let valid = match self.kind {
            GatewayStreamKind::Binding => board_domain::gateway_ingress::valid_binding_stream_id(id),
            GatewayStreamKind::Poison => board_domain::gateway_ingress::valid_poison_stream_id(id),
        };
        if !valid {
            return Err(GatewayIngressResolveError::InvalidId);
        }
        let subject = StreamSubject::new(format!("{}{id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// A poison command failure: the domain rejected it, or storage failed.
#[derive(Debug)]
enum PoisonCommandError {
    Domain(GatewayIngressError),
    Other(anyhow::Error),
}

impl From<PoisonCommandError> for anyhow::Error {
    fn from(error: PoisonCommandError) -> Self {
        match error {
            PoisonCommandError::Domain(error) => error.into(),
            PoisonCommandError::Other(error) => error,
        }
    }
}

/// Runs one poison decider through `CommandExecution`. A duplicate of a
/// command id that already landed counts as success.
macro_rules! execute_gateway_poison {
    ($store:expr, $command:expr, $actor:expr, $command_id:expr) => {{
        async {
            let store = $store.gateway_poison_store().map_err(PoisonCommandError::Other)?;
            let headers =
                Headers::from_entries([("actor", $actor)]).map_err(|error| PoisonCommandError::Other(error.into()))?;
            let retry = ConflictRetryLimit::try_new(10).map_err(|error| PoisonCommandError::Other(error.into()))?;
            let result = Box::pin(
                CommandExecution::new(&store, $command)
                    .with_headers(headers)
                    .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                    .with_task_runtime(TokioSnapshotTaskScheduler)
                    .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                    .with_conflict_retry(retry)
                    .with_command_id($command_id)
                    .execute(),
            )
            .await;
            match result {
                Ok(_) => Ok(()),
                Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => {
                    Err(PoisonCommandError::Domain(error))
                }
                Err(error) => {
                    let error = anyhow::Error::from(error);
                    if is_duplicate_event_id(&error) {
                        Ok(())
                    } else {
                        Err(PoisonCommandError::Other(error))
                    }
                }
            }
        }
        .await
    }};
}

impl Store {
    fn gateway_binding_store(&self) -> Result<JetStreamStore<GatewayIngressResolver>> {
        Ok(
            JetStreamStore::builder(self.js.clone(), self.stream.clone(), self.snapshots.clone())
                .with_subject_resolver(GatewayIngressResolver::new(GatewayStreamKind::Binding)?),
        )
    }

    fn gateway_poison_store(&self) -> Result<JetStreamStore<GatewayIngressResolver>> {
        Ok(
            JetStreamStore::builder(self.js.clone(), self.stream.clone(), self.snapshots.clone())
                .with_subject_resolver(GatewayIngressResolver::new(GatewayStreamKind::Poison)?),
        )
    }

    async fn gateway_binding_state_for(&self, stream_id: &str) -> Result<GatewayBindingState> {
        let store = self.gateway_binding_store()?;
        let snapshot = match read_snapshot::<GatewayBindingState, _>(&self.snapshots, stream_id).await {
            Ok(snapshot) => snapshot,
            Err(SnapshotStoreError::Codec(_)) => None,
            Err(error) => return Err(error.into()),
        };
        let (from, mut state) = match snapshot {
            Some(snapshot) => (ReadFrom::after(snapshot.position)?, snapshot.payload),
            None => (ReadFrom::Beginning, GatewayBindingState::default()),
        };
        let events = store.read_stream(ReadStreamRequest { stream_id, from }).await?;
        for record in events.events {
            if let EventDecodeOutcome::Decoded(event) = record.decode::<GatewayBindingEvent>()? {
                state = state.evolve(&event)?;
            }
        }
        Ok(state)
    }

    async fn gateway_poison_state_for(&self, stream_id: &str) -> Result<GatewayIngressState> {
        let store = self.gateway_poison_store()?;
        let snapshot = match read_snapshot::<GatewayIngressState, _>(&self.snapshots, stream_id).await {
            Ok(snapshot) => snapshot,
            Err(SnapshotStoreError::Codec(_)) => None,
            Err(error) => return Err(error.into()),
        };
        let (from, mut state) = match snapshot {
            Some(snapshot) => (ReadFrom::after(snapshot.position)?, snapshot.payload),
            None => (ReadFrom::Beginning, GatewayIngressState::default()),
        };
        let events = store.read_stream(ReadStreamRequest { stream_id, from }).await?;
        for record in events.events {
            if let EventDecodeOutcome::Decoded(event) = record.decode::<GatewayIngressEvent>()? {
                state = state.evolve(&event)?;
            }
        }
        Ok(state)
    }

    async fn authorize_gateway_binding_manager(&self, board: &str, caller: &Caller) -> Result<()> {
        board_id(board)?;
        ensure!(
            caller.profile.is_none() && caller.access.delegated_cap.is_none(),
            AccessError::Denied
        );
        let state = self.for_board(board).await?.board_state(board).await?;
        ensure!(
            caller.access.role_cap.contains(&Permission::Manage)
                && state
                    .resolve_board(&caller.access)
                    .permissions
                    .contains(&Permission::Manage),
            AccessError::Denied
        );
        Ok(())
    }

    /// Resolves a provider location through the tenant's event-sourced binding.
    pub async fn gateway_binding(
        &self,
        integration: &GatewayIntegration,
        location: &ProviderLocation,
    ) -> Result<Option<GatewayBinding>> {
        let stream_id = gateway_binding_stream_id(integration, location);
        let state = self.gateway_binding_state_for(&stream_id).await?;
        ensure!(
            state.matches(integration, location)?,
            GatewayIngressError::StreamMismatch
        );
        state.binding().map_err(Into::into)
    }

    /// Binds a provider location to a Board under the caller's current Board
    /// management authority.
    pub async fn bind_gateway_location(
        &self,
        caller: &Caller,
        integration: GatewayIntegration,
        location: ProviderLocation,
        board: &str,
    ) -> Result<GatewayBinding> {
        self.authorize_gateway_binding_manager(board, caller).await?;
        let command = BindGatewayLocation::new(integration.clone(), location.clone(), board);
        let store = self.gateway_binding_store()?;
        let result = Box::pin(
            CommandExecution::new(&store, &command)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .with_command_id(gateway_binding_command_id(&integration, &location, "bind", board))
                .execute(),
        )
        .await;
        match result {
            Ok(executed) => executed
                .state
                .binding()?
                .context("gateway binding command did not leave a binding"),
            Err(CommandError::Decide(GatewayIngressError::AlreadyBound)) => self
                .gateway_binding(&integration, &location)
                .await?
                .filter(|binding| binding.board_id() == board)
                .ok_or_else(|| GatewayIngressError::AlreadyBound.into()),
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Removes a provider location's Board binding. Returns whether a binding
    /// existed.
    pub async fn unbind_gateway_location(
        &self,
        caller: &Caller,
        integration: &GatewayIntegration,
        location: &ProviderLocation,
    ) -> Result<bool> {
        let Some(binding) = self.gateway_binding(integration, location).await? else {
            return Ok(false);
        };
        self.authorize_gateway_binding_manager(binding.board_id(), caller)
            .await?;
        let command = UnbindGatewayLocation::new(integration.clone(), location.clone(), binding.board_id());
        let store = self.gateway_binding_store()?;
        let result = Box::pin(
            CommandExecution::new(&store, &command)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .with_command_id(gateway_binding_command_id(
                    integration,
                    location,
                    "unbind",
                    binding.board_id(),
                ))
                .execute(),
        )
        .await;
        match result {
            Ok(_) => Ok(true),
            Err(CommandError::Decide(GatewayIngressError::NotBound)) => Ok(false),
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Poison records belong to an integration, not a Board, so managing them
    /// needs the tenant-level management role a binding change needs, held
    /// directly by the caller.
    pub(crate) fn authorize_gateway_poison_manager(&self, caller: &Caller) -> Result<()> {
        ensure!(
            caller.profile.is_none()
                && caller.access.delegated_cap.is_none()
                && caller.access.role_cap.contains(&Permission::Manage),
            AccessError::Denied
        );
        Ok(())
    }

    /// Checks that the caller may manage `board` the way a binding change
    /// requires. Replay runs this for every Board the delivery writes to.
    pub(crate) async fn authorize_gateway_board_manager(&self, board: &str, caller: &Caller) -> Result<()> {
        self.authorize_gateway_binding_manager(board, caller).await
    }

    pub(crate) async fn record_gateway_poison(
        &self,
        integration: &GatewayIntegration,
        delivery: GatewayPoisonDelivery,
        reason: &str,
        retention: Duration,
    ) -> Result<()> {
        let command_id = gateway_poison_command_id(integration, &delivery.delivery_id);
        let command = RecordGatewayPoison::new(integration.clone(), delivery, reason, clock_ms()?, retention);
        match execute_gateway_poison!(self, &command, "gateway-ingress", command_id) {
            Ok(()) | Err(PoisonCommandError::Domain(GatewayIngressError::AlreadyRecorded)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Lists the open poison records an operator can still dismiss or
    /// replay. Resolved records and records past their retention are left
    /// out.
    pub async fn list_gateway_poison(
        &self,
        caller: &Caller,
        integration: &GatewayIntegration,
    ) -> Result<Vec<state_v1::GatewayPoisonRecord>> {
        self.authorize_gateway_poison_manager(caller)?;
        let state = self
            .gateway_poison_state_for(&gateway_poison_stream_id(integration))
            .await?;
        let now_ms = clock_ms()?;
        Ok(state
            .retained_records(now_ms)
            .filter(|record| !poison_record_resolved(record))
            .cloned()
            .collect())
    }

    /// Resolves an open poison record without replaying it.
    pub async fn dismiss_gateway_poison(
        &self,
        caller: &Caller,
        integration: &GatewayIntegration,
        delivery_id: &str,
    ) -> Result<()> {
        self.authorize_gateway_poison_manager(caller)?;
        let command = DismissGatewayPoison::new(integration.clone(), delivery_id, clock_ms()?);
        let command_id = gateway_poison_action_command_id(integration, delivery_id, "dismiss", 0);
        execute_gateway_poison!(self, &command, caller.actor(), command_id).map_err(Into::into)
    }

    /// Records how one replay attempt settled.
    pub(crate) async fn settle_gateway_poison_replay(
        &self,
        caller: &Caller,
        integration: &GatewayIntegration,
        delivery_id: &str,
        attempt: u64,
        outcome: GatewayPoisonReplayOutcome,
    ) -> Result<()> {
        let command = ReplayGatewayPoison::new(integration.clone(), delivery_id, attempt, outcome, clock_ms()?);
        let command_id = gateway_poison_action_command_id(integration, delivery_id, "replay", attempt);
        execute_gateway_poison!(self, &command, caller.actor(), command_id).map_err(Into::into)
    }

    /// Prunes the integration's poison records whose retention has elapsed.
    /// Returns whether any record was pruned.
    pub async fn expire_gateway_poison(&self, integration: &GatewayIntegration) -> Result<bool> {
        let command = ExpireGatewayPoison::new(integration.clone(), clock_ms()?);
        match execute_gateway_poison!(self, &command, "gateway-ingress", None) {
            Ok(()) => Ok(true),
            Err(PoisonCommandError::Domain(GatewayIngressError::NothingExpired)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Loads an open poison record and the event that kept its delivery, for
    /// a replay.
    pub(crate) async fn gateway_poison_for_replay(
        &self,
        integration: &GatewayIntegration,
        delivery_id: &str,
    ) -> Result<(state_v1::GatewayPoisonRecord, v1::GatewayPoisonRecorded)> {
        let stream_id = gateway_poison_stream_id(integration);
        let state = self.gateway_poison_state_for(&stream_id).await?;
        let record = state
            .record(delivery_id)
            .ok_or(GatewayIngressError::NotRecorded)?
            .clone();
        ensure!(
            !board_domain::gateway_ingress::poison_record_expired(&record, clock_ms()?),
            GatewayIngressError::Expired
        );
        ensure!(!poison_record_resolved(&record), GatewayIngressError::AlreadyResolved);
        ensure!(poison_record_replayable(&record), GatewayIngressError::NotReplayable);
        let store = self.gateway_poison_store()?;
        let events = store
            .read_stream(ReadStreamRequest {
                stream_id: stream_id.as_str(),
                from: ReadFrom::Beginning,
            })
            .await?;
        let mut kept = None;
        for event in events.events {
            if let EventDecodeOutcome::Decoded(event) = event.decode::<GatewayIngressEvent>()?
                && let Some(GatewayIngressEventCase::PoisonRecorded(recorded)) = event.event
                && recorded.delivery_id == delivery_id
            {
                kept = Some(*recorded);
            }
        }
        let kept = kept
            .filter(|recorded| recorded.recorded_at_ms == record.recorded_at_ms)
            .ok_or(GatewayIngressError::NotReplayable)?;
        Ok((record, kept))
    }

    /// Reads the poison records for one integration that are still within
    /// their retention, resolved or not.
    pub async fn gateway_poison_records(
        &self,
        integration: &GatewayIntegration,
    ) -> Result<Vec<state_v1::GatewayPoisonRecord>> {
        let stream_id = gateway_poison_stream_id(integration);
        let state = self.gateway_poison_state_for(&stream_id).await?;
        let now_ms = clock_ms()?;
        Ok(state.retained_records(now_ms).cloned().collect())
    }
}
