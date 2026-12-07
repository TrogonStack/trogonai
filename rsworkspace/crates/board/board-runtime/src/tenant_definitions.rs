use crate::{
    Store,
    access::{AccessError, Caller},
    batch::Append,
    snapshot::PAGE,
};
use anyhow::{Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    board::Permission,
    issue::IssueError,
    tenant_definitions::{
        Catalog, ChangeTenantDefinition, Definition, DefinitionEvent, InitializeTenantDefinitions,
        STARTER_ALREADY_INITIALIZED, TENANT_DEFINITIONS_STREAM_ID, TenantDefinitionsState,
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::{
    JetStreamStore, JetStreamStoreError, ReadStreamError, StreamStoreError, StreamSubject, StreamSubjectResolver,
    SubjectScope, SubjectScopeError, SubjectState, subject_current_position,
};
use trogon_decider_runtime::{
    AppendAtomicRequest, AppendFailure, AppendStreamRequest, AppendStreamResponse, CommandError, CommandExecution,
    ConflictRetryLimit, DiscardAndReplaySnapshotFailure, Event, EventId, FrequencySnapshot, FromEntriesError, Headers,
    ReadSnapshotRequest, ReadSnapshotResponse, ReadStreamRequest, ReadStreamResponse, SnapshotRead, SnapshotWrite,
    Snapshots, StoreHead, StoreWritePrecondition, StreamAppend, StreamAppendAtomic, StreamRead,
    TokioSnapshotTaskScheduler, WriteSnapshotRequest, WriteSnapshotResponse,
};
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_proto::tenants::{TenantDefinitionsEventCase, state_v1, v1};

mod constants;
use constants::{STARTER_KIND, STARTER_STREAM_ID, STARTER_SUBJECT, SUBJECT};

fn tenant_access(caller: &Caller, permission: Permission) -> Result<()> {
    ensure!(
        caller.access.role_cap.contains(&permission)
            && (permission != Permission::Manage || caller.access.delegated_cap.is_none())
            && caller
                .access
                .delegated_cap
                .as_ref()
                .is_none_or(|c| c.contains(&permission)),
        AccessError::Denied
    );
    Ok(())
}

#[derive(Clone)]
struct TenantResolver {
    scope: SubjectScope,
}

impl TenantResolver {
    fn new() -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new("trogonai.board.v1.events.tenant.issue_definitions")?,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum TenantResolveError {
    #[error("invalid tenant stream id")]
    InvalidId,
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for TenantResolver {
    type Error = TenantResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        stream: &async_nats::jetstream::stream::Stream,
        id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = match id {
            TENANT_DEFINITIONS_STREAM_ID => StreamSubject::new(SUBJECT)?,
            STARTER_STREAM_ID => StreamSubject::new(STARTER_SUBJECT)?,
            _ => return Err(TenantResolveError::InvalidId),
        };
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Clone)]
struct StarterWrite {
    actor: String,
}

#[derive(Clone)]
struct TenantStore {
    inner: JetStreamStore<TenantResolver>,
    observed_head: Arc<AtomicU64>,
    starter: Option<StarterWrite>,
}

impl TenantStore {
    fn new(store: &Store, starter: Option<StarterWrite>) -> Result<Self> {
        Ok(Self {
            inner: JetStreamStore::builder(store.js.clone(), store.stream.clone(), store.snapshots.clone())
                .with_subject_resolver(TenantResolver::new()?),
            observed_head: Arc::default(),
            starter,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum TenantAppendError {
    #[error(transparent)]
    Store(#[from] JetStreamStoreError<TenantResolveError>),
    #[error(transparent)]
    Headers(#[from] FromEntriesError),
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error("tenant definition stream missing after append")]
    MissingPosition,
}

impl StreamRead<str> for TenantStore {
    type Error = JetStreamStoreError<TenantResolveError>;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        let info =
            self.inner.events_stream().get_info().await.map_err(|source| {
                JetStreamStoreError::ReadStream(ReadStreamError::QueryStreamInfo { source }.into())
            })?;
        self.observed_head.store(info.state.last_sequence, Ordering::Release);
        self.inner.read_stream(request).await
    }
}

impl StreamAppend<str> for TenantStore {
    type Error = TenantAppendError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        let mut appends = vec![trogon_decider_runtime::AtomicStreamAppend {
            stream_id: request.stream_id,
            events: request.events,
        }];
        if let Some(starter) = &self.starter {
            appends.push(trogon_decider_runtime::AtomicStreamAppend {
                stream_id: STARTER_STREAM_ID,
                events: vec![Event {
                    id: EventId::from(UuidV7Generator.now_v7()),
                    r#type: STARTER_KIND.into(),
                    content: b"null".to_vec(),
                    headers: Headers::from_entries([("actor", starter.actor.as_str())])?,
                }],
            });
        }
        self.inner
            .append_atomic(AppendAtomicRequest {
                store_write_precondition: StoreWritePrecondition::At(StoreHead::new(
                    self.observed_head.load(Ordering::Acquire),
                )),
                appends,
            })
            .await?;
        let subject = StreamSubject::new(SUBJECT)?;
        let stream_position = subject_current_position(self.inner.events_stream(), &subject)
            .await
            .map_err(JetStreamStoreError::ReadStream)?
            .ok_or(TenantAppendError::MissingPosition)?;
        Ok(AppendStreamResponse { stream_position })
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        match error {
            TenantAppendError::Store(error) => {
                <JetStreamStore<TenantResolver> as StreamAppendAtomic<str>>::classify_append_failure(&self.inner, error)
            }
            _ => AppendFailure::Fatal,
        }
    }
}

impl SnapshotRead<state_v1::TenantDefinitionsStateSnapshot, str> for TenantStore {
    type Error = <JetStreamStore<TenantResolver> as SnapshotRead<state_v1::TenantDefinitionsStateSnapshot, str>>::Error;

    async fn read_snapshot(
        &self,
        request: ReadSnapshotRequest<'_, str>,
    ) -> Result<ReadSnapshotResponse<state_v1::TenantDefinitionsStateSnapshot>, Self::Error> {
        self.inner.read_snapshot(request).await
    }
}

impl SnapshotWrite<state_v1::TenantDefinitionsStateSnapshot, str> for TenantStore {
    type Error =
        <JetStreamStore<TenantResolver> as SnapshotWrite<state_v1::TenantDefinitionsStateSnapshot, str>>::Error;

    async fn write_snapshot(
        &self,
        request: WriteSnapshotRequest<'_, state_v1::TenantDefinitionsStateSnapshot, str>,
    ) -> Result<WriteSnapshotResponse, Self::Error> {
        self.inner.write_snapshot(request).await
    }
}

impl Store {
    pub async fn provision_starter_definitions(&self) -> Result<()> {
        self.initialize_starter_catalog("board-service").await
    }

    pub async fn initialize_tenant_issue_definitions(&self, caller: &Caller) -> Result<Vec<Definition>> {
        tenant_access(caller, Permission::Manage)?;
        self.initialize_starter_catalog(&caller.actor()).await?;
        self.list_tenant_issue_definitions(caller, false).await
    }

    async fn initialize_starter_catalog(&self, actor: &str) -> Result<()> {
        for _ in 0..10 {
            match self.stream.get_last_raw_message_by_subject(STARTER_SUBJECT).await {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => {}
                Err(e) => return Err(e.into()),
            }
            let store = TenantStore::new(
                self,
                Some(StarterWrite {
                    actor: actor.to_owned(),
                }),
            )?;
            let command = InitializeTenantDefinitions;
            let result = Box::pin(
                CommandExecution::new(&store, &command)
                    .with_headers(Headers::from_entries([("actor", actor)])?)
                    .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                    .with_task_runtime(TokioSnapshotTaskScheduler)
                    .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                    .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                    .execute(),
            )
            .await;
            match result {
                Ok(_) => return Ok(()),
                Err(CommandError::Decide(IssueError::Invalid(STARTER_ALREADY_INITIALIZED))) => {
                    if self
                        .stream
                        .get_last_raw_message_by_subject(STARTER_SUBJECT)
                        .await
                        .is_ok()
                    {
                        return Ok(());
                    }
                    let head = self.stream.get_info().await?.state.last_sequence;
                    let batch = [Append::new(STARTER_SUBJECT.into(), STARTER_KIND, &())?];
                    if self.append_batch_at(head, actor, &batch).await? {
                        return Ok(());
                    }
                }
                Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => {
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(IssueError::RevisionConflict.into())
    }

    async fn tenant_state_at(&self, head: u64) -> Result<TenantDefinitionsState> {
        self.tenant_projection(
            head,
            SUBJECT,
            "tenant.issue_definitions.v1",
            |state: TenantDefinitionsState, _, data| {
                let event = v1::TenantDefinitionsEvent::decode(EventData::new(data.event_type, data.payload))?
                    .into_decoded()
                    .ok_or(IssueError::Invalid("tenant definition event"))?;
                Ok(state.evolve(&event)?)
            },
        )
        .await
    }

    pub(crate) async fn tenant_definitions_at(&self, head: u64) -> Result<Catalog> {
        Ok(self.tenant_state_at(head).await?.catalog()?)
    }

    pub(crate) async fn tenant_definitions(&self) -> Result<Catalog> {
        self.tenant_definitions_at(self.stream.get_info().await?.state.last_sequence)
            .await
    }

    pub async fn list_tenant_issue_definitions(
        &self,
        caller: &Caller,
        include_retired: bool,
    ) -> Result<Vec<Definition>> {
        tenant_access(caller, Permission::Read)?;
        if include_retired {
            tenant_access(caller, Permission::Manage)?;
        }
        Ok(self
            .tenant_definitions()
            .await?
            .entries
            .into_values()
            .filter(|d| include_retired || !d.retired)
            .map(|mut d| {
                if !include_retired
                    && let board_domain::tenant_definitions::DefinitionKind::Field {
                        kind:
                            board_domain::tenant_definitions::FieldKind::SingleSelect(options)
                            | board_domain::tenant_definitions::FieldKind::MultiSelect(options),
                        ..
                    } = &mut d.kind
                {
                    options.retain(|option| !option.retired);
                }
                d
            })
            .collect())
    }

    pub async fn change_tenant_issue_definition(
        &self,
        caller: &Caller,
        id: &str,
        expected: u64,
        definition: Option<Definition>,
    ) -> Result<DefinitionEvent> {
        tenant_access(caller, Permission::Manage)?;
        let store = TenantStore::new(self, None)?;
        let command = ChangeTenantDefinition {
            id: id.into(),
            expected,
            definition,
        };
        let result = Box::pin(
            CommandExecution::new(&store, &command)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .with_snapshot(Snapshots::new(&store, FrequencySnapshot::new(PAGE)))
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => {
                let Some(TenantDefinitionsEventCase::DefinitionChanged(change)) = &out.events.first().event else {
                    return Err(IssueError::Invalid("tenant definition event").into());
                };
                Ok(DefinitionEvent::try_from(change.as_ref())?)
            }
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::access::Caller;
    use crate::test_support::Server;
    use board_domain::board::{AccessContext, Principal};
    use board_domain::tenant_definitions::DefinitionKind;

    fn admin() -> Caller {
        Caller {
            access: AccessContext {
                github: None,
                principal: Principal::Person("admin".to_owned().try_into().unwrap()),
                groups: Default::default(),
                role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
                delegated_cap: None,
            },
            profile: None,
            profile_details: None,
            credential_until: None,
            can_create_board: true,
        }
    }

    fn definition(name: &str) -> Definition {
        Definition {
            id: "problem".into(),
            name: name.into(),
            description: String::new(),
            revision: 0,
            retired: false,
            kind: DefinitionKind::IssueType { color: "ff0000".into() },
        }
    }

    #[tokio::test]
    async fn tenant_reads_are_pinned_to_the_requested_head() -> Result<()> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let admin = admin();

        store
            .change_tenant_issue_definition(&admin, "problem", 0, Some(definition("Bug")))
            .await?;
        let first_head = store.stream.get_info().await?.state.last_sequence;
        store
            .change_tenant_issue_definition(&admin, "problem", 1, Some(definition("Incident")))
            .await?;

        let at_first = store.tenant_definitions_at(first_head).await?;
        assert_eq!(at_first.entries["problem"].name, "Bug");
        assert_eq!(store.tenant_definitions().await?.entries["problem"].name, "Incident");
        Ok(())
    }
}
