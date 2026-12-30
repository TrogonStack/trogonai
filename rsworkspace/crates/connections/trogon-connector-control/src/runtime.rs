//! JetStream-backed runtime for Connector catalog and ProviderApp streams.
//!
//! Each aggregate stream has its own subject under a declared scope. Commands
//! execute through `trogon-decider` with optimistic concurrency; successful
//! writes also refresh the KV projection used by list operations.

use futures::TryStreamExt as _;

use std::collections::HashSet;

use async_nats::jetstream::{self, kv};
use trogon_decider::{Decider, Decision, Evolve};
use trogon_decider_nats::{
    JetStreamStore, ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    CommandExecution, CommandId, EventDecodeOutcome, EventEncode as _, EventId, EventType as _, ReadFrom,
    ReadStreamRequest, StreamEvent, StreamPosition, StreamRead,
};
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;
use trogonai_proto::connections::connections::state::v1alpha1::Connection;
use trogonai_proto::connections::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_proto::connections::provider_apps::v1alpha1 as apps_v1;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;

use crate::admin::{AdminRequestEntry, AdminRequestKey, AdminRequestStore, AdminStore};
use crate::admin_requests::{
    AdminMutationClaim, AdminMutationCreate, AdminMutationKey, AdminMutationRecord, AdminMutationStore,
};
use crate::catalog::{BlockRelease, DeprecateRelease, PublishRelease, ReleaseEvent, ReleaseState};
use crate::connections::{
    ConnectionDecideError, ConnectionEvent, ConnectionState, ReserveConnection, UpdateConnection,
};
use crate::onboarding::OnboardingStore;
use crate::projection_cursor::{ProjectionCursor, ProjectionRevision};
use crate::projection_update::{ProjectionUpdateError, project};
use crate::provider_apps::{ProviderAppEvent, ProviderAppState, ReserveApp, UpdateApp};
use crate::provisioning::{ProvisioningError, ProvisioningStore, ProvisioningWrite};

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("invalid stream subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("invalid subject scope: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("stream id is not subject-safe: {0}")]
    InvalidStreamId(String),
    #[error("failed to read stream position: {0}")]
    Position(#[from] StreamStoreError),
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("connection command was already recorded with different intent")]
    CommandConflict,
    #[error("connector event stream does not preserve its history")]
    UnprotectedEvents(#[from] ProtectedHistoryError),
    #[error("connector event stream is missing its required subject scope")]
    EventSubjectScope,
    #[error("event history belongs to a different resource")]
    StreamIdentityMismatch,
    #[error("could not enumerate connection history subjects")]
    ConnectionHistorySubjects(#[from] jetstream::stream::InfoError),
    #[error(transparent)]
    Provisioning(#[from] ProvisioningError),
    #[error("resolve stream: {0}")]
    Resolve(#[from] ResolveError),
    #[error("read stream: {0}")]
    Read(String),
    #[error("decode event: {0}")]
    Decode(String),
    #[error("evolve state: {0}")]
    Evolve(String),
    #[error("command failed: {0}")]
    Command(String),
    #[error("projection: {0}")]
    Projection(String),
    #[error(transparent)]
    ProjectionUpdate(#[from] ProjectionUpdateError),
    #[error("projection cursor encoding is invalid")]
    ProjectionCursorEncoding(#[source] serde_json::Error),
    #[error("projection cursor refers to an expired snapshot")]
    ProjectionSnapshotExpired,
    #[error("projection cursor is scoped to a different collection")]
    ProjectionCursorScope,
    #[error("invalid expected revision: {0}")]
    Revision(String),
}

fn validate_stream_token(value: &str) -> Result<(), ResolveError> {
    if value.is_empty() || value.contains(['.', '*', '>', '\t', '\n', '\r', ' ']) {
        return Err(ResolveError::InvalidStreamId(value.to_owned()));
    }
    Ok(())
}

#[derive(Clone)]
pub struct CatalogSubjects {
    prefix: String,
    scope: SubjectScope,
}

impl CatalogSubjects {
    pub fn new(prefix: &str, parent: &types::ConnectorReleaseParent) -> Result<Self, ResolveError> {
        let connector_id = parent
            .connector_id
            .as_option()
            .map(|id| id.value.as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ResolveError::InvalidStreamId("missing connector id".to_owned()))?;
        let prefix = format!("{prefix}.{}", hex::encode(connector_id));
        let scope = SubjectScope::new(prefix.as_str())?;
        Ok(Self { prefix, scope })
    }
}

impl StreamSubjectResolver<str> for CatalogSubjects {
    type Error = ResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        if stream_id.is_empty() {
            return Err(ResolveError::InvalidStreamId("missing release id".to_owned()));
        }
        let subject = StreamSubject::new(format!("{}.{}", self.prefix, hex::encode(stream_id)))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Clone)]
pub struct ProviderAppSubjects {
    prefix: String,
    parent_key: String,
    scope: SubjectScope,
}

#[derive(Clone)]
pub struct ConnectionSubjects {
    prefix: String,
    project_id: String,
    scope: SubjectScope,
}

impl ConnectionSubjects {
    pub fn new(prefix: impl Into<String>, parent: &types::ProjectResourceParent) -> Result<Self, ResolveError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str())?;
        let project_id = parent
            .project_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        validate_stream_token(project_id)?;
        Ok(Self {
            prefix,
            project_id: project_id.to_owned(),
            scope,
        })
    }

    fn project_prefix(&self) -> String {
        format!("{}.{}.", self.prefix, self.project_id)
    }
}

impl StreamSubjectResolver<str> for ConnectionSubjects {
    type Error = ResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        validate_stream_token(stream_id)?;
        let subject = StreamSubject::new(format!("{}{stream_id}", self.project_prefix()))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

impl ProviderAppSubjects {
    pub fn new(prefix: impl Into<String>, parent: &types::ProviderAppParent) -> Result<Self, ResolveError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str())?;
        let parent_key = match parent.scope.as_ref() {
            Some(types::provider_app_parent::Scope::Platform(_)) => "platform".to_owned(),
            Some(types::provider_app_parent::Scope::Project(project)) => {
                let id = project
                    .project_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                validate_stream_token(id)?;
                format!("project.{id}")
            }
            None => return Err(ResolveError::InvalidStreamId("missing app parent".to_owned())),
        };
        Ok(Self {
            prefix,
            parent_key,
            scope,
        })
    }
}

impl StreamSubjectResolver<str> for ProviderAppSubjects {
    type Error = ResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        validate_stream_token(stream_id)?;
        let subject = StreamSubject::new(format!("{}.{}.{}", self.prefix, self.parent_key, stream_id))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

fn expected_position(revision: Option<u64>) -> Result<Option<StreamPosition>, RuntimeError> {
    revision
        .map(|revision| StreamPosition::try_new(revision).map_err(|error| RuntimeError::Revision(error.to_string())))
        .transpose()
}

fn decode_release_events(events: &[trogon_decider_runtime::StreamEvent]) -> Result<ReleaseState, RuntimeError> {
    let mut state = ReleaseState::default();
    for event in events {
        if let EventDecodeOutcome::Decoded(event) = event
            .decode::<ReleaseEvent>()
            .map_err(|e| RuntimeError::Decode(e.to_string()))?
        {
            state = state.evolve(&event).map_err(|e| RuntimeError::Evolve(e.to_string()))?;
        }
    }
    Ok(state)
}

fn decode_app_events(events: &[trogon_decider_runtime::StreamEvent]) -> Result<ProviderAppState, RuntimeError> {
    let mut state = ProviderAppState::default();
    for event in events {
        if let EventDecodeOutcome::Decoded(event) = event
            .decode::<ProviderAppEvent>()
            .map_err(|e| RuntimeError::Decode(e.to_string()))?
        {
            state = state.evolve(&event).map_err(|e| RuntimeError::Evolve(e.to_string()))?;
        }
    }
    Ok(state)
}

#[derive(Clone)]
pub struct ConnectorRuntime {
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshots: kv::Store,
    catalog_prefix: String,
    app_prefix: String,
    connection_prefix: String,
    projections: kv::Store,
    provisioning: ProvisioningStore,
}

impl ConnectorRuntime {
    pub fn new(
        js: jetstream::Context,
        events_stream: jetstream::stream::Stream,
        snapshots: kv::Store,
        projections: kv::Store,
        catalog_prefix: impl Into<String>,
        app_prefix: impl Into<String>,
        connection_prefix: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let catalog_prefix = catalog_prefix.into();
        let app_prefix = app_prefix.into();
        let connection_prefix = connection_prefix.into();
        let config = &events_stream.cached_info().config;
        require_protected_history(config)?;
        let prefixes = [&catalog_prefix, &app_prefix, &connection_prefix];
        for (index, prefix) in prefixes.iter().enumerate() {
            let scope = SubjectScope::new(prefix.as_str()).map_err(ResolveError::Scope)?;
            if !config.subjects.contains(&format!("{}>", scope.as_prefix()))
                || prefixes.iter().enumerate().any(|(other_index, other)| {
                    other_index != index && (other == prefix || other.starts_with(scope.as_prefix()))
                })
            {
                return Err(RuntimeError::EventSubjectScope);
            }
        }
        let provisioning =
            ProvisioningStore::new(js.clone(), events_stream.clone(), snapshots.clone(), &connection_prefix)?;
        Ok(Self {
            js,
            events_stream,
            snapshots,
            catalog_prefix,
            app_prefix,
            connection_prefix,
            projections,
            provisioning,
        })
    }

    /// Name of the JetStream stream holding catalog, app, and connection history.
    pub fn event_stream_name(&self) -> &str {
        self.events_stream.cached_info().config.name.as_str()
    }

    /// Subjects currently covered by the connector event stream.
    pub fn event_stream_subjects(&self) -> &[String] {
        self.events_stream.cached_info().config.subjects.as_slice()
    }

    /// Bucket holding decider snapshots for the connector event stream.
    pub fn snapshots_bucket(&self) -> &str {
        self.snapshots.name.as_str()
    }

    /// Bucket holding connector read projections.
    pub fn projections_bucket(&self) -> &str {
        self.projections.name.as_str()
    }

    fn catalog_store(
        &self,
        parent: &types::ConnectorReleaseParent,
    ) -> Result<JetStreamStore<CatalogSubjects>, RuntimeError> {
        let resolver = CatalogSubjects::new(self.catalog_prefix.as_str(), parent)?;
        Ok(
            JetStreamStore::builder(self.js.clone(), self.events_stream.clone(), self.snapshots.clone())
                .with_subject_resolver(resolver),
        )
    }

    fn app_store(
        &self,
        parent: &types::ProviderAppParent,
    ) -> Result<JetStreamStore<ProviderAppSubjects>, RuntimeError> {
        let resolver = ProviderAppSubjects::new(self.app_prefix.as_str(), parent)?;
        Ok(
            JetStreamStore::builder(self.js.clone(), self.events_stream.clone(), self.snapshots.clone())
                .with_subject_resolver(resolver),
        )
    }

    fn connection_store(
        &self,
        parent: &types::ProjectResourceParent,
    ) -> Result<JetStreamStore<ConnectionSubjects>, RuntimeError> {
        let resolver = ConnectionSubjects::new(self.connection_prefix.as_str(), parent)?;
        Ok(
            JetStreamStore::builder(self.js.clone(), self.events_stream.clone(), self.snapshots.clone())
                .with_subject_resolver(resolver),
        )
    }

    pub async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<(ReleaseState, Option<u64>), RuntimeError> {
        let store = self.catalog_store(parent)?;
        let response = store
            .read_stream(ReadStreamRequest {
                stream_id: release_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RuntimeError::Read(error.to_string()))?;
        let revision = response.current_position.map(|position| position.as_u64());
        let state = decode_release_events(&response.events)?;
        if state.present().is_some_and(|release| {
            release.resource_parent.as_option() != Some(parent) || release.release_id.value != release_id
        }) {
            return Err(RuntimeError::StreamIdentityMismatch);
        }
        Ok((state, revision))
    }

    pub async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<(ProviderAppState, Option<u64>), RuntimeError> {
        let store = self.app_store(parent)?;
        let response = store
            .read_stream(ReadStreamRequest {
                stream_id: app_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RuntimeError::Read(error.to_string()))?;
        let revision = response.current_position.map(|position| position.as_u64());
        let state = decode_app_events(&response.events)?;
        if state
            .present()
            .is_some_and(|app| app.resource_parent.as_option() != Some(parent) || app.provider_app_id.value != app_id)
        {
            return Err(RuntimeError::StreamIdentityMismatch);
        }
        Ok((state, revision))
    }

    pub async fn publish_release(&self, command: &PublishRelease) -> Result<u64, RuntimeError> {
        self.publish_release_inner(command, None).await
    }

    pub async fn publish_release_with_command_id(
        &self,
        command: &PublishRelease,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.publish_release_inner(command, Some(command_id)).await
    }

    async fn publish_release_inner(
        &self,
        command: &PublishRelease,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let store = self.catalog_store(&command.0.resource_parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let result = execution
            .execute()
            .await
            .map_err(|error| RuntimeError::Command(error.to_string()))?;
        let revision = result.stream_position().as_u64();
        self.project_release(result.state().present(), revision).await?;
        Ok(revision)
    }

    pub async fn deprecate_release(
        &self,
        command: &DeprecateRelease,
        expected_revision: u64,
    ) -> Result<u64, RuntimeError> {
        self.deprecate_release_inner(command, expected_revision, None).await
    }

    pub async fn deprecate_release_with_command_id(
        &self,
        command: &DeprecateRelease,
        expected_revision: u64,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.deprecate_release_inner(command, expected_revision, Some(command_id))
            .await
    }

    async fn deprecate_release_inner(
        &self,
        command: &DeprecateRelease,
        expected_revision: u64,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let store = self.catalog_store(&command.0.resource_parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let result = execution
            .with_expected_revision(expected_position(Some(expected_revision))?)
            .execute()
            .await
            .map_err(|error| RuntimeError::Command(error.to_string()))?;
        let revision = result.stream_position().as_u64();
        self.project_release(result.state().present(), revision).await?;
        Ok(revision)
    }

    pub async fn block_release(&self, command: &BlockRelease, expected_revision: u64) -> Result<u64, RuntimeError> {
        self.block_release_inner(command, expected_revision, None).await
    }

    pub async fn block_release_with_command_id(
        &self,
        command: &BlockRelease,
        expected_revision: u64,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.block_release_inner(command, expected_revision, Some(command_id))
            .await
    }

    async fn block_release_inner(
        &self,
        command: &BlockRelease,
        expected_revision: u64,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let store = self.catalog_store(&command.0.resource_parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let result = execution
            .with_expected_revision(expected_position(Some(expected_revision))?)
            .execute()
            .await
            .map_err(|error| RuntimeError::Command(error.to_string()))?;
        let revision = result.stream_position().as_u64();
        self.project_release(result.state().present(), revision).await?;
        Ok(revision)
    }

    pub async fn reserve_app(&self, command: &ReserveApp) -> Result<u64, RuntimeError> {
        self.reserve_app_inner(command, None).await
    }

    pub async fn reserve_app_with_command_id(
        &self,
        command: &ReserveApp,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.reserve_app_inner(command, Some(command_id)).await
    }

    async fn reserve_app_inner(
        &self,
        command: &ReserveApp,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let parent = command
            .0
            .resource_parent
            .as_option()
            .ok_or_else(|| RuntimeError::Command("missing app parent".to_owned()))?;
        let store = self.app_store(parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let result = execution
            .execute()
            .await
            .map_err(|error| RuntimeError::Command(error.to_string()))?;
        let revision = result.stream_position().as_u64();
        self.project_app(parent, result.state().present(), revision).await?;
        Ok(revision)
    }

    pub async fn update_app(&self, command: &UpdateApp, expected_revision: u64) -> Result<u64, RuntimeError> {
        self.update_app_inner(command, expected_revision, None).await
    }

    pub async fn update_app_with_command_id(
        &self,
        command: &UpdateApp,
        expected_revision: u64,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.update_app_inner(command, expected_revision, Some(command_id))
            .await
    }

    async fn update_app_inner(
        &self,
        command: &UpdateApp,
        expected_revision: u64,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let parent = match command {
            UpdateApp::Activate(command) => &command.resource_parent,
            UpdateApp::FailRegistration(command) => &command.resource_parent,
            UpdateApp::RecordDiscovery(command) => &command.resource_parent,
            UpdateApp::Disable(command) => &command.resource_parent,
            UpdateApp::Enable(command) => &command.resource_parent,
            UpdateApp::Degrade(command) => &command.resource_parent,
            UpdateApp::Recover(command) => &command.resource_parent,
            UpdateApp::RotateCredential(command) => &command.resource_parent,
            UpdateApp::Revoke(command) => &command.resource_parent,
            UpdateApp::RecordCleanup(command) => &command.resource_parent,
        }
        .as_option()
        .ok_or_else(|| RuntimeError::Command("missing app parent".to_owned()))?;
        let store = self.app_store(parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let result = execution
            .with_expected_revision(expected_position(Some(expected_revision))?)
            .execute()
            .await
            .map_err(|error| RuntimeError::Command(error.to_string()))?;
        let revision = result.stream_position().as_u64();
        self.project_app(parent, result.state().present(), revision).await?;
        Ok(revision)
    }

    pub async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<(ConnectionState, Option<u64>), RuntimeError> {
        let store = self.connection_store(parent)?;
        let response = store
            .read_stream(ReadStreamRequest {
                stream_id: connection_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RuntimeError::Read(error.to_string()))?;
        let revision = response.current_position.map(|position| position.as_u64());
        let mut state = ConnectionState::default();
        for event in &response.events {
            if let EventDecodeOutcome::Decoded(event) = event
                .decode::<ConnectionEvent>()
                .map_err(|error| RuntimeError::Decode(error.to_string()))?
            {
                state = state
                    .evolve(&event)
                    .map_err(|error| RuntimeError::Evolve(error.to_string()))?;
            }
        }
        if state.present().is_some_and(|connection| {
            connection.resource_parent.as_option() != Some(parent) || connection.id.value != connection_id
        }) {
            return Err(RuntimeError::StreamIdentityMismatch);
        }
        Ok((state, revision))
    }

    pub async fn reserve_connection(&self, command: &ReserveConnection) -> Result<u64, RuntimeError> {
        self.reserve_connection_inner(command, None).await
    }

    pub async fn reserve_connection_with_command_id(
        &self,
        command: &ReserveConnection,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.reserve_connection_inner(command, Some(command_id)).await
    }

    async fn reserve_connection_inner(
        &self,
        command: &ReserveConnection,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let parent = command
            .0
            .resource_parent
            .as_option()
            .ok_or_else(|| RuntimeError::Command("missing connection parent".to_owned()))?;
        let store = self.connection_store(parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let revision = match execution.execute().await {
            Ok(result) => result.stream_position().as_u64(),
            Err(error) => {
                let Some(command_id) = command_id else {
                    return Err(RuntimeError::Command(error.to_string()));
                };
                let connection_id = command
                    .0
                    .connection_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                match self
                    .recover_connection_command(parent, connection_id, command_id, command, None)
                    .await?
                {
                    Some(revision) => revision,
                    None => return Err(RuntimeError::Command(error.to_string())),
                }
            }
        };
        let connection_id = command
            .0
            .connection_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let (state, projected_revision) = self.load_connection(parent, connection_id).await?;
        if let (Some(connection), Some(projected_revision)) = (state.present(), projected_revision) {
            self.project_connection(parent, connection, projected_revision).await?;
        }
        Ok(revision)
    }

    pub async fn update_connection(
        &self,
        command: &UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, RuntimeError> {
        self.update_connection_inner(command, expected_revision, None).await
    }

    pub async fn update_connection_with_command_id(
        &self,
        command: &UpdateConnection,
        expected_revision: u64,
        command_id: CommandId,
    ) -> Result<u64, RuntimeError> {
        self.update_connection_inner(command, expected_revision, Some(command_id))
            .await
    }

    async fn update_connection_inner(
        &self,
        command: &UpdateConnection,
        expected_revision: u64,
        command_id: Option<CommandId>,
    ) -> Result<u64, RuntimeError> {
        let parent = match command {
            UpdateConnection::Activate(command) => &command.resource_parent,
            UpdateConnection::CompleteReconnect(command) => &command.resource_parent,
            UpdateConnection::ReplaceBindings(command) => &command.resource_parent,
            UpdateConnection::Revoke(command) => &command.resource_parent,
            UpdateConnection::Abort(command) => &command.resource_parent,
        }
        .as_option()
        .ok_or_else(|| RuntimeError::Command("missing connection parent".to_owned()))?;
        let store = self.connection_store(parent)?;
        let execution = CommandExecution::new(&store, command);
        let execution = match command_id {
            Some(command_id) => execution.with_command_id(command_id),
            None => execution,
        };
        let revision = match execution
            .with_expected_revision(expected_position(Some(expected_revision))?)
            .execute()
            .await
        {
            Ok(result) => result.stream_position().as_u64(),
            Err(error) => {
                let Some(command_id) = command_id else {
                    return Err(RuntimeError::Command(error.to_string()));
                };
                let connection_id = match command {
                    UpdateConnection::Activate(command) => &command.connection_id,
                    UpdateConnection::CompleteReconnect(command) => &command.connection_id,
                    UpdateConnection::ReplaceBindings(command) => &command.connection_id,
                    UpdateConnection::Revoke(command) => &command.connection_id,
                    UpdateConnection::Abort(command) => &command.connection_id,
                }
                .as_option()
                .map(|id| id.value.as_str())
                .unwrap_or_default();
                match self
                    .recover_connection_command(parent, connection_id, command_id, command, Some(expected_revision))
                    .await?
                {
                    Some(revision) => revision,
                    None => return Err(RuntimeError::Command(error.to_string())),
                }
            }
        };
        let (state, projected_revision) = self.load_connection(parent, command.stream_id()).await?;
        if let (Some(connection), Some(projected_revision)) = (state.present(), projected_revision) {
            self.project_connection(parent, connection, projected_revision).await?;
        }
        Ok(revision)
    }

    /// Recovers a connection command only when the recorded event is exactly
    /// the event the command decides against its recorded predecessor.
    pub async fn recover_connection_command<C>(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<Option<u64>, RuntimeError>
    where
        C: Decider<State = ConnectionState, Event = ConnectionEvent, DecideError = ConnectionDecideError> + Sync,
    {
        let store = self.connection_store(parent)?;
        let response = store
            .read_stream(ReadStreamRequest {
                stream_id: connection_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RuntimeError::Read(error.to_string()))?;
        let event_id = command_id.event_id(0);
        let Some((index, recorded)) = response
            .events
            .iter()
            .enumerate()
            .find(|(_, event)| event.event.id == event_id)
        else {
            return Ok(None);
        };
        let preceding = &response.events[..index];
        if preceding.last().map(|event| event.stream_position.as_u64()) != expected_revision {
            return Err(RuntimeError::CommandConflict);
        }
        let before = replay_connection_events(preceding)?;
        let expected = decided_connection_event(&before, command)?;
        let event_type = expected
            .event_type()
            .map_err(|error| RuntimeError::Decode(error.to_string()))?;
        let content = expected
            .encode()
            .map_err(|error| RuntimeError::Decode(error.to_string()))?;
        if recorded.event.r#type != event_type || recorded.event.content != content {
            return Err(RuntimeError::CommandConflict);
        }
        Ok(Some(recorded.stream_position.as_u64()))
    }

    fn release_key(connector_id: &str, release_id: &str) -> String {
        format!("release.{}.{}", hex::encode(connector_id), hex::encode(release_id))
    }

    fn app_key(parent: &types::ProviderAppParent, app_id: &str) -> String {
        match parent.scope.as_ref() {
            Some(types::provider_app_parent::Scope::Platform(_)) => {
                format!("app.platform.{}", hex::encode(app_id))
            }
            Some(types::provider_app_parent::Scope::Project(project)) => {
                let id = project
                    .project_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                format!("app.project.{}.{}", hex::encode(id), hex::encode(app_id))
            }
            None => format!("app.unknown.{}", hex::encode(app_id)),
        }
    }

    async fn project_release(&self, release: Option<&ConnectorRelease>, revision: u64) -> Result<(), RuntimeError> {
        let Some(release) = release else {
            return Ok(());
        };
        let resource = resources_v1::ConnectorReleaseResource {
            resource: resources_v1::ConnectorReleaseResourceName {
                resource_parent: release.resource_parent.clone(),
                release_id: release.release_id.clone(),
            }
            .into(),
            state: release.clone().into(),
            stream_revision: revision,
        };
        let connector_id = release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let release_id = release
            .release_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let key = Self::release_key(connector_id, release_id);
        project(&self.projections, &key, &resource, |row| row.stream_revision).await?;
        Ok(())
    }

    async fn project_app(
        &self,
        parent: &types::ProviderAppParent,
        app: Option<&ProviderApp>,
        revision: u64,
    ) -> Result<(), RuntimeError> {
        let Some(app) = app else {
            return Ok(());
        };
        if app.resource_parent.as_option() != Some(parent) {
            return Err(RuntimeError::StreamIdentityMismatch);
        }
        let resource = resources_v1::ProviderAppResource {
            resource: resources_v1::ProviderAppResourceName {
                resource_parent: parent.clone().into(),
                provider_app_id: app.provider_app_id.clone(),
            }
            .into(),
            state: app.clone().into(),
            stream_revision: revision,
        };
        let app_id = app
            .provider_app_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let key = Self::app_key(parent, app_id);
        project(&self.projections, &key, &resource, |row| row.stream_revision).await?;
        Ok(())
    }

    fn connection_key(parent: &types::ProjectResourceParent, connection_id: &str) -> String {
        let project_id = parent
            .project_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        format!("connection.{}.{}", hex::encode(project_id), hex::encode(connection_id))
    }

    async fn project_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection: &Connection,
        revision: u64,
    ) -> Result<(), RuntimeError> {
        if connection.resource_parent.as_option() != Some(parent) {
            return Err(RuntimeError::StreamIdentityMismatch);
        }
        let connection_id = connection
            .id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let resource = resources_v1::ConnectionResource {
            resource: resources_v1::ConnectionResourceName {
                resource_parent: parent.clone().into(),
                connection_id: connection.id.clone(),
            }
            .into(),
            state: connection.clone().into(),
            stream_revision: revision,
        };
        let key = Self::connection_key(parent, connection_id);
        project(&self.projections, &key, &resource, |row| row.stream_revision).await?;
        Ok(())
    }

    /// Repairs this project's status rows from authoritative histories.
    pub async fn repair_connection_projections(
        &self,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), RuntimeError> {
        let scope = ConnectionSubjects::new(self.connection_prefix.as_str(), parent)?;
        let prefix = scope.project_prefix();
        let mut subjects = self.events_stream.info_with_subjects(format!("{prefix}*")).await?;
        while let Some((subject, _)) = subjects.try_next().await? {
            let connection_id = subject
                .strip_prefix(&prefix)
                .ok_or(RuntimeError::StreamIdentityMismatch)?;
            let (state, revision) = self.load_connection(parent, connection_id).await?;
            if let (Some(connection), Some(revision)) = (state.present(), revision) {
                self.project_connection(parent, connection, revision).await?;
            }
        }
        Ok(())
    }

    pub async fn list_connections(
        &self,
        parent: &types::ProjectResourceParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ConnectionResource>, Option<String>), RuntimeError> {
        let project_id = parent
            .project_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let prefix = format!("connection.{}.", hex::encode(project_id));
        let (resources, next) = self
            .list_projection::<resources_v1::ConnectionResource>(&prefix, page_size, page_token)
            .await?;
        if resources.iter().any(|resource| {
            resource
                .resource
                .as_option()
                .and_then(|name| name.resource_parent.as_option())
                != Some(parent)
        }) {
            return Err(RuntimeError::Projection(
                "connection projection belongs to another parent".to_owned(),
            ));
        }
        Ok((resources, next))
    }

    pub async fn list_releases(
        &self,
        parent: &types::ConnectorReleaseParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ConnectorReleaseResource>, Option<String>), RuntimeError> {
        let connector_id = parent
            .connector_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let prefix = format!("release.{}.", hex::encode(connector_id));
        self.list_projection(&prefix, page_size, page_token).await
    }

    pub async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), RuntimeError> {
        let prefix = match parent.scope.as_ref() {
            Some(types::provider_app_parent::Scope::Platform(_)) => "app.platform.".to_owned(),
            Some(types::provider_app_parent::Scope::Project(project)) => {
                let id = project
                    .project_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                format!("app.project.{}.", hex::encode(id))
            }
            None => return Err(RuntimeError::Projection("missing app parent".to_owned())),
        };
        self.list_projection(&prefix, page_size, page_token).await
    }

    async fn list_projection<T: serde::de::DeserializeOwned>(
        &self,
        prefix: &str,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<T>, Option<String>), RuntimeError> {
        let snapshot = self.projection_revision().await?;
        let last_key = if let Some(token) = page_token {
            let cursor: ProjectionCursor =
                serde_json::from_str(token).map_err(RuntimeError::ProjectionCursorEncoding)?;
            if cursor.revision != snapshot {
                return Err(RuntimeError::ProjectionSnapshotExpired);
            }
            if !cursor.last_key.starts_with(prefix) {
                return Err(RuntimeError::ProjectionCursorScope);
            }
            Some(cursor.last_key)
        } else {
            None
        };
        let mut keys: Vec<String> = self
            .projections
            .keys()
            .await
            .map_err(|e| RuntimeError::Projection(e.to_string()))?
            .try_collect()
            .await
            .map_err(|e| RuntimeError::Projection(e.to_string()))?;
        keys.retain(|key| key.starts_with(prefix));
        keys.sort();
        let start = last_key.map_or(0, |last_key| keys.partition_point(|key| key <= &last_key));
        let page_size = page_size.clamp(1, 200) as usize;
        let end = (start + page_size).min(keys.len());
        let mut values = Vec::with_capacity(end.saturating_sub(start));
        for key in &keys[start..end] {
            let Some(bytes) = self
                .projections
                .get(key.clone())
                .await
                .map_err(|e| RuntimeError::Projection(e.to_string()))?
            else {
                continue;
            };
            values.push(serde_json::from_slice(&bytes).map_err(|e| RuntimeError::Projection(e.to_string()))?);
        }
        if snapshot != self.projection_revision().await? {
            return Err(RuntimeError::ProjectionSnapshotExpired);
        }
        let next = if end < keys.len() {
            Some(
                serde_json::to_string(&ProjectionCursor {
                    revision: snapshot,
                    last_key: keys[end - 1].clone(),
                })
                .map_err(RuntimeError::ProjectionCursorEncoding)?,
            )
        } else {
            None
        };
        Ok((values, next))
    }

    async fn projection_revision(&self) -> Result<ProjectionRevision, RuntimeError> {
        let mut stream = self.projections.stream.clone();
        let info = stream
            .info()
            .await
            .map_err(|error| RuntimeError::Projection(error.to_string()))?;
        Ok(ProjectionRevision::from(info))
    }
}

impl AdminStore for ConnectorRuntime {
    type Error = RuntimeError;

    async fn publish_release(&self, command_id: CommandId, command: PublishRelease) -> Result<u64, Self::Error> {
        ConnectorRuntime::publish_release_with_command_id(self, &command, command_id).await
    }

    async fn deprecate_release(
        &self,
        command_id: CommandId,
        command: DeprecateRelease,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        ConnectorRuntime::deprecate_release_with_command_id(self, &command, expected_revision, command_id).await
    }

    async fn block_release(
        &self,
        command_id: CommandId,
        command: BlockRelease,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        ConnectorRuntime::block_release_with_command_id(self, &command, expected_revision, command_id).await
    }

    async fn recover_release_command(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        let store = self.catalog_store(parent)?;
        let response = store
            .read_stream(ReadStreamRequest {
                stream_id: release_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RuntimeError::Read(error.to_string()))?;
        Ok(command_revision(&response.events, command_id))
    }

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        let (state, revision) = ConnectorRuntime::load_release(self, parent, release_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn list_releases(
        &self,
        parent: &types::ConnectorReleaseParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ConnectorReleaseResource>, Option<String>), Self::Error> {
        ConnectorRuntime::list_releases(self, parent, page_size, page_token).await
    }

    async fn reserve_app(&self, command_id: CommandId, command: ReserveApp) -> Result<u64, Self::Error> {
        ConnectorRuntime::reserve_app_with_command_id(self, &command, command_id).await
    }

    async fn update_app(
        &self,
        command_id: CommandId,
        command: UpdateApp,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        ConnectorRuntime::update_app_with_command_id(self, &command, expected_revision, command_id).await
    }

    async fn recover_app_command(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        let store = self.app_store(parent)?;
        let response = store
            .read_stream(ReadStreamRequest {
                stream_id: app_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RuntimeError::Read(error.to_string()))?;
        Ok(command_revision(&response.events, command_id))
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        let (state, revision) = ConnectorRuntime::load_app(self, parent, app_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        ConnectorRuntime::list_apps(self, parent, page_size, page_token).await
    }
}

fn command_revision(events: &[StreamEvent], command_id: CommandId) -> Option<u64> {
    let event_ids: HashSet<EventId> = (0..events.len()).map(|index| command_id.event_id(index)).collect();
    events
        .iter()
        .filter(|event| event_ids.contains(&event.event.id))
        .map(|event| event.stream_position.as_u64())
        .max()
}

fn replay_connection_events(events: &[StreamEvent]) -> Result<ConnectionState, RuntimeError> {
    let mut state = ConnectionState::default();
    for event in events {
        match event
            .decode::<ConnectionEvent>()
            .map_err(|error| RuntimeError::Decode(error.to_string()))?
        {
            EventDecodeOutcome::Decoded(event) => {
                state = state
                    .evolve(&event)
                    .map_err(|error| RuntimeError::Evolve(error.to_string()))?;
            }
            EventDecodeOutcome::Skipped => {
                return Err(RuntimeError::Decode(
                    "connection history contains an unknown event type".to_owned(),
                ));
            }
        }
    }
    Ok(state)
}

#[allow(
    clippy::disallowed_methods,
    reason = "recovery must re-decide the recorded prefix to prove the same command produced the event"
)]
fn decided_connection_event<C>(state: &ConnectionState, command: &C) -> Result<ConnectionEvent, RuntimeError>
where
    C: Decider<State = ConnectionState, Event = ConnectionEvent, DecideError = ConnectionDecideError>,
{
    let state = trogon_decider::Active::try_new(state).map_err(|_| RuntimeError::CommandConflict)?;
    match C::decide(state, command).map_err(|error| RuntimeError::Command(error.to_string()))? {
        Decision::Events(events) => {
            let mut events = events.into_vec();
            if events.len() != 1 {
                return Err(RuntimeError::CommandConflict);
            }
            Ok(events.remove(0))
        }
        _ => Err(RuntimeError::CommandConflict),
    }
}

impl OnboardingStore for ConnectorRuntime {
    type Error = RuntimeError;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        let (state, revision) = ConnectorRuntime::load_release(self, parent, release_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        let (state, revision) = ConnectorRuntime::load_app(self, parent, app_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        ConnectorRuntime::list_apps(self, parent, page_size, page_token).await
    }

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<
        Option<(
            trogonai_proto::connections::connections::state::v1alpha1::Connection,
            u64,
        )>,
        Self::Error,
    > {
        let (state, revision) = ConnectorRuntime::load_connection(self, parent, connection_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn reserve_connection(&self, command: ReserveConnection) -> Result<u64, Self::Error> {
        ConnectorRuntime::reserve_connection(self, &command).await
    }

    async fn update_connection(&self, command: UpdateConnection, expected_revision: u64) -> Result<u64, Self::Error> {
        ConnectorRuntime::update_connection(self, &command, expected_revision).await
    }

    async fn save_provisioning(&self, provisioning: types::ProvisioningRef) -> Result<ProvisioningWrite, Self::Error> {
        Ok(self.provisioning.save(provisioning).await?)
    }

    async fn load_provisioning(&self, operation_id: &str) -> Result<Option<types::ProvisioningRef>, Self::Error> {
        Ok(self.provisioning.load(operation_id).await?)
    }
}

/// KV-backed durable mutation receipts for administration requests.
#[derive(Clone)]
pub struct KvAdminRequests {
    bucket: kv::Store,
}

impl KvAdminRequests {
    pub fn new(bucket: kv::Store) -> Self {
        Self { bucket }
    }

    fn key(key: &AdminRequestKey) -> String {
        format!(
            "{}.{}.{}.{}.{}",
            hex::encode(&key.namespace),
            hex::encode(&key.action),
            hex::encode(&key.parent),
            hex::encode(&key.principal),
            hex::encode(&key.request_id)
        )
    }
}

impl AdminRequestStore for KvAdminRequests {
    type Error = RuntimeError;

    async fn get(&self, key: &AdminRequestKey) -> Result<Option<AdminRequestEntry>, Self::Error> {
        let Some(bytes) = self
            .bucket
            .get(Self::key(key))
            .await
            .map_err(|error| RuntimeError::Projection(error.to_string()))?
        else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| RuntimeError::Projection(error.to_string()))
    }

    async fn put(&self, key: AdminRequestKey, entry: AdminRequestEntry) -> Result<(), Self::Error> {
        let value = serde_json::to_vec(&entry).map_err(|error| RuntimeError::Projection(error.to_string()))?;
        self.bucket
            .put(Self::key(&key), value.into())
            .await
            .map_err(|error| RuntimeError::Projection(error.to_string()))?;
        Ok(())
    }
}

impl AdminMutationStore for KvAdminRequests {
    type Error = RuntimeError;

    async fn create(
        &self,
        key: &AdminMutationKey,
        claim: &AdminMutationClaim,
    ) -> Result<AdminMutationCreate, Self::Error> {
        let value = serde_json::to_vec(claim).map_err(|error| RuntimeError::Projection(error.to_string()))?;
        match self.bucket.create(key.storage_key(), value.into()).await {
            Ok(revision) => Ok(AdminMutationCreate::Created(revision)),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(AdminMutationCreate::AlreadyExists),
            Err(error) => Err(RuntimeError::Projection(error.to_string())),
        }
    }

    async fn load(&self, key: &AdminMutationKey) -> Result<Option<AdminMutationRecord>, Self::Error> {
        let Some(entry) = self
            .bucket
            .entry(key.storage_key())
            .await
            .map_err(|error| RuntimeError::Projection(error.to_string()))?
        else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Ok(None);
        }
        let claim =
            serde_json::from_slice(&entry.value).map_err(|error| RuntimeError::Projection(error.to_string()))?;
        Ok(Some(AdminMutationRecord {
            claim,
            revision: entry.revision,
        }))
    }

    async fn compare_and_swap(
        &self,
        key: &AdminMutationKey,
        expected_revision: u64,
        claim: &AdminMutationClaim,
    ) -> Result<bool, Self::Error> {
        let value = serde_json::to_vec(claim).map_err(|error| RuntimeError::Projection(error.to_string()))?;
        match self
            .bucket
            .update(key.storage_key(), value.into(), expected_revision)
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
            Err(error) => Err(RuntimeError::Projection(error.to_string())),
        }
    }
}

#[allow(dead_code)]
fn _assert_message_codecs(_: catalog_v1::ConnectorReleaseEvent, _: apps_v1::ProviderAppEvent) {}
