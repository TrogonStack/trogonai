use crate::{
    Store,
    access::{AccessError, Caller},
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
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::{
    JetStreamStore, SnapshotStoreError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, read_snapshot, record_stream_message, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DiscardAndReplaySnapshotFailure, FrequencySnapshot, Headers,
    Snapshots, TokioSnapshotTaskScheduler,
};
use trogonai_proto::tenants::{TenantDefinitionsEventCase, v1};

mod constants;
use constants::{LEGACY_CATALOG_KEY, LEGACY_STARTER_SUBJECT, SUBJECT};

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
            _ => return Err(TenantResolveError::InvalidId),
        };
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

impl Store {
    fn tenant_decider_store(&self) -> Result<JetStreamStore<TenantResolver>> {
        Ok(
            JetStreamStore::builder(self.js.clone(), self.stream.clone(), self.snapshots.clone())
                .with_subject_resolver(TenantResolver::new()?),
        )
    }

    pub async fn provision_starter_definitions(&self) -> Result<()> {
        self.initialize_starter_catalog("board-service").await
    }

    pub async fn initialize_tenant_issue_definitions(&self, caller: &Caller) -> Result<Vec<Definition>> {
        tenant_access(caller, Permission::Manage)?;
        self.initialize_starter_catalog(&caller.actor()).await?;
        self.list_tenant_issue_definitions(caller, false).await
    }

    async fn initialize_starter_catalog(&self, actor: &str) -> Result<()> {
        match self
            .stream
            .get_last_raw_message_by_subject(LEGACY_STARTER_SUBJECT)
            .await
        {
            Ok(record) => {
                let record = record_stream_message(record, TENANT_DEFINITIONS_STREAM_ID)?;
                let event =
                    v1::TenantDefinitionsEvent::decode(EventData::new(&record.event.r#type, &record.event.content))?;
                ensure!(
                    matches!(
                        event.into_decoded().and_then(|event| event.event),
                        Some(TenantDefinitionsEventCase::StarterInitialized(_))
                    ),
                    IssueError::Invalid("invalid starter marker")
                );
                return Ok(());
            }
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {}
            Err(error) => return Err(error.into()),
        }
        let store = self.tenant_decider_store()?;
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
            Ok(_) => Ok(()),
            Err(CommandError::Decide(IssueError::Invalid(STARTER_ALREADY_INITIALIZED))) => Ok(()),
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    async fn tenant_state_at(&self, head: u64) -> Result<TenantDefinitionsState> {
        // Command snapshots use the tenant definitions stream id, and their
        // position is the tenant subject's global stream sequence, so they can
        // seed a bounded replay through the requested global head.
        let snapshot =
            match read_snapshot::<TenantDefinitionsState, _>(&self.snapshots, TENANT_DEFINITIONS_STREAM_ID).await {
                Ok(snapshot) => snapshot,
                Err(SnapshotStoreError::Codec(_)) => None,
                Err(error) => return Err(error.into()),
            };
        let (mut position, mut state) = match snapshot {
            Some(snapshot) if snapshot.position.as_u64() <= head => (snapshot.position.as_u64(), snapshot.payload),
            _ => self
                .snapshots
                .get(LEGACY_CATALOG_KEY)
                .await?
                .and_then(|bytes| {
                    let legacy: crate::issues::projection::LegacyProjection<Catalog> =
                        serde_json::from_slice(&bytes).ok()?;
                    (legacy.cursor <= head)
                        .then(|| (legacy.cursor, TenantDefinitionsState::from_catalog(&legacy.state)))
                })
                .unwrap_or_default(),
        };
        while position < head {
            let record = match self
                .stream
                .get_first_raw_message_by_subject(SUBJECT, position + 1)
                .await
            {
                Ok(message) if message.sequence <= head => message,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            position = record.sequence;
            let record = record_stream_message(record, TENANT_DEFINITIONS_STREAM_ID)?;
            let event =
                v1::TenantDefinitionsEvent::decode(EventData::new(&record.event.r#type, &record.event.content))?
                    .into_decoded()
                    .ok_or(IssueError::Invalid("tenant definition event"))?;
            state = state.evolve(&event)?;
        }
        Ok(state)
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
        let store = self.tenant_decider_store()?;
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
mod tests;
