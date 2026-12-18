//! A model selection owns one private LLM Gateway listener. The approved
//! account and proof key come from the current backend.
use std::{
    net::Ipv4Addr,
    num::NonZeroU16,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand_core::{OsRng, RngCore as _};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;
use trogon_connector_control::connection_grants::ConnectionGrantReader;
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::{
    settings_rpc::{Caller, SettingsError},
    validation::session::{
        oauth::{GatewayAccount, GatewaySelection, PersonalProtocol, gateway_connection_sha256},
        responses_invocation_id,
    },
};
use trogon_provider_gateway::llm;
use trogon_secrets_client::TenantAccount;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Endpoint, Ready, RequestError, managed::now};

pub(super) struct Inference {
    pub(super) route: Ready,
    caller: Caller,
    grants: ConnectionGrantReader,
    until: i64,
    listener: Option<Listener>,
}

struct Listener {
    port: NonZeroU16,
    pin: String,
    grant_id: String,
    bearer: Zeroizing<String>,
    task: AbortOnDropHandle<Result<(), SettingsError>>,
}

impl Inference {
    pub(super) fn new(
        route: Ready,
        tenant: TenantAccount,
        person: SubjectPrincipal,
        grants: ConnectionGrantReader,
        until: i64,
    ) -> Self {
        Self {
            route,
            caller: Caller { tenant, person },
            grants,
            until,
            listener: None,
        }
    }

    pub(super) fn stop(&mut self) {
        self.listener = None;
    }

    async fn launch(&self, id: &str, revision: u64, model: &str, pin: String) -> Result<Listener, ()> {
        let route = &self.route;
        let issuer = route.issuance.as_ref().ok_or(())?;
        let selection = GatewaySelection {
            spiffe_id: issuer.caller.principal.spiffe_id.clone(),
            tenant_node: issuer.caller.principal.tenant.clone(),
            project: issuer.caller.principal.project.clone(),
            provider_app: issuer.app_id().into(),
            protocol: PersonalProtocol::Responses,
            upstream_host: Endpoint::Responses.route().1.into(),
            connection: id.into(),
            revision,
            model: model.into(),
            grant: route.grant.grant_id.value.clone(),
            relay_origin: route.origin.clone(),
            relay_ca_pem: Some(route.ca.clone()),
        };
        let caller = Caller {
            tenant: self.caller.tenant.clone(),
            person: self.caller.person.clone(),
        };
        let account = GatewayAccount::open(
            selection,
            &caller,
            route.seed.clone(),
            route.connections.clone(),
            self.grants.clone(),
        )
        .await
        .map_err(|_| ())?;
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(|_| ())?;
        let port = NonZeroU16::new(socket.local_addr().map_err(|_| ())?.port()).ok_or(())?;
        let mut bytes = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(bytes.as_mut());
        let bearer = Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice()));
        let digest = Sha256::digest(bearer.as_bytes()).into();
        let remaining = u64::try_from(self.until - now()?).map_err(|_| ())?;
        let expires = Instant::now() + Duration::from_secs(remaining);
        let task = AbortOnDropHandle::new(tokio::spawn(llm::serve_bound(
            socket,
            caller,
            digest,
            expires,
            account,
            std::future::pending(),
        )));
        Ok(Listener {
            port,
            pin,
            grant_id: route.grant.grant_id.value.clone(),
            bearer,
            task,
        })
    }

    pub(super) async fn send(
        &mut self,
        id: &str,
        revision: u64,
        model: &str,
        body: bytes::Bytes,
        key: Uuid,
    ) -> Result<reqwest::Response, RequestError> {
        let pin = gateway_connection_sha256(
            self.caller.tenant.as_str(),
            self.caller.person.id().as_str(),
            &self.route.grant.resource_parent.project_id.value,
            id,
            revision,
            model,
        );
        if self
            .listener
            .as_ref()
            .is_none_or(|l| l.pin != pin || l.grant_id != self.route.grant.grant_id.value || l.task.is_finished())
        {
            self.listener = Some(Box::pin(self.launch(id, revision, model, pin)).await?);
        }
        let gateway = self.listener.as_ref().ok_or(())?;
        let reply = llm::send_native_responses(gateway.port, &gateway.bearer, &gateway.pin, key, body)
            .await
            .map_err(|_| RequestError::Unavailable)?;
        // A local authentication refusal must never expire a provider sign-in.
        if reply.headers().get("x-trogonai-upstream").is_some_and(|h| h == "1") {
            return Ok(reply);
        }
        if reply.status() == reqwest::StatusCode::BAD_GATEWAY
            && let Some(status) = self
                .route
                .relay
                .rejected_status(&self.route.reference(), responses_invocation_id(key))
                .await
        {
            return Err(RequestError::Rejected(status));
        }
        Err(RequestError::Unavailable)
    }
}
