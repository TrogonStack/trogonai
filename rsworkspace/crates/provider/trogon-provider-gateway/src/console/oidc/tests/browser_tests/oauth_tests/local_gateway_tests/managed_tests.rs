//! A single local provider connection, carried by one history. Each route gets
//! a separate, narrowly scoped grant and proof key.
#[cfg(test)]
use buffa::Message as _;
#[cfg(test)]
use sha2::Digest as _;
use std::sync::Arc;

use super::super::managed_broker::GrantPins;
use super::{
    Endpoint, GatewayIdentity, ManagedRoute, NativeBrokerFixture, Operation, Ready, Recovery, RequestError,
    claim_tests::Claim, inference::Inference, now, recovery_tests::Attempt, setup,
};
use async_nats::jetstream;
use buffa_types::google::protobuf::Timestamp;
use tokio::sync::Mutex;
use trogon_connector_control::{
    admin::{AdminContext, AdminNamespace},
    connection_control::{
        ConnectionAction, ConnectionAuthority, ConnectionAuthorizer, ConnectionControl, ConnectionControlError,
    },
    connection_grants::ConnectionGrantReader,
    runtime::{ConnectorRuntime, KvAdminRequests},
};
use trogon_decider_nats::ensure_bucket;
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_model_access::provider_connection::{
    session_rpc::native_responses_model, validation::session::responses_invocation_id,
};
use trogon_provider_gateway::llm::telemetry::Stage;
use trogon_secrets_client::TenantAccount;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionResourceName, ProjectResourceParent, connection_owner::Owner,
};
use trogonai_connections_proto::{
    connections::{state::v1alpha1::Connection, v1alpha1::ConnectionLifecycle},
    control::v1alpha1 as rpc,
    grants::v1alpha1 as grants,
};
use trogonai_credential_broker_proto::v1alpha1::ReplaceRejectedAccess;
use uuid::Uuid;

mod constants;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    ChatGpt,
    OpenRouter,
}

impl Provider {
    fn lifetime(self) -> i64 {
        match self {
            Self::ChatGpt => 8 * 3600,
            Self::OpenRouter => 3600,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Boot {
    pub suffix: Uuid,
    pub resume: bool,
}

struct Startup<'a> {
    js: jetstream::Context,
    tenant: &'a TenantAccount,
    person: SubjectPrincipal,
    connection_id: &'a str,
    broker: &'a NativeBrokerFixture,
    provider: Provider,
    simulated: bool,
    identity: Arc<dyn GatewayIdentity>,
}

struct IsolatedTestIdentity(SubjectPrincipal);

#[async_trait::async_trait]
impl GatewayIdentity for IsolatedTestIdentity {
    fn app_id(&self) -> &str {
        "app"
    }
    fn spiffe_id(&self) -> &str {
        "spiffe://example.test/gateway/one"
    }
    async fn verify(&self, owner: &SubjectPrincipal) -> Result<(), ()> {
        (self.0.id() == owner.id()).then_some(()).ok_or(())
    }
}

struct ProjectOwner {
    context: AdminContext,
    project: ProjectResourceParent,
}

impl ConnectionAuthorizer for ProjectOwner {
    fn authorize_project(
        &self,
        context: &AdminContext,
        _: ConnectionAction,
        parent: &ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        (context == &self.context && parent == &self.project)
            .then_some(())
            .ok_or(ConnectionControlError::PermissionDenied)
    }

    fn authorize_owner(
        &self,
        context: &AdminContext,
        _: ConnectionAction,
        authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError> {
        match &authority.owner.owner {
            Some(Owner::Person(owner))
                if context == &self.context
                    && authority.resource_parent == self.project
                    && owner.principal_id.value == context.principal =>
            {
                Ok(())
            }
            _ => Err(ConnectionControlError::PermissionDenied),
        }
    }
}

struct Control {
    context: AdminContext,
    resource: ConnectionResourceName,
    service: ConnectionControl<ConnectorRuntime, ProjectOwner, KvAdminRequests>,
}

fn project() -> ProjectResourceParent {
    let mut parent = ProjectResourceParent::default();
    parent.project_id.get_or_insert_default().value = "project".into();
    parent
}

impl Control {
    async fn open(
        js: &jetstream::Context,
        tenant: &TenantAccount,
        person: &SubjectPrincipal,
        id: &str,
        runtime: &ConnectorRuntime,
    ) -> Result<Self, ()> {
        if person.kind() != PrincipalKind::Person || id.is_empty() {
            return Err(());
        }
        let requests = ensure_bucket(
            js,
            jetstream::kv::Config {
                bucket: "ADMIN_REQUESTS".into(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        let mut resource = ConnectionResourceName {
            resource_parent: project().into(),
            ..Default::default()
        };
        resource.connection_id.get_or_insert_default().value = id.into();
        let context = AdminContext {
            namespace: AdminNamespace::Tenant(tenant.to_string()),
            principal: person.principal_id().as_str().into(),
        };
        let authorizer = ProjectOwner {
            context: context.clone(),
            project: project(),
        };
        Ok(Self {
            context,
            resource,
            service: ConnectionControl::new(runtime.clone(), authorizer, KvAdminRequests::new(requests)),
        })
    }

    async fn status(&self) -> Result<rpc::ConnectionStatus, ()> {
        let request = rpc::GetConnectionStatusRequest {
            resource: self.resource.clone().into(),
        };
        let status = Box::pin(self.service.get_connection_status(&self.context, request))
            .await
            .map_err(|_| ())?
            .status
            .into_option()
            .ok_or(())?;
        if status.resource.as_option() != Some(&self.resource) {
            return Err(());
        }
        Ok(status)
    }

    async fn active(&self) -> Result<bool, ()> {
        let status = self.status().await?;
        Ok(status.lifecycle.as_known() == Some(ConnectionLifecycle::Active)
            && status.authorization_generation == Some(1))
    }

    async fn disconnect(&self) -> Result<(), ()> {
        let status = self.status().await?;
        if status.lifecycle.as_known() == Some(ConnectionLifecycle::Revoked) {
            return Ok(());
        }
        let request = rpc::DisconnectRequest {
            resource: status.resource,
            mutation: rpc::ControlMutation {
                request_id: rpc::ControlRequestId {
                    value: Uuid::new_v4().to_string(),
                }
                .into(),
                issued_at: Timestamp {
                    seconds: now()?,
                    ..Default::default()
                }
                .into(),
                expected_revision: Some(status.stream_revision),
            }
            .into(),
        };
        Box::pin(self.service.disconnect(&self.context, request))
            .await
            .map_err(|_| ())?;
        let after = self.status().await?;
        (after.lifecycle.as_known() == Some(ConnectionLifecycle::Revoked)
            && after.stream_revision > status.stream_revision)
            .then_some(())
            .ok_or(())
    }
}

struct Routes {
    read: Ready,
    inference: Option<Inference>,
}

pub(crate) struct Managed {
    routes: Mutex<Routes>,
    control: Control,
    issuer: Issuer,
}

impl Managed {
    #[cfg(test)]
    pub(crate) fn queue_model_status(&self, status: u16) {
        self.routes
            .try_lock()
            .unwrap()
            .read
            .relay
            .model_statuses
            .lock()
            .unwrap()
            .push_back(status);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start(
        js: jetstream::Context,
        restore: async_nats::Client,
        tenant: &TenantAccount,
        person: SubjectPrincipal,
        connection_id: &str,
        broker: &NativeBrokerFixture,
        provider: Provider,
        simulated: bool,
    ) -> Result<Self, ()> {
        // Only a simulated upstream may use the isolated test identity.
        if !simulated {
            return Err(());
        }
        let journal = Box::pin(super::relay::Journal::durable(&js, jetstream::new(restore), false)).await?;
        Box::pin(Self::launch(
            Startup {
                js,
                tenant,
                identity: Arc::new(IsolatedTestIdentity(person.clone())),
                person,
                connection_id,
                broker,
                provider,
                simulated,
            },
            journal,
            None,
            now()? + provider.lifetime(),
        ))
        .await
    }

    #[allow(dead_code, clippy::too_many_arguments)] // Only the local Console example runs Compose.
    pub(crate) async fn durable(
        js: jetstream::Context,
        tenant: &TenantAccount,
        person: SubjectPrincipal,
        connection_id: &str,
        broker: &NativeBrokerFixture,
        provider: Provider,
        simulated: bool,
        suffix: &str,
        resume: bool,
        until: i64,
        restore: async_nats::Client,
        identity: Arc<dyn GatewayIdentity>,
    ) -> Result<Self, ()> {
        let current = now()?;
        let id = Uuid::parse_str(suffix).map_err(|_| ())?;
        if id.to_string() != suffix
            || id.is_nil()
            || until <= current
            || until > current + provider.lifetime()
            || connection_id.is_empty()
            || !connection_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(());
        }
        let journal = Box::pin(super::relay::Journal::durable(&js, jetstream::new(restore), resume)).await?;
        crate::test_gateway_history::provision(&js, resume).await?;
        Box::pin(Self::launch(
            Startup {
                js,
                tenant,
                person,
                connection_id,
                broker,
                provider,
                simulated,
                identity,
            },
            journal,
            Some(Boot { suffix: id, resume }),
            until,
        ))
        .await
    }

    async fn launch(
        input: Startup<'_>,
        journal: Arc<super::relay::Journal>,
        boot: Option<Boot>,
        until: i64,
    ) -> Result<Self, ()> {
        let Startup {
            js,
            tenant,
            person,
            connection_id,
            broker,
            provider,
            simulated,
            identity,
        } = input;
        if person.kind() != PrincipalKind::Person || identity.app_id().is_empty() || identity.spiffe_id().is_empty() {
            return Err(());
        }
        let operation = |endpoint| Operation::Managed {
            endpoint,
            simulated,
            journal: journal.clone(),
            route: ManagedRoute {
                boot,
                until,
                identity: identity.clone(),
            },
        };
        let endpoint = match provider {
            Provider::ChatGpt => Endpoint::Models,
            Provider::OpenRouter => Endpoint::Key,
        };
        let read = Box::pin(setup(
            &js,
            tenant,
            person.clone(),
            connection_id,
            broker,
            operation(endpoint),
        ))
        .await?;
        let inference = if provider == Provider::ChatGpt {
            let ready = Box::pin(setup(
                &js,
                tenant,
                person.clone(),
                connection_id,
                broker,
                operation(Endpoint::Responses),
            ))
            .await?;
            Some(Inference::new(
                ready,
                tenant.clone(),
                person.clone(),
                super::grants(&js).await?,
                until,
            ))
        } else {
            None
        };
        let control = Control::open(&js, tenant, &person, connection_id, &read.connections).await?;
        let suffix = boot.map(|b| b.suffix.to_string());
        let pins = broker.grant_pins(suffix.as_deref())?;
        pins.clear()?;
        let issuer = Issuer {
            js: js.clone(),
            reader: super::grants(&js).await?,
            pins,
            until,
            boot: boot.map(|b| b.suffix),
        };
        let managed = Self {
            routes: Mutex::new(Routes { read, inference }),
            control,
            issuer,
        };
        if !managed.active().await? {
            return Err(());
        }
        Ok(managed)
    }

    pub(crate) async fn active(&self) -> Result<bool, ()> {
        Ok(now()? < self.issuer.until && self.control.active().await?)
    }

    pub(crate) async fn revision(&self) -> Result<u64, ()> {
        let status = self.control.status().await?;
        if status.lifecycle.as_known() != Some(ConnectionLifecycle::Active)
            || status.authorization_generation != Some(1)
            || status.stream_revision == 0
        {
            return Err(());
        }
        Ok(status.stream_revision)
    }

    pub(crate) async fn disconnect(&self) -> Result<(), ()> {
        let mut routes = self.routes.lock().await;
        self.control.disconnect().await?;
        self.issuer.pins.clear()?;
        if let Some(claim) = routes.read.issuance.as_ref().and_then(|i| i.access.claim.as_ref()) {
            Box::pin(claim.release()).await?;
        }
        if let Some(inference) = &mut routes.inference {
            inference.stop();
        }
        Ok(())
    }

    async fn read(&self, endpoint: Endpoint) -> Result<reqwest::Response, RequestError> {
        let mut routes = self.routes.lock().await;
        if routes.read.endpoint != endpoint {
            return Err(RequestError::Unavailable);
        }
        Stage::Connection
            .start()
            .check(async { self.active().await?.then_some(()).ok_or(()) })
            .await?;
        Stage::Grant
            .start()
            .check(Box::pin(
                self.issuer.authorize(&mut routes.read, &self.control.resource),
            ))
            .await?;
        let invocation = Uuid::new_v4();
        if endpoint == Endpoint::Key {
            return Box::pin(routes.read.read(endpoint, invocation)).await;
        }
        let dispatch = routes.read.observe(invocation, true)?;
        let result = dispatch.check(Box::pin(routes.read.read(endpoint, invocation))).await;
        match routes.read.finish(invocation, result).await? {
            Attempt::Response(reply) => Ok(reply),
            Attempt::Unauthorized(access) => self.recover(&mut routes.read, access).await,
        }
    }

    // Reauthorize and sign a single safe GET. A rejected POST can only
    // trigger this check, never a second inference or a replay of its body.
    async fn recover(
        &self,
        route: &mut Ready,
        access: ReplaceRejectedAccess,
    ) -> Result<reqwest::Response, RequestError> {
        let result = Box::pin(self.replacement_read(route, access)).await;
        let outcome = match result {
            Ok(Attempt::Response(reply)) if reply.status() == reqwest::StatusCode::OK => return Ok(reply),
            Ok(Attempt::Unauthorized(_)) => Recovery::Rejected,
            Err(RequestError::ReconnectRequired) => Recovery::Reconnect,
            _ => Recovery::Unavailable,
        };
        Err(RequestError::UpstreamUnauthorized(outcome))
    }

    async fn replacement_read(
        &self,
        route: &mut Ready,
        access: ReplaceRejectedAccess,
    ) -> Result<Attempt, RequestError> {
        if route.endpoint != Endpoint::Models || !self.active().await? {
            return Err(RequestError::Unavailable);
        }
        Stage::Grant
            .start()
            .check(Box::pin(self.issuer.authorize(route, &self.control.resource)))
            .await?;
        let invocation = Uuid::new_v4();
        let dispatch = route.observe(invocation, false)?;
        self.issuer.pins.reserve_read(
            &route.grant.grant_id.value,
            super::InvocationId {
                value: invocation.to_string(),
            },
            access,
        )?;
        let result = dispatch.check(Box::pin(route.read(Endpoint::Models, invocation))).await;
        route.finish(invocation, result).await
    }

    pub(crate) async fn models(&self) -> Result<reqwest::Response, RequestError> {
        self.read(Endpoint::Models).await
    }

    pub(crate) async fn verify_key(&self) -> Result<reqwest::Response, ()> {
        self.read(Endpoint::Key).await.map_err(|_| ())
    }

    pub(crate) async fn responses(&self, model: &str, prompt: &str) -> Result<reqwest::Response, RequestError> {
        if prompt.trim().is_empty() || prompt.chars().count() > 2000 {
            return Err(RequestError::Unavailable);
        }
        let body = trogon_provider_gateway::llm::test_prompt_body(model, prompt);
        self.native_responses(model, body, Uuid::new_v4()).await
    }

    pub(crate) async fn native_responses(
        &self,
        model: &str,
        body: bytes::Bytes,
        key: Uuid,
    ) -> Result<reqwest::Response, RequestError> {
        if key.is_nil() || native_responses_model(&body).as_deref() != Some(model) {
            return Err(RequestError::Unavailable);
        }
        let mut routes = self.routes.lock().await;
        let inference = routes.inference.as_mut().ok_or(())?;
        let revision = Stage::Connection.start().check(self.revision()).await?;
        Stage::Grant
            .start()
            .check(Box::pin(
                self.issuer.authorize(&mut inference.route, &self.control.resource),
            ))
            .await?;
        let id = &self.control.resource.connection_id.value;
        let invocation = responses_invocation_id(key);
        trogon_provider_gateway::llm::telemetry::begin_responses(model);
        let dispatch = inference.route.observe(invocation, true)?;
        let result = dispatch
            .check(Box::pin(inference.send(id, revision, model, body, key)))
            .await;
        match inference.route.finish(invocation, result).await? {
            Attempt::Response(reply) => Ok(reply),
            Attempt::Unauthorized(access) => {
                self.recover(&mut routes.read, access).await?;
                Err(RequestError::UpstreamUnauthorized(Recovery::Recovered))
            }
        }
    }
}

struct Issuer {
    js: jetstream::Context,
    reader: ConnectionGrantReader,
    pins: GrantPins,
    until: i64,
    boot: Option<Uuid>,
}

#[derive(Debug, PartialEq, Eq)]
enum Access {
    Reuse,
    Issue { deadline: i64 },
    Renew { deadline: i64, revision: u64 },
}

fn access(endpoint: Endpoint, existing: Option<(i64, u64)>, current: i64, until: i64) -> Result<Access, ()> {
    if current >= until {
        return Err(());
    }
    let deadline = until.min(current + constants::GRANT_SECONDS);
    let Some((expires, revision)) = existing.filter(|(end, _)| *end > current) else {
        return Ok(Access::Issue { deadline });
    };
    // Leave enough time for the signed GET or a full response stream.
    let window = match endpoint {
        Endpoint::Responses => 60,
        Endpoint::Models | Endpoint::Key => 30,
    };
    if expires - current > window || expires >= deadline {
        return Ok(Access::Reuse);
    }
    Ok(Access::Renew { deadline, revision })
}

#[test]
fn on_demand_access_reuses_only_the_requested_operation_and_respects_deadlines() {
    let grant = Some((400, 17));
    for endpoint in [Endpoint::Key, Endpoint::Models, Endpoint::Responses] {
        assert_eq!(access(endpoint, None, 100, 900), Ok(Access::Issue { deadline: 400 }));
        assert_eq!(access(endpoint, grant, 280, 900), Ok(Access::Reuse));
        assert_eq!(access(endpoint, grant, 399, 400), Ok(Access::Reuse));
        assert_eq!(access(endpoint, grant, 400, 900), Ok(Access::Issue { deadline: 700 }));
        assert_eq!(access(endpoint, grant, 401, 415), Ok(Access::Issue { deadline: 415 }));
        assert!(access(endpoint, grant, 415, 415).is_err());
    }
    assert_eq!(access(Endpoint::Models, grant, 340, 900), Ok(Access::Reuse));
    assert_eq!(
        access(Endpoint::Responses, grant, 340, 900),
        Ok(Access::Renew {
            deadline: 640,
            revision: 17
        })
    );
    assert_eq!(
        access(Endpoint::Key, grant, 370, 450),
        Ok(Access::Renew {
            deadline: 450,
            revision: 17
        })
    );
}

impl Issuer {
    // The caller holds the same lock as disconnect. An expired grant cannot
    // be renewed. A still-authorized connection can request a new identity.
    async fn authorize(&self, route: &mut Ready, resource: &ConnectionResourceName) -> Result<(), ()> {
        let terms = &route.grant.terms;
        if terms.connection_ref.resource_parent != resource.resource_parent
            || terms.connection_ref.connection_id != resource.connection_id
            || terms.authorization_generation != 1
        {
            return Err(());
        }
        let reference = route.reference();
        let existing = if reference.grant_id.is_set() {
            let read = self.reader.load_ref(&reference).await.map_err(|_| ())?;
            let grant = read.present().ok_or(())?;
            if grant != &route.grant || grant.lifecycle.as_known() != Some(grants::ConnectionGrantLifecycle::Activated)
            {
                return Err(());
            }
            Some((grant.terms.expires_at.seconds, read.stream_revision))
        } else {
            None
        };
        let action = access(route.endpoint, existing, now()?, self.until)?;
        let issuance = route.issuance.as_ref().ok_or(())?;
        let id = match action {
            Access::Reuse => return issuance.validate(&route.grant).await,
            Access::Renew { deadline, revision } => {
                let id = reference.grant_id.as_option().cloned().ok_or(())?;
                Box::pin(issuance.renew(id.clone(), deadline, revision)).await?;
                id
            }
            Access::Issue { deadline } => {
                let suffix = if existing.is_none() { self.boot } else { None }.unwrap_or_else(Uuid::new_v4);
                let id = trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantId {
                    value: route.endpoint.grant_id(Some(suffix)),
                };
                Box::pin(issuance.issue(id.clone(), deadline)).await?;
                id
            }
        };
        let read = self
            .reader
            .load(&resource.resource_parent, &id.value)
            .await
            .map_err(|_| ())?;
        let next = read.present().cloned().ok_or(())?;
        issuance.validate(&next).await?;
        self.pins.activate_managed(
            route.endpoint.route().0,
            &next.grant_id.value,
            next.terms.expires_at.seconds,
            Arc::new(super::release::Release {
                js: self.js.clone(),
                reader: self.reader.clone(),
                issuance: issuance.clone(),
                grant: next.clone(),
            }),
        )?;
        route.grant = next;
        Ok(())
    }
}

// Old demos wrote an immutable placeholder release, no permission history
// and generation 2 for their first authorization. Recognize this profile
// only for removal. Never use it to reconstruct or grant access.
fn legacy_shape(current: &Connection) -> bool {
    let release = &current.connector_release_ref;
    current.provider_app_ref.provider_app_id.value == "app"
        && current.authorization.authorization_generation == 2
        && current.authorization.granted_authority.is_unset()
        && current.authorization.attempt_id.value == "consent"
        && release.definition_digest.algorithm == "sha256"
        && release.definition_digest.value == [1; 32]
        && release.release_id.value == "one"
        && matches!(
            release.resource_parent.connector_id.value.as_str(),
            "chatgpt" | "openrouter"
        )
        && current.configuration.configuration.connector_release_ref == current.connector_release_ref
        && current.configuration.configuration.provider_app_ref == current.provider_app_ref
        && matches!(current.authorization.bindings.as_slice(), [binding]
            if binding.role.value == "access" && binding.binding_generation == 1
            && binding.secret_ref.id == super::durable_secret_ref(&current.id.value))
}

/// A connection that grants no access and can only be removed.
pub(crate) struct Removal {
    #[allow(dead_code)] // Only the Console example reads it.
    pub(crate) revision: u64,
    /// Whether an old demo wrote it. Otherwise an earlier disconnect revoked
    /// it but did not finish removing its credential.
    pub(crate) legacy: bool,
}

pub(crate) async fn removal(
    js: &jetstream::Context,
    id: &str,
    person: &SubjectPrincipal,
    provider: Provider,
) -> Result<Option<Removal>, ()> {
    let (current, revision) = owned(js, id, person, provider).await?;
    if legacy_shape(&current) {
        return Ok(Some(Removal { revision, legacy: true }));
    }
    if current.lifecycle.as_known() == Some(ConnectionLifecycle::Revoked) {
        return Ok(Some(Removal {
            revision,
            legacy: false,
        }));
    }
    Ok(None)
}

async fn owned(
    js: &jetstream::Context,
    id: &str,
    person: &SubjectPrincipal,
    provider: Provider,
) -> Result<(Connection, u64), ()> {
    let runtime = super::connections(js).await?;
    let (state, revision) = runtime.load_connection(&project(), id).await.map_err(|_| ())?;
    let current = state.present().ok_or(())?;
    let connector = match provider {
        Provider::ChatGpt => "chatgpt",
        Provider::OpenRouter => "openrouter",
    };
    if current.id.value != id
        || current.resource_parent.as_option() != Some(&project())
        || current.connector_release_ref.resource_parent.connector_id.value != connector
        || !matches!(&current.owner.owner, Some(Owner::Person(owner)) if owner.principal_id.value == person.principal_id().as_str())
    {
        return Err(());
    }
    Ok((current.clone(), revision.ok_or(())?))
}

/// Revokes an owned connection without opening its executor, whether it is
/// still active or can only be removed. Repeating it finishes whatever an
/// earlier attempt left undone.
#[allow(dead_code)]
pub(crate) async fn disconnect_removal(
    js: &jetstream::Context,
    tenant: &TenantAccount,
    person: SubjectPrincipal,
    id: &str,
    provider: Provider,
    identity: Arc<dyn GatewayIdentity>,
) -> Result<(), ()> {
    identity.verify(&person).await?;
    let found = removal(js, id, &person, provider).await?;
    let runtime = super::connections(js).await?;
    Control::open(js, tenant, &person, id, &runtime)
        .await?
        .disconnect()
        .await?;
    let (current, _) = owned(js, id, &person, provider).await?;
    // Old demos never claimed the provider account.
    if !found.is_some_and(|removal| removal.legacy) && current.authorization.account_claim_id.is_set() {
        Box::pin(Claim::open(js, &current).await?.release()).await?;
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires isolated Docker JetStream"]
async fn legacy_history_can_only_be_disconnected_by_its_owner_without_granting_access() {
    trogon_std::tls::install_default_crypto_provider();
    let (_server, _, client) = super::bus().await;
    let js = jetstream::new(client);
    let tenant = TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap();
    let person = SubjectPrincipal::from_tokens("person", "owner").unwrap();
    let other = SubjectPrincipal::from_tokens("person", "other").unwrap();
    let id = Uuid::new_v4().to_string();
    let (mut old, _) =
        trogon_model_access::test_gateway::account(&tenant, "project", super::PersonalProtocol::Responses);
    old.id.get_or_insert_default().value = id.clone();
    let Some(Owner::Person(owner)) = &mut old.owner.get_or_insert_default().owner else {
        panic!()
    };
    owner.principal_id.get_or_insert_default().value = person.principal_id().as_str().into();
    let release = old.connector_release_ref.get_or_insert_default();
    release
        .resource_parent
        .get_or_insert_default()
        .connector_id
        .get_or_insert_default()
        .value = "chatgpt".into();
    release.release_id.get_or_insert_default().value = "one".into();
    let config = old.configuration.get_or_insert_default();
    config.configuration.get_or_insert_default().connector_release_ref = old.connector_release_ref.clone();
    config.configuration_bytes = config.configuration.encode_to_vec();
    config.configuration_digest.get_or_insert_default().value =
        sha2::Sha256::digest(&config.configuration_bytes).to_vec();
    old.authorization.get_or_insert_default().bindings[0]
        .secret_ref
        .get_or_insert_default()
        .id = super::durable_secret_ref(&id);
    crate::test_gateway_history::provision(&js, false).await.unwrap();
    crate::test_gateway_history::persist_connection(&js, &old)
        .await
        .unwrap();
    assert!(removal(&js, &id, &person, Provider::ChatGpt).await.unwrap().is_none());

    // Replay requires activation at generation one. Reconnect to build the legacy removal profile.
    let runtime = super::connections(&js).await.unwrap();
    let (_, revision) = runtime.load_connection(&project(), &id).await.unwrap();
    old.authorization.get_or_insert_default().authorization_generation = 2;
    let reconnect = trogonai_connections_proto::connections::v1alpha1::CompleteReconnect {
        connection_id: old.id,
        resource_parent: old.resource_parent,
        authorization: old.authorization,
        mcp_protected_resource: old.mcp_protected_resource,
    };
    let command = trogon_connector_control::connections::UpdateConnection::try_from(reconnect).unwrap();
    runtime.update_connection(&command, revision.unwrap()).await.unwrap();

    let found = removal(&js, &id, &person, Provider::ChatGpt).await.unwrap();
    assert!(found.is_some_and(|removal| removal.legacy));
    assert!(removal(&js, &id, &person, Provider::OpenRouter).await.is_err());
    let identity = Arc::new(IsolatedTestIdentity(person.clone()));
    assert!(
        Box::pin(disconnect_removal(
            &js,
            &tenant,
            other.clone(),
            &id,
            Provider::ChatGpt,
            Arc::new(IsolatedTestIdentity(other))
        ))
        .await
        .is_err()
    );
    assert!(
        Box::pin(disconnect_removal(
            &js,
            &tenant,
            person.clone(),
            &id,
            Provider::OpenRouter,
            identity.clone()
        ))
        .await
        .is_err()
    );
    for _ in 0..2 {
        Box::pin(disconnect_removal(
            &js,
            &tenant,
            person.clone(),
            &id,
            Provider::ChatGpt,
            identity.clone(),
        ))
        .await
        .unwrap();
    }
    let (history, _) = runtime.load_connection(&project(), &id).await.unwrap();
    assert_eq!(
        history.present().unwrap().lifecycle.as_known(),
        Some(ConnectionLifecycle::Revoked)
    );
    for stream in ["MODEL_PERMISSIONS", "GRANTS", "PROVIDER_CLAIMS"] {
        assert_eq!(js.get_stream(stream).await.unwrap().cached_info().state.messages, 0);
    }
}
