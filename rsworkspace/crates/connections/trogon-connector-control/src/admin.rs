//! ProviderConfigurationService administration handlers.
//!
//! Transport authentication is supplied by the caller. Handlers validate the
//! typed request, authorize the exact parent, recover or claim the durable
//! mutation receipt, then dispatch one aggregate command.

use std::collections::HashMap;
use std::str::FromStr as _;
use std::sync::Mutex;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::CommandId;
use trogonai_proto::connections::administration::v1alpha1 as admin_v1;
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;
use trogonai_proto::connections::control::v1alpha1 as control_v1;
use trogonai_proto::connections::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_proto::connections::provider_apps::v1alpha1 as apps_v1;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;

use crate::admin_requests::{
    AdminMutationClaim, AdminMutationCreate, AdminMutationKey, AdminMutationPhase, AdminMutationRecord,
    AdminMutationStore, AdminMutationTarget, AdminMutationTargetKind,
};
use crate::catalog::{BlockRelease, DeprecateRelease, PublishRelease};
use crate::page_cursor_key::{PageCursorError, PageCursorKey};
use crate::provider_apps::{ReserveApp, UpdateApp};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdminError {
    #[error("invalid request: {0}")]
    InvalidArgument(String),
    #[error(transparent)]
    PageCursor(#[from] PageCursorError),
    #[error("resource is not available")]
    ResourceNotAvailable,
    #[error("permission denied")]
    PermissionDenied,
    #[error("stream revision conflict")]
    RevisionConflict,
    #[error("idempotency conflict")]
    IdempotencyConflict,
    #[error("request is outside the issuance window")]
    RequestExpired,
    #[error("mutation outcome is unknown")]
    OutcomeUnknown,
    #[error("storage unavailable: {0}")]
    Unavailable(String),
    #[error("internal failure: {0}")]
    Internal(String),
}

impl AdminError {
    pub fn failure_reason(&self) -> control_v1::ControlFailureReason {
        match self {
            AdminError::InvalidArgument(_)
            | AdminError::PageCursor(PageCursorError::InvalidToken | PageCursorError::Expired) => {
                control_v1::ControlFailureReason::InvalidArgument
            }
            AdminError::ResourceNotAvailable => control_v1::ControlFailureReason::ResourceNotAvailable,
            AdminError::PermissionDenied => control_v1::ControlFailureReason::PermissionDenied,
            AdminError::RevisionConflict => control_v1::ControlFailureReason::RevisionConflict,
            AdminError::IdempotencyConflict => control_v1::ControlFailureReason::IdempotencyConflict,
            AdminError::RequestExpired => control_v1::ControlFailureReason::RequestExpired,
            AdminError::OutcomeUnknown => control_v1::ControlFailureReason::OutcomeUnknown,
            AdminError::Unavailable(_) => control_v1::ControlFailureReason::Unavailable,
            AdminError::Internal(_) | AdminError::PageCursor(_) => control_v1::ControlFailureReason::Unavailable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminNamespace {
    Platform,
    Tenant(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminContext {
    pub namespace: AdminNamespace,
    pub principal: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminAction {
    PublishRelease,
    ReadRelease,
    DeprecateRelease,
    BlockRelease,
    CreateApp,
    UpdateApp,
    ReadApp,
    ProvisionGrant,
    ReadConnection,
    DisconnectConnection,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AdminParent {
    Catalog(types::ConnectorReleaseParent),
    App(types::ProviderAppParent),
    Connection(types::ProjectResourceParent),
}

pub trait AdminAuthorizer {
    fn authorize(&self, context: &AdminContext, action: AdminAction, parent: &AdminParent) -> Result<(), AdminError>;
}

pub struct DenyAll;

impl AdminAuthorizer for DenyAll {
    fn authorize(
        &self,
        _context: &AdminContext,
        _action: AdminAction,
        _parent: &AdminParent,
    ) -> Result<(), AdminError> {
        Err(AdminError::PermissionDenied)
    }
}

#[cfg(test)]
pub(crate) struct AllowAll;

#[cfg(test)]
impl AdminAuthorizer for AllowAll {
    fn authorize(
        &self,
        _context: &AdminContext,
        _action: AdminAction,
        _parent: &AdminParent,
    ) -> Result<(), AdminError> {
        Ok(())
    }
}

pub trait AdminStore {
    type Error: std::error::Error + Send + Sync + 'static;

    fn publish_release(
        &self,
        command_id: CommandId,
        command: PublishRelease,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn deprecate_release(
        &self,
        command_id: CommandId,
        command: DeprecateRelease,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn block_release(
        &self,
        command_id: CommandId,
        command: BlockRelease,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn recover_release_command(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
        command_id: CommandId,
    ) -> impl Future<Output = Result<Option<u64>, Self::Error>> + Send;
    fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> impl Future<Output = Result<Option<(ConnectorRelease, u64)>, Self::Error>> + Send;
    fn list_releases(
        &self,
        parent: &types::ConnectorReleaseParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> impl Future<Output = Result<(Vec<resources_v1::ConnectorReleaseResource>, Option<String>), Self::Error>> + Send;
    fn reserve_app(
        &self,
        command_id: CommandId,
        command: ReserveApp,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn update_app(
        &self,
        command_id: CommandId,
        command: UpdateApp,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn recover_app_command(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
        command_id: CommandId,
    ) -> impl Future<Output = Result<Option<u64>, Self::Error>> + Send;
    fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> impl Future<Output = Result<Option<(ProviderApp, u64)>, Self::Error>> + Send;
    fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> impl Future<Output = Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error>> + Send;
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AdminRequestKey {
    pub namespace: String,
    pub principal: String,
    pub action: String,
    pub parent: String,
    pub request_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdminRequestEntry {
    pub intent_digest: [u8; 32],
    pub response: Vec<u8>,
}

pub trait AdminRequestStore {
    type Error: std::error::Error + Send + Sync + 'static;

    fn get(&self, key: &AdminRequestKey)
    -> impl Future<Output = Result<Option<AdminRequestEntry>, Self::Error>> + Send;
    fn put(
        &self,
        key: AdminRequestKey,
        entry: AdminRequestEntry,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

#[derive(Default)]
pub struct InMemoryAdminRequests {
    entries: Mutex<HashMap<AdminRequestKey, AdminRequestEntry>>,
}

impl InMemoryAdminRequests {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AdminRequestStore for InMemoryAdminRequests {
    type Error = std::convert::Infallible;

    async fn get(&self, key: &AdminRequestKey) -> Result<Option<AdminRequestEntry>, Self::Error> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned())
    }

    async fn put(&self, key: AdminRequestKey, entry: AdminRequestEntry) -> Result<(), Self::Error> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, entry);
        Ok(())
    }
}

pub trait Clock {
    fn now_seconds(&self) -> i64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_seconds(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default()
    }
}

fn mutation_parts(mutation: &control_v1::ControlMutation) -> Result<(&str, i64, Option<u64>), AdminError> {
    let request_id = mutation
        .request_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AdminError::InvalidArgument("request_id is required".to_owned()))?;
    let issued_at = mutation
        .issued_at
        .as_option()
        .ok_or_else(|| AdminError::InvalidArgument("issued_at is required".to_owned()))?;
    Ok((request_id, issued_at.seconds, mutation.expected_revision))
}

fn check_issuance_window(now_seconds: i64, issued_at: i64) -> Result<(), AdminError> {
    if issued_at < now_seconds - 600 || issued_at > now_seconds + 30 {
        return Err(AdminError::RequestExpired);
    }
    Ok(())
}

fn intent_digest<T: serde::Serialize>(value: &T) -> Result<[u8; 32], AdminError> {
    let bytes = serde_json::to_vec(value).map_err(|error| AdminError::Internal(error.to_string()))?;
    Ok(Sha256::digest(&bytes).into())
}

fn namespace_key(context: &AdminContext) -> String {
    match &context.namespace {
        AdminNamespace::Platform => "platform".to_owned(),
        AdminNamespace::Tenant(tenant) => format!("tenant:{tenant}"),
    }
}

fn release_parent_key(parent: &types::ConnectorReleaseParent) -> String {
    parent
        .connector_id
        .as_option()
        .map(|id| id.value.clone())
        .unwrap_or_default()
}

fn app_parent_key(parent: &types::ProviderAppParent) -> String {
    match parent.scope.as_ref() {
        Some(types::provider_app_parent::Scope::Platform(_)) => "platform".to_owned(),
        Some(types::provider_app_parent::Scope::Project(project)) => project
            .project_id
            .as_option()
            .map(|id| format!("project:{}", id.value))
            .unwrap_or_default(),
        None => String::new(),
    }
}

fn release_resource(release: &ConnectorRelease, revision: u64) -> resources_v1::ConnectorReleaseResource {
    resources_v1::ConnectorReleaseResource {
        resource: resources_v1::ConnectorReleaseResourceName {
            resource_parent: release.resource_parent.clone(),
            release_id: release.release_id.clone(),
        }
        .into(),
        state: release.clone().into(),
        stream_revision: revision,
    }
}

fn app_registration(app: &ProviderApp) -> Option<admin_v1::provider_app_status::Registration> {
    let kind = app.kind.as_option()?.kind.as_ref()?;
    let registration = match kind {
        apps_v1::provider_app_kind::Kind::OauthClient(client) => {
            admin_v1::provider_app_status::Registration::Oauth(Box::new(admin_v1::OAuthRegistrationStatus {
                client_id: client.client_id.clone(),
                client_authentication_method: client.client_authentication_method,
                redirect_uris: client.redirect_uris.clone(),
                scope_ceiling: client.scope_ceiling.clone(),
                kind: admin_v1::ClientRegistrationKind::OauthClient.into(),
            }))
        }
        apps_v1::provider_app_kind::Kind::ClientIdMetadataDocument(client) => {
            admin_v1::provider_app_status::Registration::Oauth(Box::new(admin_v1::OAuthRegistrationStatus {
                client_id: client.document_url.clone(),
                client_authentication_method: client.client_authentication_method,
                redirect_uris: Vec::new(),
                scope_ceiling: Vec::new(),
                kind: admin_v1::ClientRegistrationKind::MetadataDocument.into(),
            }))
        }
        apps_v1::provider_app_kind::Kind::DynamicClient(client) => {
            admin_v1::provider_app_status::Registration::Oauth(Box::new(admin_v1::OAuthRegistrationStatus {
                client_id: client.client_id.clone(),
                client_authentication_method: client.client_authentication_method,
                redirect_uris: client.redirect_uris.clone(),
                scope_ceiling: Vec::new(),
                kind: admin_v1::ClientRegistrationKind::DynamicClient.into(),
            }))
        }
        apps_v1::provider_app_kind::Kind::GrantClient(client) => {
            let method = match client.client_authentication.as_ref() {
                Some(apps_v1::grant_client_app::ClientAuthentication::ClientSecretBasic(_)) => {
                    types::ClientAuthenticationMethod::ClientSecretBasic
                }
                Some(apps_v1::grant_client_app::ClientAuthentication::ClientSecretPost(_)) => {
                    types::ClientAuthenticationMethod::ClientSecretPost
                }
                Some(apps_v1::grant_client_app::ClientAuthentication::SigningKey(_)) => {
                    types::ClientAuthenticationMethod::PrivateKeyJwt
                }
                None => types::ClientAuthenticationMethod::Unspecified,
            };
            admin_v1::provider_app_status::Registration::Oauth(Box::new(admin_v1::OAuthRegistrationStatus {
                client_id: client.client_id.clone(),
                client_authentication_method: method.into(),
                redirect_uris: Vec::new(),
                scope_ceiling: client.scope_ceiling.clone(),
                kind: admin_v1::ClientRegistrationKind::GrantClient.into(),
            }))
        }
        apps_v1::provider_app_kind::Kind::InstallationApp(app) => {
            admin_v1::provider_app_status::Registration::InstallationAppId(app.app_id.clone())
        }
    };
    Some(registration)
}

pub fn app_status(app: &ProviderApp, revision: u64) -> admin_v1::ProviderAppStatus {
    admin_v1::ProviderAppStatus {
        resource: resources_v1::ProviderAppResourceName {
            resource_parent: app.resource_parent.clone(),
            provider_app_id: app.provider_app_id.clone(),
        }
        .into(),
        connector_id: app.connector_id.clone(),
        issuer: app.issuer.clone(),
        origin: app.origin,
        lifecycle: app.lifecycle,
        stream_revision: revision,
        cleanup: app.cleanup.clone(),
        registration: app_registration(app),
    }
}

pub struct ProviderAdministration<S, A, R> {
    store: S,
    authorizer: A,
    requests: R,
    clock: Box<dyn Clock + Send + Sync>,
    page_cursor_key: PageCursorKey,
}

struct MutationPermit {
    key: AdminMutationKey,
    claim: AdminMutationClaim,
    revision: u64,
    command_id: CommandId,
}

enum MutationGate {
    Execute(Box<MutationPermit>),
    Replay(Vec<u8>),
}

struct MutationRequest<'a> {
    action: AdminAction,
    target: &'a AdminMutationTarget,
    mutation: &'a control_v1::ControlMutation,
    intent_digest: [u8; 32],
}

struct MutationBinding<'a> {
    method: &'a str,
    parent: &'a str,
    target: &'a AdminMutationTarget,
    intent_digest: [u8; 32],
    command_id: CommandId,
}

fn same_claim_identity(left: &AdminMutationClaim, right: &AdminMutationClaim) -> bool {
    left.method == right.method
        && left.parent == right.parent
        && left.target == right.target
        && left.intent_digest == right.intent_digest
        && left.command_id == right.command_id
}

fn claim_matches(claim: &AdminMutationClaim, binding: &MutationBinding<'_>) -> bool {
    claim.method == binding.method
        && claim.parent == binding.parent
        && claim.target == *binding.target
        && claim.intent_digest == binding.intent_digest
        && claim.command_id == binding.command_id.to_string()
}

fn scoped_command_id(key: &AdminMutationKey, request_command_id: CommandId) -> CommandId {
    CommandId::derive(&request_command_id.as_uuid(), key.storage_key().as_bytes())
}

impl<S, A, R> ProviderAdministration<S, A, R>
where
    S: AdminStore,
    A: AdminAuthorizer,
    R: AdminMutationStore,
{
    pub fn new(store: S, authorizer: A, requests: R, page_cursor_key: PageCursorKey) -> Self {
        Self {
            store,
            authorizer,
            requests,
            clock: Box::new(SystemClock),
            page_cursor_key,
        }
    }

    pub fn with_clock(mut self, clock: impl Clock + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    fn authorize(&self, context: &AdminContext, action: AdminAction, parent: &AdminParent) -> Result<(), AdminError> {
        self.authorizer.authorize(context, action, parent)
    }

    async fn begin_mutation<Rec, Fut>(
        &self,
        context: &AdminContext,
        request: MutationRequest<'_>,
        recover: Rec,
        response_for: &(dyn Fn(u64) -> Vec<u8> + Sync),
    ) -> Result<MutationGate, AdminError>
    where
        Rec: FnOnce(CommandId) -> Fut,
        Fut: Future<Output = Result<Option<u64>, AdminError>>,
    {
        let MutationRequest {
            action,
            target,
            mutation,
            intent_digest,
        } = request;
        let method = match action {
            AdminAction::PublishRelease => "PublishRelease",
            AdminAction::DeprecateRelease | AdminAction::BlockRelease => "ChangeReleaseStanding",
            AdminAction::CreateApp => "CreateApp",
            AdminAction::UpdateApp => "UpdateApp",
            _ => return Err(AdminError::Internal("unsupported administration mutation".to_owned())),
        }
        .to_owned();
        let parent = target.parent.as_str();
        let (request_id, issued_at, _) = mutation_parts(mutation)?;
        let request_command_id = CommandId::from_str(request_id)
            .map_err(|_| AdminError::InvalidArgument("request_id must be a UUID".to_owned()))?;
        let key = AdminMutationKey {
            owner: namespace_key(context),
            principal: context.principal.clone(),
            method: method.clone(),
            parent: parent.to_owned(),
            request_id: request_id.to_owned(),
        };
        let command_id = scoped_command_id(&key, request_command_id);
        let binding = MutationBinding {
            method: &method,
            parent,
            target,
            intent_digest,
            command_id,
        };

        if let Some(record) = self
            .requests
            .load(&key)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
        {
            return self.resume_mutation(key, record, binding, recover, response_for).await;
        }

        check_issuance_window(self.clock.now_seconds(), issued_at)?;
        let claim = AdminMutationClaim {
            method: method.clone(),
            parent: parent.to_owned(),
            target: target.clone(),
            intent_digest: binding.intent_digest,
            command_id: command_id.to_string(),
            phase: AdminMutationPhase::Claimed,
            response: None,
        };
        match self
            .requests
            .create(&key, &claim)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
        {
            AdminMutationCreate::Created(revision) => Ok(MutationGate::Execute(Box::new(MutationPermit {
                key,
                claim,
                revision,
                command_id,
            }))),
            AdminMutationCreate::AlreadyExists => {
                let record = self
                    .requests
                    .load(&key)
                    .await
                    .map_err(|error| AdminError::Unavailable(error.to_string()))?
                    .ok_or_else(|| AdminError::Unavailable("mutation claim disappeared".to_owned()))?;
                self.resume_mutation(key, record, binding, recover, response_for).await
            }
        }
    }

    async fn resume_mutation<Rec, Fut>(
        &self,
        key: AdminMutationKey,
        record: AdminMutationRecord,
        binding: MutationBinding<'_>,
        recover: Rec,
        response_for: &(dyn Fn(u64) -> Vec<u8> + Sync),
    ) -> Result<MutationGate, AdminError>
    where
        Rec: FnOnce(CommandId) -> Fut,
        Fut: Future<Output = Result<Option<u64>, AdminError>>,
    {
        if !claim_matches(&record.claim, &binding) {
            return Err(AdminError::IdempotencyConflict);
        }
        if record.claim.phase == AdminMutationPhase::Committed {
            return record
                .claim
                .response
                .map(MutationGate::Replay)
                .ok_or_else(|| AdminError::Internal("committed mutation has no response".to_owned()));
        }

        if let Some(revision) = recover(binding.command_id).await? {
            let response = response_for(revision);
            let mut settled = record.claim.clone();
            settled.phase = AdminMutationPhase::Committed;
            settled.response = Some(response.clone());
            if self
                .requests
                .compare_and_swap(&key, record.revision, &settled)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
            {
                return Ok(MutationGate::Replay(response));
            }
            let latest = self
                .requests
                .load(&key)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
                .ok_or_else(|| AdminError::Unavailable("mutation claim disappeared".to_owned()))?;
            if claim_matches(&latest.claim, &binding) && latest.claim.phase == AdminMutationPhase::Committed {
                return latest
                    .claim
                    .response
                    .map(MutationGate::Replay)
                    .ok_or_else(|| AdminError::Internal("committed mutation has no response".to_owned()));
            }
            return Err(AdminError::OutcomeUnknown);
        }

        if record.claim.phase == AdminMutationPhase::Claimed {
            let mut unknown = record.claim.clone();
            unknown.phase = AdminMutationPhase::OutcomeUnknown;
            if !self
                .requests
                .compare_and_swap(&key, record.revision, &unknown)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
            {
                let latest = self
                    .requests
                    .load(&key)
                    .await
                    .map_err(|error| AdminError::Unavailable(error.to_string()))?
                    .ok_or_else(|| AdminError::Unavailable("mutation claim disappeared".to_owned()))?;
                if claim_matches(&latest.claim, &binding) && latest.claim.phase == AdminMutationPhase::Committed {
                    return latest
                        .claim
                        .response
                        .map(MutationGate::Replay)
                        .ok_or_else(|| AdminError::Internal("committed mutation has no response".to_owned()));
                }
            }
        }
        Err(AdminError::OutcomeUnknown)
    }

    async fn finish_mutation(&self, permit: MutationPermit, response: Vec<u8>) -> Result<(), AdminError> {
        let mut settled = permit.claim.clone();
        settled.phase = AdminMutationPhase::Committed;
        settled.response = Some(response);
        let mut revision = permit.revision;
        for _ in 0..4 {
            if self
                .requests
                .compare_and_swap(&permit.key, revision, &settled)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
            {
                return Ok(());
            }
            let current = self
                .requests
                .load(&permit.key)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
                .ok_or_else(|| AdminError::Unavailable("mutation claim disappeared".to_owned()))?;
            if !same_claim_identity(&current.claim, &permit.claim) {
                return Err(AdminError::IdempotencyConflict);
            }
            if current.claim.phase == AdminMutationPhase::Committed {
                return if current.claim.response == settled.response {
                    Ok(())
                } else {
                    Err(AdminError::Internal(
                        "committed mutation response differs from the executed command".to_owned(),
                    ))
                };
            }
            revision = current.revision;
        }
        Err(AdminError::Unavailable(
            "mutation receipt compare-and-swap did not settle".to_owned(),
        ))
    }

    async fn mark_outcome_unknown(&self, permit: &MutationPermit) {
        let mut unknown = permit.claim.clone();
        unknown.phase = AdminMutationPhase::OutcomeUnknown;
        let mut revision = permit.revision;
        for _ in 0..4 {
            match self.requests.compare_and_swap(&permit.key, revision, &unknown).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(_) => return,
            }
            let Ok(Some(current)) = self.requests.load(&permit.key).await else {
                return;
            };
            if !same_claim_identity(&current.claim, &permit.claim)
                || current.claim.phase == AdminMutationPhase::Committed
            {
                return;
            }
            revision = current.revision;
        }
    }

    pub async fn publish_connector_release(
        &self,
        context: &AdminContext,
        request: admin_v1::PublishConnectorReleaseRequest,
    ) -> Result<admin_v1::PublishConnectorReleaseResponse, AdminError> {
        let publication = request
            .publication
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("publication is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        if mutation.expected_revision.is_some() {
            return Err(AdminError::InvalidArgument(
                "publication requires a new stream".to_owned(),
            ));
        }
        let parent = publication
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let command = publication
            .command
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("command is required".to_owned()))?;
        if command.resource_parent.as_option() != Some(&parent) {
            return Err(AdminError::InvalidArgument(
                "request parent must equal command resource parent".to_owned(),
            ));
        }
        self.authorize(
            context,
            AdminAction::PublishRelease,
            &AdminParent::Catalog(parent.clone()),
        )?;
        let parent_key = release_parent_key(&parent);
        let release_id = command
            .release_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let target = AdminMutationTarget {
            kind: AdminMutationTargetKind::Release,
            parent: parent_key.clone(),
            resource_id: release_id.clone(),
        };
        let response_parent = parent.clone();
        let response_release_id = command.release_id.clone();
        let build_response = |revision| {
            admin_v1::PublishConnectorReleaseResponse {
                committed: resources_v1::CreateConnectorReleaseResponse {
                    resource: resources_v1::ConnectorReleaseResourceName {
                        resource_parent: response_parent.clone().into(),
                        release_id: response_release_id.clone(),
                    }
                    .into(),
                    stream_revision: revision,
                }
                .into(),
            }
            .encode_to_vec()
        };
        let recovery_parent = parent.clone();
        let recovery_release_id = release_id.clone();
        let permit = match self
            .begin_mutation(
                context,
                MutationRequest {
                    action: AdminAction::PublishRelease,
                    target: &target,
                    mutation: &mutation,
                    intent_digest: intent_digest(&request)?,
                },
                move |command_id| {
                    let parent = recovery_parent.clone();
                    let release_id = recovery_release_id.clone();
                    async move {
                        self.store
                            .recover_release_command(&parent, &release_id, command_id)
                            .await
                            .map_err(|error| AdminError::Unavailable(error.to_string()))
                    }
                },
                &build_response,
            )
            .await?
        {
            MutationGate::Replay(response) => {
                return admin_v1::PublishConnectorReleaseResponse::decode_from_slice(&response)
                    .map_err(|error| AdminError::Internal(error.to_string()));
            }
            MutationGate::Execute(permit) => *permit,
        };
        let revision = match self
            .store
            .publish_release(permit.command_id, PublishRelease(command))
            .await
        {
            Ok(revision) => revision,
            Err(error) => {
                self.mark_outcome_unknown(&permit).await;
                return Err(AdminError::Unavailable(error.to_string()));
            }
        };
        let response = admin_v1::PublishConnectorReleaseResponse {
            committed: resources_v1::CreateConnectorReleaseResponse {
                resource: resources_v1::ConnectorReleaseResourceName {
                    resource_parent: parent.clone().into(),
                    release_id: response_release_id,
                }
                .into(),
                stream_revision: revision,
            }
            .into(),
        };
        let bytes = response.encode_to_vec();
        self.finish_mutation(permit, bytes).await?;
        Ok(response)
    }

    pub async fn get_connector_release(
        &self,
        context: &AdminContext,
        request: resources_v1::GetConnectorReleaseRequest,
    ) -> Result<resources_v1::GetConnectorReleaseResponse, AdminError> {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource parent is required".to_owned()))?;
        self.authorize(context, AdminAction::ReadRelease, &AdminParent::Catalog(parent.clone()))?;
        let release_id = resource
            .release_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let (release, revision) = self
            .store
            .load_release(&parent, release_id)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        if release.resource_parent.as_option() != Some(&parent) || release.release_id.value != release_id {
            return Err(AdminError::ResourceNotAvailable);
        }
        Ok(resources_v1::GetConnectorReleaseResponse {
            resource: release_resource(&release, revision).into(),
        })
    }

    pub async fn list_connector_releases(
        &self,
        context: &AdminContext,
        request: resources_v1::ListConnectorReleasesRequest,
    ) -> Result<resources_v1::ListConnectorReleasesResponse, AdminError> {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let collection = AdminParent::Catalog(parent.clone());
        self.authorize(context, AdminAction::ReadRelease, &collection)?;
        let (page_size, position, expires_at) = self.page_request(context, &collection, request.page.as_option())?;
        let (resources, next) = self
            .store
            .list_releases(&parent, page_size, position.as_deref())
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        Ok(resources_v1::ListConnectorReleasesResponse {
            parent: parent.into(),
            resources,
            next_page_token: next
                .map(|position| self.page_cursor_key.seal(context, &collection, &position, expires_at))
                .transpose()?,
        })
    }

    pub async fn change_connector_release_standing(
        &self,
        context: &AdminContext,
        request: admin_v1::ChangeConnectorReleaseStandingRequest,
    ) -> Result<admin_v1::ChangeConnectorReleaseStandingResponse, AdminError> {
        use admin_v1::change_connector_release_standing_request::Change;

        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        let expected_revision = mutation
            .expected_revision
            .ok_or_else(|| AdminError::InvalidArgument("expected revision is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource parent is required".to_owned()))?;
        let change = request
            .change
            .as_ref()
            .ok_or_else(|| AdminError::InvalidArgument("change is required".to_owned()))?;
        let action = match change {
            Change::Deprecate(_) => AdminAction::DeprecateRelease,
            Change::Block(_) => AdminAction::BlockRelease,
        };
        self.authorize(context, action, &AdminParent::Catalog(parent.clone()))?;
        let parent_key = release_parent_key(&parent);
        let release_id = resource
            .release_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let target = AdminMutationTarget {
            kind: AdminMutationTargetKind::Release,
            parent: parent_key.clone(),
            resource_id: release_id.clone(),
        };
        let response_resource = resource.clone();
        let build_response = |revision| {
            admin_v1::ChangeConnectorReleaseStandingResponse {
                resource: response_resource.clone().into(),
                stream_revision: revision,
            }
            .encode_to_vec()
        };
        let recovery_parent = parent.clone();
        let recovery_release_id = release_id.clone();
        let permit = match self
            .begin_mutation(
                context,
                MutationRequest {
                    action,
                    target: &target,
                    mutation: &mutation,
                    intent_digest: intent_digest(&request)?,
                },
                move |command_id| {
                    let parent = recovery_parent.clone();
                    let release_id = recovery_release_id.clone();
                    async move {
                        self.store
                            .recover_release_command(&parent, &release_id, command_id)
                            .await
                            .map_err(|error| AdminError::Unavailable(error.to_string()))
                    }
                },
                &build_response,
            )
            .await?
        {
            MutationGate::Replay(response) => {
                return admin_v1::ChangeConnectorReleaseStandingResponse::decode_from_slice(&response)
                    .map_err(|error| AdminError::Internal(error.to_string()));
            }
            MutationGate::Execute(permit) => *permit,
        };
        let outcome = match change {
            Change::Deprecate(notice) => self
                .store
                .deprecate_release(
                    permit.command_id,
                    DeprecateRelease(catalog_v1::DeprecateConnectorRelease {
                        release_id: resource.release_id.clone(),
                        notice: (**notice).clone().into(),
                        resource_parent: parent.clone().into(),
                    }),
                    expected_revision,
                )
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string())),
            Change::Block(reason) => self
                .store
                .block_release(
                    permit.command_id,
                    BlockRelease(catalog_v1::BlockConnectorRelease {
                        release_id: resource.release_id.clone(),
                        reason: *reason,
                        resource_parent: parent.clone().into(),
                    }),
                    expected_revision,
                )
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string())),
        };
        let revision = match outcome {
            Ok(revision) => revision,
            Err(error) => {
                self.mark_outcome_unknown(&permit).await;
                return Err(error);
            }
        };
        let response = admin_v1::ChangeConnectorReleaseStandingResponse {
            resource: resource.into(),
            stream_revision: revision,
        };
        let bytes = response.encode_to_vec();
        self.finish_mutation(permit, bytes).await?;
        Ok(response)
    }

    pub async fn create_provider_app(
        &self,
        context: &AdminContext,
        request: admin_v1::CreateProviderAppRequest,
    ) -> Result<admin_v1::CreateProviderAppResponse, AdminError> {
        let reservation = request
            .reservation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("reservation is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        if mutation.expected_revision.is_some() {
            return Err(AdminError::InvalidArgument(
                "app creation requires a new stream".to_owned(),
            ));
        }
        let parent = reservation
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let command = reservation
            .command
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("command is required".to_owned()))?;
        if command.resource_parent.as_option() != Some(&parent) {
            return Err(AdminError::InvalidArgument(
                "request parent must equal command resource parent".to_owned(),
            ));
        }
        if !matches!(
            command.origin.to_i32(),
            x if x == apps_v1::ProviderAppOrigin::PlatformManaged as i32
                || x == apps_v1::ProviderAppOrigin::CustomerSupplied as i32
        ) {
            return Err(AdminError::InvalidArgument(
                "operators reserve only platform or customer registrations".to_owned(),
            ));
        }
        self.authorize(context, AdminAction::CreateApp, &AdminParent::App(parent.clone()))?;
        let parent_key = app_parent_key(&parent);
        let app_id = command
            .provider_app_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let target = AdminMutationTarget {
            kind: AdminMutationTargetKind::ProviderApp,
            parent: parent_key.clone(),
            resource_id: app_id.clone(),
        };
        let response_parent = parent.clone();
        let response_app_id = command.provider_app_id.clone();
        let build_response = |revision| {
            admin_v1::CreateProviderAppResponse {
                committed: resources_v1::CreateProviderAppResponse {
                    resource: resources_v1::ProviderAppResourceName {
                        resource_parent: response_parent.clone().into(),
                        provider_app_id: response_app_id.clone(),
                    }
                    .into(),
                    stream_revision: revision,
                }
                .into(),
            }
            .encode_to_vec()
        };
        let recovery_parent = parent.clone();
        let recovery_app_id = app_id.clone();
        let permit = match self
            .begin_mutation(
                context,
                MutationRequest {
                    action: AdminAction::CreateApp,
                    target: &target,
                    mutation: &mutation,
                    intent_digest: intent_digest(&request)?,
                },
                move |command_id| {
                    let parent = recovery_parent.clone();
                    let app_id = recovery_app_id.clone();
                    async move {
                        self.store
                            .recover_app_command(&parent, &app_id, command_id)
                            .await
                            .map_err(|error| AdminError::Unavailable(error.to_string()))
                    }
                },
                &build_response,
            )
            .await?
        {
            MutationGate::Replay(response) => {
                return admin_v1::CreateProviderAppResponse::decode_from_slice(&response)
                    .map_err(|error| AdminError::Internal(error.to_string()));
            }
            MutationGate::Execute(permit) => *permit,
        };
        let revision = match self.store.reserve_app(permit.command_id, ReserveApp(command)).await {
            Ok(revision) => revision,
            Err(error) => {
                self.mark_outcome_unknown(&permit).await;
                return Err(AdminError::Unavailable(error.to_string()));
            }
        };
        let response = admin_v1::CreateProviderAppResponse {
            committed: resources_v1::CreateProviderAppResponse {
                resource: resources_v1::ProviderAppResourceName {
                    resource_parent: parent.clone().into(),
                    provider_app_id: response_app_id,
                }
                .into(),
                stream_revision: revision,
            }
            .into(),
        };
        let bytes = response.encode_to_vec();
        self.finish_mutation(permit, bytes).await?;
        Ok(response)
    }

    pub async fn update_provider_app(
        &self,
        context: &AdminContext,
        request: admin_v1::UpdateProviderAppRequest,
    ) -> Result<admin_v1::UpdateProviderAppResponse, AdminError> {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        let expected_revision = mutation
            .expected_revision
            .ok_or_else(|| AdminError::InvalidArgument("expected revision is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource parent is required".to_owned()))?;
        self.authorize(context, AdminAction::UpdateApp, &AdminParent::App(parent.clone()))?;
        let provider_app_id = resource.provider_app_id.clone();
        let parent_key = app_parent_key(&parent);
        let app_id = provider_app_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let target = AdminMutationTarget {
            kind: AdminMutationTargetKind::ProviderApp,
            parent: parent_key.clone(),
            resource_id: app_id.clone(),
        };
        let response_resource = resource.clone();
        let build_response = |revision| {
            admin_v1::UpdateProviderAppResponse {
                resource: response_resource.clone().into(),
                stream_revision: revision,
            }
            .encode_to_vec()
        };
        let recovery_parent = parent.clone();
        let recovery_app_id = app_id.clone();
        let permit = match self
            .begin_mutation(
                context,
                MutationRequest {
                    action: AdminAction::UpdateApp,
                    target: &target,
                    mutation: &mutation,
                    intent_digest: intent_digest(&request)?,
                },
                move |command_id| {
                    let parent = recovery_parent.clone();
                    let app_id = recovery_app_id.clone();
                    async move {
                        self.store
                            .recover_app_command(&parent, &app_id, command_id)
                            .await
                            .map_err(|error| AdminError::Unavailable(error.to_string()))
                    }
                },
                &build_response,
            )
            .await?
        {
            MutationGate::Replay(response) => {
                return admin_v1::UpdateProviderAppResponse::decode_from_slice(&response)
                    .map_err(|error| AdminError::Internal(error.to_string()));
            }
            MutationGate::Execute(permit) => *permit,
        };
        let command = match request.change.as_ref() {
            Some(admin_v1::update_provider_app_request::Change::Activate(activate)) => {
                UpdateApp::Activate(apps_v1::ActivateProviderApp {
                    provider_app_id: provider_app_id.clone(),
                    kind: activate.registration.clone(),
                    discovery: Default::default(),
                    resource_parent: parent.clone().into(),
                })
            }
            Some(admin_v1::update_provider_app_request::Change::Rotate(rotate)) => {
                let credential = match rotate.replacement.as_ref() {
                    Some(admin_v1::rotate_app_registration_credential::Replacement::Written(written)) => written
                        .secret
                        .as_option()
                        .cloned()
                        .ok_or_else(|| AdminError::InvalidArgument("written secret is required".to_owned()))?,
                    Some(admin_v1::rotate_app_registration_credential::Replacement::ExternalReference(reference)) => {
                        (**reference).clone()
                    }
                    None => {
                        return Err(AdminError::InvalidArgument(
                            "rotation replacement is required".to_owned(),
                        ));
                    }
                };
                UpdateApp::RotateCredential(apps_v1::RotateProviderAppCredential {
                    provider_app_id: provider_app_id.clone(),
                    role: rotate.role,
                    credential: credential.into(),
                    resource_parent: parent.clone().into(),
                })
            }
            Some(admin_v1::update_provider_app_request::Change::Disable(_)) => {
                UpdateApp::Disable(apps_v1::DisableProviderApp {
                    provider_app_id: provider_app_id.clone(),
                    resource_parent: parent.clone().into(),
                })
            }
            Some(admin_v1::update_provider_app_request::Change::Enable(_)) => {
                UpdateApp::Enable(apps_v1::EnableProviderApp {
                    provider_app_id: provider_app_id.clone(),
                    resource_parent: parent.clone().into(),
                })
            }
            Some(admin_v1::update_provider_app_request::Change::Retire(_)) => {
                UpdateApp::Revoke(apps_v1::RevokeProviderApp {
                    provider_app_id: provider_app_id.clone(),
                    reason: apps_v1::ProviderAppRevocationReason::IdentityAbandoned.into(),
                    resource_parent: parent.clone().into(),
                })
            }
            None => {
                return Err(AdminError::InvalidArgument("change is required".to_owned()));
            }
        };
        let revision = match self
            .store
            .update_app(permit.command_id, command, expected_revision)
            .await
        {
            Ok(revision) => revision,
            Err(error) => {
                self.mark_outcome_unknown(&permit).await;
                return Err(AdminError::Unavailable(error.to_string()));
            }
        };
        let response = admin_v1::UpdateProviderAppResponse {
            resource: resource.into(),
            stream_revision: revision,
        };
        let bytes = response.encode_to_vec();
        self.finish_mutation(permit, bytes).await?;
        Ok(response)
    }

    pub async fn get_provider_app(
        &self,
        context: &AdminContext,
        request: resources_v1::GetProviderAppRequest,
    ) -> Result<admin_v1::GetProviderAppResponse, AdminError> {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource parent is required".to_owned()))?;
        self.authorize(context, AdminAction::ReadApp, &AdminParent::App(parent.clone()))?;
        let app_id = resource
            .provider_app_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let (app, revision) = self
            .store
            .load_app(&parent, app_id)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        Ok(admin_v1::GetProviderAppResponse {
            status: app_status(&app, revision).into(),
        })
    }

    pub async fn list_provider_apps(
        &self,
        context: &AdminContext,
        request: resources_v1::ListProviderAppsRequest,
    ) -> Result<admin_v1::ListProviderAppsResponse, AdminError> {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let collection = AdminParent::App(parent.clone());
        self.authorize(context, AdminAction::ReadApp, &collection)?;
        let (page_size, position, expires_at) = self.page_request(context, &collection, request.page.as_option())?;
        let (resources, next) = self
            .store
            .list_apps(&parent, page_size, position.as_deref())
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        let apps = resources
            .iter()
            .filter_map(|resource| {
                resource
                    .state
                    .as_option()
                    .map(|app| app_status(app, resource.stream_revision))
            })
            .collect();
        Ok(admin_v1::ListProviderAppsResponse {
            parent: parent.into(),
            apps,
            next_page_token: next
                .map(|position| self.page_cursor_key.seal(context, &collection, &position, expires_at))
                .transpose()?,
        })
    }

    fn page_request(
        &self,
        context: &AdminContext,
        collection: &AdminParent,
        page: Option<&resources_v1::ResourcePageRequest>,
    ) -> Result<(u32, Option<String>, i64), AdminError> {
        const CURSOR_VALIDITY_SECONDS: i64 = 600;
        let now = self.clock.now_seconds();
        let page_size = page.and_then(|page| page.page_size).unwrap_or(50);
        if !(1..=200).contains(&page_size) {
            return Err(AdminError::InvalidArgument(
                "page size must be between 1 and 200".into(),
            ));
        }
        match page.and_then(|page| page.page_token.as_deref()) {
            Some(token) => {
                let (position, expires_at) = self.page_cursor_key.open(context, collection, token, now)?;
                Ok((page_size, Some(position), expires_at))
            }
            None => Ok((page_size, None, now.saturating_add(CURSOR_VALIDITY_SECONDS))),
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::admin_requests::InMemoryAdminMutations;
    use crate::provider_apps::ProviderAppState;
    use buffa_types::google::protobuf::Timestamp;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use trogon_decider::{Decider as _, Evolve as _};

    struct FixedClock;

    impl Clock for FixedClock {
        fn now_seconds(&self) -> i64 {
            1_000
        }
    }

    #[derive(Default)]
    struct MemoryStore {
        releases: Mutex<HashMap<String, (ConnectorRelease, u64)>>,
        apps: Mutex<HashMap<(String, String), (ProviderApp, u64)>>,
        release_commands: Mutex<HashMap<(String, String, String), u64>>,
        app_commands: Mutex<HashMap<(String, String, String), u64>>,
        command_count: AtomicUsize,
    }

    #[derive(Clone)]
    struct BarrierMutations {
        inner: InMemoryAdminMutations,
        barrier: std::sync::Arc<tokio::sync::Barrier>,
    }

    #[derive(Clone)]
    struct FailCompletionMutations {
        inner: InMemoryAdminMutations,
        fail: std::sync::Arc<AtomicBool>,
    }

    impl AdminMutationStore for FailCompletionMutations {
        type Error = std::convert::Infallible;

        async fn create(
            &self,
            key: &AdminMutationKey,
            claim: &AdminMutationClaim,
        ) -> Result<AdminMutationCreate, Self::Error> {
            self.inner.create(key, claim).await
        }

        async fn load(&self, key: &AdminMutationKey) -> Result<Option<AdminMutationRecord>, Self::Error> {
            self.inner.load(key).await
        }

        async fn compare_and_swap(
            &self,
            key: &AdminMutationKey,
            expected_revision: u64,
            claim: &AdminMutationClaim,
        ) -> Result<bool, Self::Error> {
            if claim.phase == AdminMutationPhase::Committed && self.fail.load(Ordering::SeqCst) {
                return Ok(false);
            }
            self.inner.compare_and_swap(key, expected_revision, claim).await
        }
    }

    impl AdminMutationStore for BarrierMutations {
        type Error = std::convert::Infallible;

        async fn create(
            &self,
            key: &AdminMutationKey,
            claim: &AdminMutationClaim,
        ) -> Result<AdminMutationCreate, Self::Error> {
            self.barrier.wait().await;
            self.inner.create(key, claim).await
        }

        async fn load(&self, key: &AdminMutationKey) -> Result<Option<AdminMutationRecord>, Self::Error> {
            self.inner.load(key).await
        }

        async fn compare_and_swap(
            &self,
            key: &AdminMutationKey,
            expected_revision: u64,
            claim: &AdminMutationClaim,
        ) -> Result<bool, Self::Error> {
            self.inner.compare_and_swap(key, expected_revision, claim).await
        }
    }

    fn release_state(command: &PublishRelease) -> ConnectorRelease {
        let state = crate::catalog::ReleaseState::default();
        let event = match PublishRelease::decide(&state, command).expect("decide") {
            trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
            _ => panic!("unexpected act"),
        };
        let state = state.evolve(&event).expect("evolve");
        state.present().cloned().expect("present")
    }

    fn app_state(command: &ReserveApp) -> ProviderApp {
        let state = ProviderAppState::default();
        let event = match ReserveApp::decide(&state, command).expect("decide") {
            trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
            _ => panic!("unexpected act"),
        };
        let state = state.evolve(&event).expect("evolve");
        state.present().cloned().expect("present")
    }

    impl AdminStore for MemoryStore {
        type Error = std::convert::Infallible;

        async fn publish_release(&self, command_id: CommandId, command: PublishRelease) -> Result<u64, Self::Error> {
            self.command_count.fetch_add(1, Ordering::SeqCst);
            let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
            let id = command
                .0
                .release_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let release = release_state(&command);
            self.releases.lock().expect("lock").insert(id.clone(), (release, 1));
            self.release_commands
                .lock()
                .expect("lock")
                .insert((format!("{parent:?}"), id, command_id.to_string()), 1);
            Ok(1)
        }

        async fn deprecate_release(
            &self,
            command_id: CommandId,
            command: DeprecateRelease,
            _expected_revision: u64,
        ) -> Result<u64, Self::Error> {
            self.command_count.fetch_add(1, Ordering::SeqCst);
            let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
            let id = command
                .0
                .release_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let mut releases = self.releases.lock().expect("lock");
            let (release, revision) = releases.get_mut(&id).expect("release");
            release.standing = catalog_v1::ConnectorReleaseStanding::Deprecated.into();
            release.deprecation = command.0.notice;
            *revision += 1;
            self.release_commands
                .lock()
                .expect("lock")
                .insert((format!("{parent:?}"), id, command_id.to_string()), *revision);
            Ok(*revision)
        }

        async fn block_release(
            &self,
            command_id: CommandId,
            command: BlockRelease,
            _expected_revision: u64,
        ) -> Result<u64, Self::Error> {
            self.command_count.fetch_add(1, Ordering::SeqCst);
            let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
            let id = command
                .0
                .release_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let mut releases = self.releases.lock().expect("lock");
            let (release, revision) = releases.get_mut(&id).expect("release");
            release.standing = catalog_v1::ConnectorReleaseStanding::Blocked.into();
            release.block_reason = Some(command.0.reason);
            *revision += 1;
            self.release_commands
                .lock()
                .expect("lock")
                .insert((format!("{parent:?}"), id, command_id.to_string()), *revision);
            Ok(*revision)
        }

        async fn recover_release_command(
            &self,
            parent: &types::ConnectorReleaseParent,
            release_id: &str,
            command_id: CommandId,
        ) -> Result<Option<u64>, Self::Error> {
            Ok(self
                .release_commands
                .lock()
                .expect("lock")
                .get(&(format!("{parent:?}"), release_id.to_owned(), command_id.to_string()))
                .copied())
        }

        async fn load_release(
            &self,
            _parent: &types::ConnectorReleaseParent,
            release_id: &str,
        ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
            Ok(self.releases.lock().expect("lock").get(release_id).cloned())
        }

        async fn list_releases(
            &self,
            parent: &types::ConnectorReleaseParent,
            _page_size: u32,
            _page_token: Option<&str>,
        ) -> Result<(Vec<resources_v1::ConnectorReleaseResource>, Option<String>), Self::Error> {
            let connector_id = parent
                .connector_id
                .as_option()
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            let mut releases: Vec<_> = self
                .releases
                .lock()
                .expect("lock")
                .values()
                .filter(|(release, _)| {
                    release
                        .resource_parent
                        .as_option()
                        .and_then(|parent| parent.connector_id.as_option())
                        .map(|id| id.value.as_str())
                        == Some(connector_id)
                })
                .map(|(release, revision)| release_resource(release, *revision))
                .collect();
            releases.sort_by(|a, b| {
                let a = a
                    .resource
                    .as_option()
                    .and_then(|r| r.release_id.as_option())
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                let b = b
                    .resource
                    .as_option()
                    .and_then(|r| r.release_id.as_option())
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                a.cmp(b)
            });
            Ok((releases, None))
        }

        async fn reserve_app(&self, command_id: CommandId, command: ReserveApp) -> Result<u64, Self::Error> {
            self.command_count.fetch_add(1, Ordering::SeqCst);
            let app = app_state(&command);
            let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
            let id = command
                .0
                .provider_app_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            self.apps
                .lock()
                .expect("lock")
                .insert((format!("{parent:?}"), id), (app, 1));
            self.app_commands.lock().expect("lock").insert(
                (
                    format!("{parent:?}"),
                    command
                        .0
                        .provider_app_id
                        .as_option()
                        .map(|id| id.value.clone())
                        .unwrap_or_default(),
                    command_id.to_string(),
                ),
                1,
            );
            Ok(1)
        }

        async fn update_app(
            &self,
            command_id: CommandId,
            command: UpdateApp,
            _expected_revision: u64,
        ) -> Result<u64, Self::Error> {
            self.command_count.fetch_add(1, Ordering::SeqCst);
            let (parent, id) = match &command {
                UpdateApp::Activate(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::FailRegistration(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::RecordDiscovery(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::Disable(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::Enable(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::Degrade(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::Recover(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::RotateCredential(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::Revoke(command) => (&command.resource_parent, &command.provider_app_id),
                UpdateApp::RecordCleanup(command) => (&command.resource_parent, &command.provider_app_id),
            };
            let parent = parent.as_option().cloned().unwrap_or_default();
            let id = id.as_option().map(|id| id.value.clone()).unwrap_or_default();
            let key = (format!("{parent:?}"), id);
            let mut apps = self.apps.lock().expect("lock");
            let (app, revision) = apps.get_mut(&key).expect("app");
            let state = ProviderAppState(trogonai_proto::connections::provider_apps::state::v1alpha1::State {
                state: Some(
                    trogonai_proto::connections::provider_apps::state::v1alpha1::state::State::Present(Box::new(
                        app.clone(),
                    )),
                ),
            });
            let event = match UpdateApp::decide(&state, &command).expect("decide") {
                trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
                _ => panic!("unexpected act"),
            };
            let state = state.evolve(&event).expect("evolve");
            *app = state.present().cloned().expect("present");
            *revision += 1;
            let parent_key = format!("{parent:?}");
            let app_id = app
                .provider_app_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            self.app_commands
                .lock()
                .expect("lock")
                .insert((parent_key, app_id, command_id.to_string()), *revision);
            Ok(*revision)
        }

        async fn recover_app_command(
            &self,
            parent: &types::ProviderAppParent,
            app_id: &str,
            command_id: CommandId,
        ) -> Result<Option<u64>, Self::Error> {
            Ok(self
                .app_commands
                .lock()
                .expect("lock")
                .get(&(format!("{parent:?}"), app_id.to_owned(), command_id.to_string()))
                .copied())
        }

        async fn load_app(
            &self,
            parent: &types::ProviderAppParent,
            app_id: &str,
        ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
            Ok(self
                .apps
                .lock()
                .expect("lock")
                .get(&(format!("{parent:?}"), app_id.to_owned()))
                .cloned())
        }

        async fn list_apps(
            &self,
            parent: &types::ProviderAppParent,
            _page_size: u32,
            _page_token: Option<&str>,
        ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
            let key = format!("{parent:?}");
            let mut apps: Vec<_> = self
                .apps
                .lock()
                .expect("lock")
                .iter()
                .filter(|((parent, _), _)| parent == &key)
                .map(|(_, (app, revision))| resources_v1::ProviderAppResource {
                    resource: resources_v1::ProviderAppResourceName {
                        resource_parent: app.resource_parent.clone(),
                        provider_app_id: app.provider_app_id.clone(),
                    }
                    .into(),
                    state: app.clone().into(),
                    stream_revision: *revision,
                })
                .collect();
            apps.sort_by(|a, b| {
                let a = a
                    .resource
                    .as_option()
                    .and_then(|r| r.provider_app_id.as_option())
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                let b = b
                    .resource
                    .as_option()
                    .and_then(|r| r.provider_app_id.as_option())
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                a.cmp(b)
            });
            Ok((apps, None))
        }
    }

    fn context() -> AdminContext {
        AdminContext {
            namespace: AdminNamespace::Platform,
            principal: "operator".to_owned(),
        }
    }

    fn mutation(request_id: &str) -> control_v1::ControlMutation {
        control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            issued_at: Timestamp {
                seconds: 1_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: None,
        }
    }

    fn definition() -> catalog_v1::ConnectorDefinition {
        catalog_v1::ConnectorDefinition {
            authentication_methods: vec![catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into()],
            credential_roles: vec![catalog_v1::CredentialRoleDefinition {
                role: types::CredentialRoleName {
                    value: "access".to_owned(),
                }
                .into(),
                kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
                authentication_method: catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
            }],
            egress_hosts: vec![trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost {
                host: "api.example.invalid".to_owned(),
                port: 443,
            }],
            ..Default::default()
        }
    }

    fn publish_request(request_id: &str) -> admin_v1::PublishConnectorReleaseRequest {
        let definition = definition();
        let bytes = definition.encode_to_vec();
        let parent = types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        };
        admin_v1::PublishConnectorReleaseRequest {
            publication: resources_v1::CreateConnectorReleaseRequest {
                parent: parent.clone().into(),
                command: catalog_v1::PublishConnectorRelease {
                    release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
                    definition: definition.into(),
                    definition_digest: types::Digest {
                        algorithm: "sha256".to_owned(),
                        value: Sha256::digest(&bytes).to_vec(),
                    }
                    .into(),
                    definition_bytes: bytes,
                    resource_parent: parent.into(),
                }
                .into(),
            }
            .into(),
            mutation: mutation(request_id).into(),
        }
    }

    fn admin() -> ProviderAdministration<MemoryStore, AllowAll, InMemoryAdminMutations> {
        ProviderAdministration::new(
            MemoryStore::default(),
            AllowAll,
            InMemoryAdminMutations::new(),
            PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
        )
        .with_clock(FixedClock)
    }

    #[tokio::test]
    async fn deprecate_and_block_share_the_standing_rpc_mutation_identity() {
        use admin_v1::change_connector_release_standing_request::Change;

        let admin = admin();
        let context = context();
        let published = admin
            .publish_connector_release(&context, publish_request("00000000-0000-4000-8000-000000000001"))
            .await
            .expect("published");
        let published = published.committed.as_option().expect("commit");
        let mut mutation = mutation("00000000-0000-4000-8000-000000000002");
        mutation.expected_revision = Some(published.stream_revision);
        let request = admin_v1::ChangeConnectorReleaseStandingRequest {
            resource: published.resource.clone(),
            mutation: mutation.into(),
            change: Some(Change::Deprecate(Box::new(catalog_v1::DeprecationNotice {
                reason: catalog_v1::ConnectorReleaseDeprecationReason::ProviderApiSunset.into(),
                ..Default::default()
            }))),
        };
        let response = admin
            .change_connector_release_standing(&context, request.clone())
            .await
            .expect("deprecate");
        assert_eq!(
            admin
                .change_connector_release_standing(&context, request.clone())
                .await
                .expect("replay"),
            response
        );
        let changed = admin_v1::ChangeConnectorReleaseStandingRequest {
            change: Some(Change::Block(catalog_v1::ConnectorReleaseBlockReason::Defect.into())),
            ..request
        };
        assert_eq!(
            admin.change_connector_release_standing(&context, changed).await,
            Err(AdminError::IdempotencyConflict)
        );
        assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn publishes_reads_and_lists_releases() {
        let admin = admin();
        let response = admin
            .publish_connector_release(&context(), publish_request("00000000-0000-4000-8000-000000000001"))
            .await
            .expect("publish");
        assert_eq!(response.committed.as_option().map(|c| c.stream_revision), Some(1));

        let resource = resources_v1::ConnectorReleaseResourceName {
            resource_parent: types::ConnectorReleaseParent {
                connector_id: types::ConnectorId {
                    value: "linear".to_owned(),
                }
                .into(),
            }
            .into(),
            release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        };
        let fetched = admin
            .get_connector_release(
                &context(),
                resources_v1::GetConnectorReleaseRequest {
                    resource: resource.into(),
                },
            )
            .await
            .expect("get");
        assert_eq!(
            fetched
                .resource
                .as_option()
                .and_then(|r| r.state.as_option())
                .map(|state| state.standing.to_i32()),
            Some(catalog_v1::ConnectorReleaseStanding::Published as i32)
        );

        let listed = admin
            .list_connector_releases(
                &context(),
                resources_v1::ListConnectorReleasesRequest {
                    parent: types::ConnectorReleaseParent {
                        connector_id: types::ConnectorId {
                            value: "linear".to_owned(),
                        }
                        .into(),
                    }
                    .into(),
                    page: Default::default(),
                },
            )
            .await
            .expect("list");
        assert_eq!(listed.resources.len(), 1);
    }

    #[tokio::test]
    async fn duplicate_publish_recovers_the_same_response() {
        let admin = admin();
        let request = publish_request("00000000-0000-4000-8000-000000000002");
        let first = admin
            .publish_connector_release(&context(), request.clone())
            .await
            .expect("first");
        let second = admin
            .publish_connector_release(&context(), request)
            .await
            .expect("second");
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn changed_intent_under_the_same_request_id_conflicts() {
        let admin = admin();
        let request = publish_request("00000000-0000-4000-8000-000000000003");
        admin
            .publish_connector_release(&context(), request.clone())
            .await
            .expect("first");
        let mut changed = request;
        changed
            .publication
            .as_option_mut()
            .expect("publication")
            .command
            .as_option_mut()
            .expect("command")
            .definition_bytes = b"changed".to_vec();
        let error = admin
            .publish_connector_release(&context(), changed)
            .await
            .expect_err("conflict");
        assert_eq!(error, AdminError::IdempotencyConflict);
    }

    #[tokio::test]
    async fn concurrent_distinct_intents_execute_one_command() {
        let requests = BarrierMutations {
            inner: InMemoryAdminMutations::new(),
            barrier: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
        };
        let admin = ProviderAdministration::new(
            MemoryStore::default(),
            AllowAll,
            requests,
            PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
        )
        .with_clock(FixedClock);
        let first = publish_request("00000000-0000-4000-8000-000000000004");
        let mut second = publish_request("00000000-0000-4000-8000-000000000004");
        second
            .publication
            .as_option_mut()
            .expect("publication")
            .command
            .as_option_mut()
            .expect("command")
            .release_id = types::ConnectorReleaseId { value: "v2".to_owned() }.into();

        let context = context();
        let (first, second) = tokio::join!(
            admin.publish_connector_release(&context, first),
            admin.publish_connector_release(&context, second)
        );

        assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
        assert_eq!(
            usize::from(first == Err(AdminError::IdempotencyConflict))
                + usize::from(second == Err(AdminError::IdempotencyConflict)),
            1
        );
        assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn lost_receipt_recovers_the_persisted_command_without_redispatch() {
        let requests = FailCompletionMutations {
            inner: InMemoryAdminMutations::new(),
            fail: std::sync::Arc::new(AtomicBool::new(true)),
        };
        let admin = ProviderAdministration::new(
            MemoryStore::default(),
            AllowAll,
            requests.clone(),
            PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
        )
        .with_clock(FixedClock);
        let request = publish_request("00000000-0000-4000-8000-000000000005");

        let error = admin
            .publish_connector_release(&context(), request.clone())
            .await
            .expect_err("lost receipt");
        assert!(matches!(error, AdminError::Unavailable(_)));
        assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 1);

        requests.fail.store(false, Ordering::SeqCst);
        let recovered = admin
            .publish_connector_release(&context(), request)
            .await
            .expect("recover persisted command");
        assert_eq!(recovered.committed.as_option().map(|c| c.stream_revision), Some(1));
        assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stale_claim_without_a_persisted_command_is_uncertain_and_not_redispatched() {
        let request = publish_request("00000000-0000-4000-8000-000000000006");
        let context = context();
        let publication = request.publication.as_option().expect("publication");
        let parent = publication.parent.as_option().expect("parent");
        let command = publication.command.as_option().expect("command");
        let parent_key = release_parent_key(parent);
        let target = AdminMutationTarget {
            kind: AdminMutationTargetKind::Release,
            parent: parent_key.clone(),
            resource_id: command
                .release_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
        };
        let key = AdminMutationKey {
            owner: namespace_key(&context),
            principal: context.principal.clone(),
            method: "PublishRelease".to_owned(),
            parent: parent_key.clone(),
            request_id: "00000000-0000-4000-8000-000000000006".to_owned(),
        };
        let requests = InMemoryAdminMutations::new();
        requests
            .create(
                &key,
                &AdminMutationClaim {
                    method: format!("{:?}", AdminAction::PublishRelease),
                    parent: parent_key,
                    target,
                    intent_digest: intent_digest(&request).expect("digest"),
                    command_id: scoped_command_id(
                        &key,
                        CommandId::from_str(&key.request_id).expect("request command ID"),
                    )
                    .to_string(),
                    phase: AdminMutationPhase::Claimed,
                    response: None,
                },
            )
            .await
            .expect("seed claim");
        let admin = ProviderAdministration::new(
            MemoryStore::default(),
            AllowAll,
            requests.clone(),
            PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
        )
        .with_clock(FixedClock);

        let error = admin
            .publish_connector_release(&context, request)
            .await
            .expect_err("uncertain");
        assert_eq!(error, AdminError::OutcomeUnknown);
        assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 0);
        let record = requests.load(&key).await.expect("load").expect("claim");
        assert_eq!(record.claim.phase, AdminMutationPhase::OutcomeUnknown);
    }
}
