//! Production composition for project-scoped interactive consent.
//!
//! The consent service needs two authorities: the protected
//! AuthorizationAttempt history and the Connection runtime. This module binds
//! them to one custody project, provisions their separate JetStream resources,
//! and exposes the resulting [`ConsentStore`](crate::authorization_attempts::ConsentStore)
//! without weakening either boundary. Connection commands carry stable command ids so a lost
//! acknowledgement is recovered only when the recorded event is exactly the
//! event the original command decides.

mod constants;
use async_nats::jetstream::{self, kv, stream};
use async_trait::async_trait;
use std::sync::Arc;
use trogon_decider_nats::{
    EnsureBucketError, EnsureStreamError, ProtectedHistoryError, SubjectScope, SubjectScopeError, ensure_bucket,
    ensure_stream, require_protected_history,
};
use trogon_decider_runtime::CommandId;
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::connections::state::v1alpha1::Connection;
use trogonai_proto::connections::connections::v1alpha1 as connections_v1;
use trogonai_proto::connections::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;

use crate::admin::AdminStore;
use crate::authorization_attempts::callback_gateway::{
    AttemptDirectoryError, CallbackIngress, CallbackServicePool, CallbackServicePoolError,
    GuardedAuthorizationCodeExchanger, HmacCallbackBindings, KvAttemptProjectDirectory, NatsAuthorizationCodeExchanger,
    SharedStateAuthority, SingleTenantStateAuthority, XkeyCallbackSealer, XkeyRegistration, validate_tenant,
};
use crate::authorization_attempts::{
    AttemptStore, AttemptTransition, AuthorizationAttemptState, AuthorizationAttemptStore,
    AuthorizationAttemptStoreError, BeginAuthorization, CallbackService, CallbackStateVerifier, ConsentConnection,
    KvConsentMutations,
};
use crate::connections::{ReserveConnection, UpdateConnection};
use crate::consent_control::ConsentCatalogSource;
use crate::consent_redirect::{ConsentRedirectAuthority, PinnedAuthorizationMetadata, PinnedConsentRoutes};
use crate::runtime::{ConnectorRuntime, RuntimeError};

use self::constants::PROJECT_SCOPE_PROBE;

#[derive(Debug, thiserror::Error)]
pub enum ConsentRuntimeError {
    #[error("invalid consent runtime configuration: {0}")]
    InvalidArgument(String),
    #[error("authorization attempt history: {0}")]
    Attempts(#[from] AuthorizationAttemptStoreError),
    #[error("authorization attempt callback routing: {0}")]
    CallbackDirectory(#[from] AttemptDirectoryError),
    #[error("callback project registration failed: {0}")]
    CallbackProject(#[from] CallbackServicePoolError),
    #[error("callback exchange requires the configured consent directory tenant")]
    CallbackTenantMismatch,
    #[error("connection runtime: {0}")]
    Connections(#[from] RuntimeError),
    #[error("provision authorization attempt history: {0}")]
    AttemptHistory(#[from] EnsureStreamError),
    #[error("authorization attempt history is not protected: {0}")]
    UnprotectedHistory(#[from] ProtectedHistoryError),
    #[error("provision consent KV bucket: {0}")]
    Bucket(#[from] EnsureBucketError),
    #[error("invalid authorization attempt subject scope: {0}")]
    SubjectScope(#[from] SubjectScopeError),
    #[error("consent KV bucket is not durable: {0}")]
    BucketNotDurable(String),
    #[error("authorization attempt history must use a separate stream")]
    SharedHistory,
    #[error("authorization attempt history overlaps connection history subjects")]
    OverlappingSubjects,
    #[error("consent KV buckets must be separate from each other and connector runtime buckets")]
    SharedBucket,
    #[error("authorization attempt store is not scoped to project '{expected}'")]
    AttemptStoreProjectMismatch { expected: String },
    #[error("consent runtime is scoped to project '{expected}', not '{actual}'")]
    ProjectMismatch { expected: String, actual: String },
}

/// JetStream resources for one project-scoped consent runtime.
#[derive(Clone, Debug)]
pub struct ConsentRuntimeConfig {
    pub attempt_subject_prefix: String,
    pub attempt_events: stream::Config,
    pub attempt_snapshots: kv::Config,
    pub mutation_claims: kv::Config,
}

impl ConsentRuntimeConfig {
    pub fn new(
        attempt_subject_prefix: impl Into<String>,
        attempt_stream_name: impl Into<String>,
        attempt_snapshots_bucket: impl Into<String>,
        mutation_claims_bucket: impl Into<String>,
    ) -> Self {
        let attempt_subject_prefix = attempt_subject_prefix.into();
        let subject = format!("{}.>", attempt_subject_prefix.trim_end_matches('.'));
        Self {
            attempt_subject_prefix,
            attempt_events: stream::Config {
                name: attempt_stream_name.into(),
                subjects: vec![subject],
                storage: stream::StorageType::File,
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
            attempt_snapshots: kv::Config {
                bucket: attempt_snapshots_bucket.into(),
                history: 1,
                storage: stream::StorageType::File,
                ..Default::default()
            },
            mutation_claims: kv::Config {
                bucket: mutation_claims_bucket.into(),
                history: 1,
                storage: stream::StorageType::File,
                ..Default::default()
            },
        }
    }
}

/// Exact project-scoped composition of AuthorizationAttempt and Connection
/// authorities for [`crate::authorization_attempts::ConsentService`].
#[derive(Clone)]
pub struct ConsentRuntime {
    attempts: AuthorizationAttemptStore,
    connections: ConnectorRuntime,
    parent: types::ProjectResourceParent,
    callback_routing: Option<ConsentCallbackRouting>,
}

#[derive(Clone)]
struct ConsentCallbackRouting {
    tenant_account_id: String,
    directory: KvAttemptProjectDirectory,
}

impl ConsentRuntime {
    /// Provisions or validates the separate attempt history and durable claim
    /// buckets, then binds both authorities to `parent`.
    pub async fn provision(
        js: jetstream::Context,
        connections: ConnectorRuntime,
        parent: types::ProjectResourceParent,
        config: ConsentRuntimeConfig,
    ) -> Result<(Self, KvConsentMutations), ConsentRuntimeError> {
        project_id(&parent)?;
        let scope = SubjectScope::new(config.attempt_subject_prefix.as_str())?;
        if config.attempt_events.name == connections.event_stream_name() {
            return Err(ConsentRuntimeError::SharedHistory);
        }
        if config.attempt_snapshots.bucket == config.mutation_claims.bucket
            || [&config.attempt_snapshots.bucket, &config.mutation_claims.bucket]
                .into_iter()
                .any(|bucket| bucket == connections.snapshots_bucket() || bucket == connections.projections_bucket())
        {
            return Err(ConsentRuntimeError::SharedBucket);
        }

        let attempt_events = ensure_stream(&js, config.attempt_events).await?;
        let attempt_config = &attempt_events.cached_info().config;
        require_protected_history(attempt_config)?;
        if attempt_config.name == connections.event_stream_name() {
            return Err(ConsentRuntimeError::SharedHistory);
        }
        if !attempt_config.subjects.contains(&scope.pattern()) {
            return Err(ConsentRuntimeError::InvalidArgument(format!(
                "authorization attempt stream does not cover {}",
                scope.pattern()
            )));
        }
        for attempt_subject in &attempt_config.subjects {
            for connection_subject in connections.event_stream_subjects() {
                if subject_patterns_overlap(attempt_subject, connection_subject) {
                    return Err(ConsentRuntimeError::OverlappingSubjects);
                }
            }
        }

        let attempt_snapshots = ensure_bucket(&js, config.attempt_snapshots).await?;
        require_durable_bucket(&attempt_snapshots, "authorization attempt snapshots")?;
        let mutation_claims = ensure_bucket(&js, config.mutation_claims).await?;
        require_durable_bucket(&mutation_claims, "consent mutation claims")?;

        let attempts = AuthorizationAttemptStore::new(
            js,
            attempt_events,
            attempt_snapshots,
            config.attempt_subject_prefix,
            &parent,
        )?;
        connections.repair_connection_projections(&parent).await?;
        let runtime = Self {
            attempts,
            connections,
            parent,
            callback_routing: None,
        };
        Ok((runtime, KvConsentMutations::new(mutation_claims)))
    }

    /// Binds the project's attempt store and repairs its connection projections.
    pub async fn bind(
        attempts: AuthorizationAttemptStore,
        connections: ConnectorRuntime,
        parent: types::ProjectResourceParent,
    ) -> Result<Self, ConsentRuntimeError> {
        let expected = project_id(&parent)?.to_owned();
        match attempts.load_attempt(&parent, PROJECT_SCOPE_PROBE).await {
            Ok(_) => {
                connections.repair_connection_projections(&parent).await?;
                Ok(Self {
                    attempts,
                    connections,
                    parent,
                    callback_routing: None,
                })
            }
            Err(AuthorizationAttemptStoreError::IdentityMismatch) => {
                Err(ConsentRuntimeError::AttemptStoreProjectMismatch { expected })
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Binds writes to the protected directory shared with the callback gateway.
    /// `tenant_account_id` is the trusted account configured for this consent endpoint.
    pub fn with_callback_directory(
        mut self,
        tenant_account_id: String,
        bucket: kv::Store,
    ) -> Result<Self, ConsentRuntimeError> {
        validate_tenant(&tenant_account_id)?;
        require_durable_bucket(&bucket, "callback attempt directory")?;
        self.callback_routing = Some(ConsentCallbackRouting {
            tenant_account_id,
            directory: KvAttemptProjectDirectory::new(bucket),
        });
        Ok(self)
    }

    /// Uses the same tenant directory that consent populates before redirecting.
    pub fn callback_ingress<V, R>(
        &self,
        metadata: PinnedAuthorizationMetadata,
        state: &SharedStateAuthority<V>,
        bindings: HmacCallbackBindings,
        sealer: XkeyCallbackSealer<R>,
        exchange: NatsAuthorizationCodeExchanger,
    ) -> Result<CallbackIngress<SingleTenantStateAuthority<V>, KvAttemptProjectDirectory>, ConsentRuntimeError>
    where
        V: CallbackStateVerifier + Clone + Send + Sync + 'static,
        R: XkeyRegistration + Send + Sync + 'static,
    {
        self.callback_ingress_with_continuation(metadata, state, bindings, sealer, exchange, None)
    }

    /// Builds callback ingress and optionally continues setup after the callback
    /// claim and credential stage have been durably recorded.
    pub fn callback_ingress_with_continuation<V, R>(
        &self,
        metadata: PinnedAuthorizationMetadata,
        state: &SharedStateAuthority<V>,
        bindings: HmacCallbackBindings,
        sealer: XkeyCallbackSealer<R>,
        exchange: NatsAuthorizationCodeExchanger,
        continuation: Option<Arc<dyn crate::authorization_attempts::callback_gateway::StagedCallbackContinuation>>,
    ) -> Result<CallbackIngress<SingleTenantStateAuthority<V>, KvAttemptProjectDirectory>, ConsentRuntimeError>
    where
        V: CallbackStateVerifier + Clone + Send + Sync + 'static,
        R: XkeyRegistration + Send + Sync + 'static,
    {
        let routing = self
            .callback_routing
            .as_ref()
            .filter(|routing| routing.tenant_account_id == exchange.tenant())
            .ok_or(ConsentRuntimeError::CallbackTenantMismatch)?;
        let mut services = CallbackServicePool::new();
        services.insert(CallbackService::new(
            self.parent.clone(),
            self.attempts.clone(),
            state.verifier(),
            bindings,
            PinnedConsentRoutes::new(self.clone(), metadata),
            sealer,
            GuardedAuthorizationCodeExchanger::new(self.attempts.clone(), self.parent.clone(), exchange),
        ))?;
        if let Some(continuation) = continuation {
            services = services.with_continuation(&self.parent, continuation)?;
        }
        Ok(CallbackIngress::new(
            state.tenant_verifier(routing.tenant_account_id.clone()),
            routing.directory.clone(),
            services,
        ))
    }

    pub fn parent(&self) -> &types::ProjectResourceParent {
        &self.parent
    }

    pub fn attempts(&self) -> &AuthorizationAttemptStore {
        &self.attempts
    }

    pub fn connections(&self) -> &ConnectorRuntime {
        &self.connections
    }

    fn require_parent(&self, parent: Option<&types::ProjectResourceParent>) -> Result<(), ConsentRuntimeError> {
        let Some(parent) = parent else {
            return Err(ConsentRuntimeError::InvalidArgument(
                "project parent is required".to_owned(),
            ));
        };
        if parent == &self.parent {
            return Ok(());
        }
        Err(ConsentRuntimeError::ProjectMismatch {
            expected: project_id(&self.parent).unwrap_or_default().to_owned(),
            actual: parent
                .project_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
        })
    }
}

impl AttemptStore for ConsentRuntime {
    type Error = ConsentRuntimeError;

    async fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
        self.require_parent(Some(parent))?;
        Ok(self.attempts.load_attempt(parent, attempt_id).await?)
    }

    async fn begin_attempt(&self, command_id: CommandId, command: BeginAuthorization) -> Result<u64, Self::Error> {
        self.require_parent(command.0.resource_parent.as_option())?;
        if let Some(routing) = &self.callback_routing {
            let attempt_id = command
                .0
                .attempt_id
                .as_option()
                .ok_or(AttemptDirectoryError::InvalidAttempt)?;
            // Register before genesis so a lost append acknowledgement cannot strand the callback route.
            routing
                .directory
                .register(&routing.tenant_account_id, &attempt_id.value, &self.parent)
                .await?;
        }
        Ok(self.attempts.begin_attempt(command_id, command).await?)
    }

    async fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.require_parent(command.parent())?;
        Ok(self
            .attempts
            .transition_attempt(command_id, command, expected_revision)
            .await?)
    }

    async fn recover_attempt_command(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        self.require_parent(Some(parent))?;
        Ok(self
            .attempts
            .recover_attempt_command(parent, attempt_id, command_id)
            .await?)
    }
}

impl ConsentConnection for ConsentRuntime {
    type Error = ConsentRuntimeError;

    async fn reserve_connection(
        &self,
        command_id: CommandId,
        command: connections_v1::ReserveConnection,
    ) -> Result<u64, Self::Error> {
        self.require_parent(command.resource_parent.as_option())?;
        Ok(self
            .connections
            .reserve_connection_with_command_id(&ReserveConnection(command), command_id)
            .await?)
    }

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        self.require_parent(Some(parent))?;
        let (state, revision) = self.connections.load_connection(parent, connection_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn abort_connection(
        &self,
        command_id: CommandId,
        command: connections_v1::AbortConnection,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.require_parent(command.resource_parent.as_option())?;
        Ok(self
            .connections
            .update_connection_with_command_id(&UpdateConnection::Abort(command), expected_revision, command_id)
            .await?)
    }
}

fn project_id(parent: &types::ProjectResourceParent) -> Result<&str, ConsentRuntimeError> {
    parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ConsentRuntimeError::InvalidArgument("project id is required".to_owned()))
}

fn require_durable_bucket(store: &kv::Store, role: &str) -> Result<(), ConsentRuntimeError> {
    let config = &store.stream.cached_info().config;
    if config.storage != stream::StorageType::File {
        return Err(ConsentRuntimeError::BucketNotDurable(format!(
            "{role} must use file storage"
        )));
    }
    if !config.max_age.is_zero() {
        return Err(ConsentRuntimeError::BucketNotDurable(format!(
            "{role} must not expire entries"
        )));
    }
    if config.max_bytes > 0 || config.max_messages > 0 {
        return Err(ConsentRuntimeError::BucketNotDurable(format!(
            "{role} must not evict entries"
        )));
    }
    Ok(())
}

fn subject_patterns_overlap(left: &str, right: &str) -> bool {
    let left = left.split('.').collect::<Vec<_>>();
    let right = right.split('.').collect::<Vec<_>>();
    subject_tokens_overlap(&left, &right)
}

fn subject_tokens_overlap(left: &[&str], right: &[&str]) -> bool {
    match (left.first(), right.first()) {
        (None, None) => true,
        (Some(&">"), _) => !right.is_empty(),
        (_, Some(&">")) => !left.is_empty(),
        (Some(left_token), Some(right_token)) => {
            (*left_token == *right_token || *left_token == "*" || *right_token == "*")
                && subject_tokens_overlap(&left[1..], &right[1..])
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;

#[async_trait]
impl ConsentCatalogSource for ConsentRuntime {
    type Error = ConsentRuntimeError;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        AdminStore::load_release(&self.connections, parent, release_id)
            .await
            .map_err(ConsentRuntimeError::Connections)
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        AdminStore::load_app(&self.connections, parent, app_id)
            .await
            .map_err(ConsentRuntimeError::Connections)
    }

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        AdminStore::list_apps(&self.connections, parent, page_size, page_token)
            .await
            .map_err(ConsentRuntimeError::Connections)
    }
}

impl ConsentRedirectAuthority for ConsentRuntime {
    type Error = ConsentRuntimeError;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        AdminStore::load_release(&self.connections, parent, release_id)
            .await
            .map_err(ConsentRuntimeError::Connections)
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        AdminStore::load_app(&self.connections, parent, app_id)
            .await
            .map_err(ConsentRuntimeError::Connections)
    }
}
