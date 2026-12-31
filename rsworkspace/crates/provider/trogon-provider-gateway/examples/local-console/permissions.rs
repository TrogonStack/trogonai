//! Who may change and use per-agent permissions. A slot name is only a
//! selector during an owner action. The resulting target is an immutable ID.
use super::*;
use permission_store::{Permissions, subject};
#[path = "worker_access.rs"]
mod worker_access;
pub(super) use worker_access::{change, workers};

use std::convert::Infallible;
use storage::Storage;
use trogon_connector_control::{
    admin::{AdminContext, AdminNamespace},
    connection_control::ConnectionAuthority,
    connection_permissions_writer::{
        AuthorityDecision, ConnectionOwnerAdministration, ConnectionOwnerFacts, ConnectionOwnerReader,
        ConnectionPermissionAuthorities, ConnectionPermissionWriter, ConnectionScopeAdministration,
        OwnerAdministrationOperation, PolicySubjectBinding, PolicySubjectBindingAuthority,
    },
};
use trogon_decider_runtime::CommandId;
use trogonai_connection_types_proto::trogonai::{
    connections::types::v1alpha1 as types, policy::egress_permissions::v1alpha1::EgressHost,
};
use trogonai_connections_proto::connections::v1alpha1::ConnectionLifecycle;
use trogonai_identity_proto::trogonai::{
    policy::subjects::v1alpha1::{PolicySubject, policy_subject},
    projects::projects::v1alpha1::ProjectId,
};
use trogonai_policy_proto::connection_permissions::v1alpha1 as v1;

fn project() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".into(),
        }
        .into(),
    }
}

fn authority(host: &Host) -> ConnectionAuthority {
    ConnectionAuthority {
        resource_parent: project(),
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                principal_id: types::PrincipalId {
                    value: host.person.principal_id().as_str().into(),
                }
                .into(),
            }))),
        },
    }
}

fn rule(method: types::HttpMethod, path: &str) -> types::HttpRequestRule {
    types::HttpRequestRule {
        host: EgressHost {
            host: "api.openai.com".into(),
            port: 443,
        }
        .into(),
        methods: vec![method.into()],
        path_prefix: path.into(),
    }
}

fn policy(id: &str, models: bool, responses: bool) -> v1::ConnectionPermissionPolicy {
    let mut rules = Vec::new();
    if models {
        rules.push(rule(types::HttpMethod::Get, "/v1/models"));
    }
    if responses {
        rules.push(rule(types::HttpMethod::Post, "/v1/responses"));
    }
    v1::ConnectionPermissionPolicy {
        permitted: vec![v1::ConnectionPermit {
            target: v1::ConnectionTarget {
                target: Some(v1::connection_target::Target::ConnectionId(Box::new(
                    types::ConnectionId { value: id.into() },
                ))),
            }
            .into(),
            modes: vec![types::ConnectionUseMode::HttpProxy.into()],
            ceiling: v1::ConnectionCeiling {
                connector_id: types::ConnectorId {
                    value: "chatgpt".into(),
                }
                .into(),
                http_requests: types::HttpRequestRestrictions { rules }.into(),
                ..Default::default()
            }
            .into(),
            workload_purposes: vec![],
        }],
    }
}

fn exact_target(current: &v1::ConnectionPermissionPolicy) -> Result<&str, Code> {
    let [permit] = current.permitted.as_slice() else {
        return Err(constants::DENIED);
    };
    match &permit.target.target {
        Some(v1::connection_target::Target::ConnectionId(id)) if !id.value.is_empty() => Ok(&id.value),
        _ => Err(constants::DENIED),
    }
}

// Accept only scopes the service can enforce exactly. Never interpret a
// project wildcard, new mode, extra destination, or empty ceiling as access.
fn admits_route(current: &v1::ConnectionPermissionPolicy, id: &str, models: bool) -> bool {
    current == &policy(id, models, !models) || current == &policy(id, true, true)
}

fn admits(current: &v1::ConnectionPermissionPolicy, id: &str, request: &Operation) -> bool {
    admits_route(current, id, matches!(request, Operation::Models))
}

struct ConnectionFacts {
    owner: ConnectionOwnerFacts,
    lifecycle: ConnectionLifecycle,
}

#[derive(Clone, Copy)]
struct Admin<'a> {
    host: &'a Host,
    storage: &'a Storage,
}

impl Admin<'_> {
    fn actor(&self) -> AdminContext {
        AdminContext {
            namespace: AdminNamespace::Tenant(self.host.tenant.as_str().into()),
            principal: self
                .host
                .sign_in
                .as_ref()
                .map_or(&self.host.person, |s| &s.operator)
                .id()
                .as_str()
                .into(),
        }
    }

    async fn facts(&self, id: &str, active: Option<(usize, &Binding)>) -> Result<Option<ConnectionFacts>, ()> {
        let mut found = None;
        for slot in 0..2 {
            if active.is_some_and(|(index, _)| slot != index) {
                continue;
            }
            let js = self.storage.gateway(slot).await?;
            match js.get_stream("ACCOUNTS").await {
                Ok(stream) => {
                    trogon_decider_nats::require_protected_history(&stream.cached_info().config).map_err(|_| ())?
                }
                Err(error) if trogon_nats::jetstream::is_get_stream_not_found(&error) => continue,
                Err(_) => return Err(()),
            };
            let runtime = local_gateway_tests::connections(&js).await?;
            let (state, _) = runtime.load_connection(&project(), id).await.map_err(|_| ())?;
            let Some(c) = state.present() else { continue };
            let expected = authority(self.host);
            if found.is_some()
                || c.id.value != id
                || c.resource_parent.as_option() != Some(&expected.resource_parent)
                || c.owner.as_option() != Some(&expected.owner)
            {
                return Err(());
            }
            if let Some((_, deployment)) = active
                && (c.lifecycle.as_known() != Some(ConnectionLifecycle::Active)
                    || c.authorization.authorization_generation != 1
                    || c.connector_release_ref.resource_parent.connector_id.value != "chatgpt"
                    || c.provider_app_ref.provider_app_id.value != identity::app_id(deployment))
            {
                return Ok(None);
            }
            found = Some(ConnectionFacts {
                owner: ConnectionOwnerFacts {
                    connection_id: c.id.as_option().cloned().ok_or(())?,
                    authority: expected,
                },
                lifecycle: c.lifecycle.as_known().ok_or(())?,
            });
        }
        Ok(found)
    }
}

#[async_trait::async_trait]
impl PolicySubjectBindingAuthority for Admin<'_> {
    type Error = Infallible;
    async fn authorize_bind(
        &self,
        actor: &AdminContext,
        target: &PolicySubject,
    ) -> Result<PolicySubjectBinding, Self::Error> {
        let allowed = actor == &self.actor()
            && matches!(&target.subject, Some(policy_subject::Subject::AgentId(id))
                if self.storage.identities.registered(&self.host.tenant, &id.value));
        Ok(PolicySubjectBinding {
            subject: target.clone(),
            decision: if allowed {
                AuthorityDecision::Authorized
            } else {
                AuthorityDecision::Denied
            },
        })
    }
}

#[async_trait::async_trait]
impl ConnectionOwnerReader for Admin<'_> {
    type Error = std::io::Error;
    async fn load_owner(&self, id: &types::ConnectionId) -> Result<Option<ConnectionOwnerFacts>, Self::Error> {
        self.facts(&id.value, None)
            .await
            .map(|found| found.map(|facts| facts.owner))
            .map_err(|_| std::io::Error::other("connection history unavailable"))
    }
}

#[async_trait::async_trait]
impl ConnectionOwnerAdministration for Admin<'_> {
    type Error = Infallible;
    async fn authorize_owner(
        &self,
        actor: &AdminContext,
        current: &ConnectionAuthority,
        _: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error> {
        Ok(if actor == &self.actor() && current == &authority(self.host) {
            AuthorityDecision::Authorized
        } else {
            AuthorityDecision::Denied
        })
    }
}

#[async_trait::async_trait]
impl ConnectionScopeAdministration for Admin<'_> {
    type Error = Infallible;
    async fn authorize_scope(
        &self,
        _: &AdminContext,
        _: &ProjectId,
        _: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error> {
        Ok(AuthorityDecision::Denied)
    }
}

fn write_error(error: trogon_connector_control::connection_permissions_writer::ConnectionPermissionWriteError) -> Code {
    match error {
        trogon_connector_control::connection_permissions_writer::ConnectionPermissionWriteError::RevisionConflict
        | trogon_connector_control::connection_permissions_writer::ConnectionPermissionWriteError::AlreadyInitialized => {
            Code::PRECONDITION_FAILED
        }
        _ => constants::DOWN,
    }
}

impl Permissions {
    pub async fn target(&self, caller: &identity::Caller) -> Result<String, Code> {
        let current = self.load(caller.agent()).await?;
        Ok(exact_target(current.policy().ok_or(constants::DENIED)?)?.to_owned())
    }

    pub async fn authorize(
        &self,
        host: &Host,
        caller: &identity::Caller,
        index: usize,
        id: &str,
        deployment: &Binding,
        request: &Operation,
    ) -> Result<(), Code> {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let current = self.load(caller.agent()).await?;
        if !admits(current.policy().ok_or(constants::DENIED)?, id, request) {
            return Err(constants::DENIED);
        }
        if let Operation::Responses { model, .. } = request
            && !storage
                .models
                .admits(caller.agent(), model)
                .await
                .map_err(|_| constants::DOWN)?
        {
            return Err(constants::DENIED);
        }
        (Admin { host, storage })
            .facts(id, Some((index, deployment)))
            .await
            .map_err(|_| constants::DOWN)?
            .ok_or(constants::DENIED)?;
        caller.require_live()?;
        storage
            .audit
            .decision(
                Some(caller),
                request.name(),
                audit::Decision::Permit(id, current.stream_revision),
            )
            .await
    }

    // The caller holds the exclusive policy lock and the selected slot lock.
    pub async fn configure(
        &self,
        host: &Host,
        agent: &str,
        selection: Option<(usize, String, Binding, Access)>,
    ) -> Result<(), Code> {
        self.apply(host, agent, selection, None).await
    }

    async fn apply(
        &self,
        host: &Host,
        agent: &str,
        selection: Option<(usize, String, Binding, Access)>,
        expected: Option<worker_access::Expected<'_>>,
    ) -> Result<(), Code> {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        if !storage.identities.registered(&host.tenant, agent) {
            return Err(constants::BAD);
        }
        storage.identities.verify_gateway().await.map_err(|_| constants::DOWN)?;
        let admin = Admin { host, storage };
        let actor = admin.actor();
        let subject = subject(agent);
        let parent = v1::ConnectionPermissionParent {
            subject: subject.clone().into(),
        };
        let writer = ConnectionPermissionWriter::new(
            self.js.clone(),
            self.events.clone(),
            self.snapshots.clone(),
            constants::PREFIX,
            ConnectionPermissionAuthorities::new(admin, admin, admin, admin),
        )
        .map_err(|_| constants::DOWN)?;
        let current = self.load(agent).await?;
        if let Some(expected) = expected {
            expected.check(admin, &current).await?;
        }
        let mut revision = current.stream_revision;
        let command_id = || CommandId::new(uuid::Uuid::new_v4());
        let next = if let Some((index, id, deployment, access)) = selection {
            admin
                .facts(&id, Some((index, &deployment)))
                .await
                .map_err(|_| constants::DOWN)?
                .ok_or(constants::DENIED)?;
            let ceiling = match &access {
                Access::Models => None,
                Access::Responses(m) | Access::Both(m) => Some(m.clone()),
            };
            Some((
                policy(&id, !matches!(access, Access::Responses(_)), ceiling.is_some()),
                ceiling,
            ))
        } else {
            None
        };
        if let Some((policy, ceiling)) = &next
            && current.policy() == Some(policy)
            && match ceiling {
                Some(model) => storage.models.admits(agent, model).await.map_err(|_| constants::DOWN)?,
                None => true,
            }
        {
            return Ok(());
        }
        // Withdraw before changing the model, so an interrupted reassignment
        // cannot expose the new model on the old connection (or vice versa).
        if current.policy().is_some() {
            revision = Box::pin(writer.clear(
                &actor,
                command_id(),
                revision,
                v1::ClearConnectionPermission {
                    subject: subject.clone().into(),
                    resource_parent: parent.clone().into(),
                },
            ))
            .await
            .map_err(write_error)?;
        }
        let Some((policy, model)) = next else { return Ok(()) };
        if let Some(model) = model {
            storage.models.set(agent, &model).await.map_err(|_| constants::DOWN)?;
        }
        let command = v1::SetConnectionPermission {
            subject: subject.into(),
            resource_parent: parent.into(),
            policy: policy.into(),
        };
        if current.initialized().is_none() {
            Box::pin(writer.delegate_personal_http(&actor, command_id(), command))
                .await
                .map_err(write_error)?;
        } else {
            Box::pin(writer.set(&actor, command_id(), revision, command))
                .await
                .map_err(write_error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_policy_pins_exact_account_target_mode_and_routes() {
        let models = policy("account", true, false);
        assert!(admits(&models, "account", &Operation::Models));
        assert!(!admits(&models, "other", &Operation::Models));
        assert!(!admits(&policy("account", false, true), "account", &Operation::Models));
        let mut broad = models.clone();
        broad.permitted[0].ceiling = Default::default();
        assert!(!admits(&broad, "account", &Operation::Models));
        let mut token = models;
        token.permitted[0]
            .modes
            .push(types::ConnectionUseMode::TokenIssuance.into());
        assert!(!admits(&token, "account", &Operation::Models));
    }
}
