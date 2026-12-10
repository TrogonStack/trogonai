use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use board_domain::board::Permission;
use board_domain::gateway_ingress::{
    BindGatewayLocation, GatewayBinding, GatewayBindingEvent, GatewayBindingState, GatewayIngressError,
    GatewayIngressEvent, GatewayIngressState, GatewayIntegration, ProviderLocation, RecordGatewayPoison,
    UnbindGatewayLocation, gateway_binding_stream_id,
};
use trogon_decider::Evolve;
use trogon_decider_nats::{
    JetStreamStore, PublishStreamError, SnapshotStoreError, StreamStoreError, StreamSubject, StreamSubjectResolver,
    SubjectScope, SubjectScopeError, SubjectState, read_snapshot, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DiscardAndReplaySnapshotFailure, EventDecodeOutcome,
    FrequencySnapshot, Headers, ReadFrom, ReadStreamRequest, Snapshots, StreamRead, TokioSnapshotTaskScheduler,
};

use crate::access::{AccessError, Caller};
use crate::gateway_ingress::{gateway_binding_command_id, gateway_poison_command_id};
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

    pub(crate) async fn record_gateway_poison(
        &self,
        integration: &GatewayIntegration,
        delivery_id: &str,
        subject: &str,
        reason: &str,
        payload_sha256: &str,
    ) -> Result<()> {
        let command = RecordGatewayPoison::new(integration.clone(), delivery_id, subject, reason, payload_sha256);
        let store = self.gateway_poison_store()?;
        let result = Box::pin(
            CommandExecution::new(&store, &command)
                .with_headers(Headers::from_entries([("actor", "gateway-ingress")])?)
                .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .with_command_id(gateway_poison_command_id(integration, delivery_id))
                .execute(),
        )
        .await;
        match result {
            Ok(_) | Err(CommandError::Decide(GatewayIngressError::AlreadyRecorded)) => Ok(()),
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Err(error.into()),
            Err(error) => {
                let error = anyhow::Error::from(error);
                if is_duplicate_event_id(&error) {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Reads the poison records for one integration.
    pub async fn gateway_poison_records(
        &self,
        integration: &GatewayIntegration,
    ) -> Result<Vec<trogonai_proto::board::gateway_ingress::state_v1::GatewayPoisonRecord>> {
        let stream_id = board_domain::gateway_ingress::gateway_poison_stream_id(integration);
        let state = self.gateway_poison_state_for(&stream_id).await?;
        Ok(state.0.poison_records)
    }
}

fn is_duplicate_event_id(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<PublishStreamError>(),
            Some(PublishStreamError::DuplicateEventId)
        )
    })
}
