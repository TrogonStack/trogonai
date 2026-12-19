//! A managed model account pinned to one approved workload grant.
//! Only the issuer can renew it. Each signed request retains its original deadline.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use trogon_connector_control::connection_grants::workload::valid_model_grant_terms;
use trogon_connector_relay::RelayConfirmationKey;
use trogonai_proto::connections::grants::v1alpha1::{
    ConnectionGrantLifecycle, ConnectionGrantTerms, connection_grant_terms::Holder,
};
use zeroize::Zeroizing;

use super::*;
use crate::provider_connection::settings_rpc::Caller;

#[cfg(test)]
mod tests;

/// Read only from operator policy. A client cannot choose a grant or upstream.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewaySelection {
    #[serde(default = "messages")]
    pub protocol: PersonalProtocol,
    pub tenant_node: String,
    pub spiffe_id: String,
    pub project: String,
    pub connection: String,
    pub revision: u64,
    pub provider_app: String,
    pub grant: String,
    pub relay_origin: String,
    pub relay_ca_pem: Option<String>,
    pub upstream_host: String,
    pub model: String,
}

fn messages() -> PersonalProtocol {
    PersonalProtocol::Messages
}

/// The optional local client pin covers the entire selection, including the
/// authenticated owner. It is neither a credential nor sent to the relay.
pub fn gateway_connection_sha256(
    tenant_account: &str,
    person_id: &str,
    project: &str,
    connection: &str,
    revision: u64,
    model: &str,
) -> String {
    let revision = revision.to_string();
    let mut hash = Sha256::new();
    for field in [tenant_account, person_id, project, connection, &revision, model] {
        hash.update((field.len() as u32).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hex::encode(hash.finalize())
}

#[derive(Clone)]
pub struct GatewayAccount {
    oauth: PersonalOAuth,
    owner: SubjectPrincipal,
    revision: u64,
    pin: [u8; 32],
    terms: ConnectionGrantTerms,
}

fn expiry(terms: &ConnectionGrantTerms) -> Result<SystemTime, SessionRouteError> {
    let time = terms.expires_at.as_option().ok_or(SessionRouteError::Credential)?;
    let seconds = u64::try_from(time.seconds).map_err(|_| SessionRouteError::Credential)?;
    if !(0..1_000_000_000).contains(&time.nanos) {
        return Err(SessionRouteError::Credential);
    }
    UNIX_EPOCH
        .checked_add(Duration::new(seconds, time.nanos as u32))
        .ok_or(SessionRouteError::Credential)
}

impl GatewayAccount {
    pub async fn open(
        mut selection: GatewaySelection,
        caller: &Caller,
        seed: Zeroizing<[u8; 32]>,
        connections: Arc<ConnectorRuntime>,
        grants: ConnectionGrantReader,
    ) -> Result<Self, SessionRouteError> {
        let key = RelayConfirmationKey::from_seed(*seed).map_err(|_| SessionRouteError::Credential)?;
        let root = selection.relay_ca_pem.take();
        Self::install(
            selection,
            caller,
            Arc::new(Stores { connections, grants }),
            key,
            |origin, key, grant, binding, expiry| {
                OAuthRelay::with_root(origin, key, grant, binding, expiry, root.as_deref())
            },
        )
        .await
    }

    pub(in crate::provider_connection::validation::session) async fn install(
        selected: GatewaySelection,
        caller: &Caller,
        stores: Arc<dyn Authority>,
        key: RelayConfirmationKey,
        transport: impl FnOnce(
            String,
            RelayConfirmationKey,
            types::ConnectionGrantRef,
            types::ProxyBindingId,
            SystemTime,
        ) -> Result<OAuthRelay, RelayError>,
    ) -> Result<Self, SessionRouteError> {
        let denied = || SessionRouteError::Credential;
        let mut reference = types::ConnectionGrantRef::default();
        reference
            .resource_parent
            .get_or_insert_default()
            .project_id
            .get_or_insert_default()
            .value = selected.project.clone();
        reference.grant_id.get_or_insert_default().value = selected.grant;
        let grant = stores.grant(&reference).await?;
        let terms = grant.terms.as_option().ok_or_else(denied)?;
        let Some(Holder::Workload(holder)) = &terms.holder else {
            return Err(denied());
        };
        let binding = terms.proxy_binding.as_option().ok_or_else(denied)?;
        let connection = terms.connection_ref.as_option().ok_or_else(denied)?;
        if !valid_model_grant_terms(terms)
            || !selected.protocol.valid_native_model(&selected.model)
            || !terms
                .authority_ceiling
                .http_requests
                .rules
                .iter()
                .all(|rule| match selected.protocol {
                    PersonalProtocol::Responses => rule.path_prefix == PersonalProtocol::Responses.path(),
                    PersonalProtocol::Messages => {
                        matches!(rule.path_prefix.as_str(), "/v1/messages" | "/v1/messages/count_tokens")
                    }
                })
            || holder.principal.spiffe_id != selected.spiffe_id
            || holder.principal.tenant != selected.tenant_node
            || holder.principal.project != selected.project
            || terms.resource_parent != reference.resource_parent
            || connection.connection_id.value != selected.connection
            || binding.upstream.host != selected.upstream_host
            || binding.relay_origin != selected.relay_origin
            || !selected.relay_origin.starts_with("https://")
            || URL_SAFE_NO_PAD.encode(&terms.confirmation_key_thumbprint.value) != key.key_id()
        {
            return Err(denied());
        }
        let (current, revision) = stores.connection(connection).await?;
        let app = current.provider_app_ref.as_option().ok_or_else(denied)?;
        if revision == 0
            || revision != selected.revision
            || app.provider_app_id.value != selected.provider_app
            || current.authorization.authorization_generation != terms.authorization_generation
        {
            return Err(denied());
        }
        let route = PersonalRoute {
            tenant: caller.tenant.clone(),
            connection: connection.clone(),
            app: app.clone(),
            binding: binding.clone(),
            model: selected.model,
            protocol: selected.protocol,
        };
        let pin = route.connection_pin(&caller.person, &current)?;
        let relay = transport(
            selected.relay_origin,
            key,
            reference,
            binding.binding_id.as_option().ok_or_else(denied)?.clone(),
            expiry(terms)?,
        )
        .map_err(|_| denied())?;
        let account = Self {
            oauth: PersonalOAuth { route, relay, stores },
            owner: caller.person.clone(),
            revision,
            pin,
            terms: terms.clone(),
        };
        account.live_grant(grant)?;
        Ok(account)
    }

    pub(crate) fn selection(&self, caller: &Caller) -> Result<(String, String), SessionRouteError> {
        let route = &self.oauth.route;
        if caller.person != self.owner || caller.tenant != route.tenant {
            return Err(SessionRouteError::Credential);
        }
        Ok((
            route.connection.resource_parent.project_id.value.clone(),
            route.connection.connection_id.value.clone(),
        ))
    }

    pub(crate) fn protocol(&self) -> PersonalProtocol {
        self.oauth.route.protocol
    }

    pub(crate) fn connection_digest(&self) -> String {
        let route = &self.oauth.route;
        gateway_connection_sha256(
            &route.tenant.to_string(),
            self.owner.id().as_str(),
            &route.connection.resource_parent.project_id.value,
            &route.connection.connection_id.value,
            self.revision,
            &route.model,
        )
    }

    pub(crate) fn accepts_model(&self, model: &str) -> bool {
        self.oauth.route.model == model
    }

    fn live_grant(&self, mut grant: ConnectionGrant) -> Result<OAuthRelay, SessionRouteError> {
        let relay = &self.oauth.relay;
        let reference = relay.grant_ref();
        let terms = grant.terms.get_or_insert_default();
        let renewed = expiry(terms)?;
        terms.expires_at = self.terms.expires_at.clone();
        if grant.lifecycle.as_known() != Some(ConnectionGrantLifecycle::Activated)
            || grant.revocation_reason.is_some()
            || grant.grant_id != reference.grant_id
            || grant.resource_parent != reference.resource_parent
            || terms != &self.terms
            || renewed < relay.expires_at()
        {
            return Err(SessionRouteError::Credential);
        }
        relay.renewed(renewed).map_err(|_| SessionRouteError::Credential)
    }

    async fn current(&self) -> Result<OAuthRelay, SessionRouteError> {
        let oauth = &self.oauth;
        let ((connection, revision), grant) = tokio::try_join!(
            oauth.stores.connection(&oauth.route.connection),
            oauth.stores.grant(oauth.relay.grant_ref())
        )?;
        if revision != self.revision || oauth.route.connection_pin(&self.owner, &connection)? != self.pin {
            return Err(SessionRouteError::Credential);
        }
        self.live_grant(grant)
    }

    pub(crate) async fn check(&self) -> Result<(), SessionRouteError> {
        self.current().await.map(|_| ())
    }

    pub(in crate::provider_connection::validation::session) async fn authorize(
        &self,
        caller: &Caller,
        project: &str,
        connection: &str,
        revision: Option<u64>,
        request: &super::super::NativeRequest,
    ) -> Result<OAuthRelay, SessionRouteError> {
        let (approved_project, approved_connection) = self.selection(caller)?;
        let path = if request.count {
            "/v1/messages/count_tokens"
        } else {
            request.protocol.path()
        };
        if self.protocol() != request.protocol
            || !self.accepts_model(&request.model)
            || revision.is_some_and(|revision| revision != self.revision)
            || project != approved_project
            || connection != approved_connection
            || !self
                .terms
                .authority_ceiling
                .http_requests
                .rules
                .iter()
                .any(|rule| rule.path_prefix == path)
        {
            return Err(SessionRouteError::Credential);
        }
        self.current().await
    }
}
