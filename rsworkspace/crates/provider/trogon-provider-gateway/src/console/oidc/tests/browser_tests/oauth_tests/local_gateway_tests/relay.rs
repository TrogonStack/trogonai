#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "this is test support that the local-console example also compiles, so the lint's test exemption misses it"
    )
)]
use std::num::{NonZeroU16, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;
use trogon_connector_relay::{RelayInvocationKey, RelayInvocationOutcome, RelayJournal};
use trogon_decider::Terminal as _;

use async_nats::jetstream;
use axum::{
    Json, Router,
    http::{HeaderMap, header},
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_rustls::rustls::ServerConfig;
use tokio_util::sync::CancellationToken;
use trogon_connection_audit::{ConnectionAuditWriter, provision_connection_audit_stream};
use trogon_connector_relay::{
    BrokerAcquisitionClient, BrokerAcquisitionConfig, BrokerRoute, BrokerServiceXkey, ConcurrencyBudget,
    ConfirmationKeyring, ConnectionAuditWriterAdapter, ConnectorHttpGrantResolver, ConnectorIngressAdmission,
    EgressPolicy, ExecutorXkey, HttpEffect, HttpsListenerConfig, LiveAuthorityInputs, OwnerFence, RelayConfirmationKey,
    RelayIngressFactory, RelayTlsConfig, SupervisedHttpsListener, TransportLimits,
    execution::{IngressLimits, TrustedHttpsOrigin},
};
use trogon_connector_relay::{
    JetStreamRelayJournal,
    journal::{RESTORE_FENCE_BUCKET, RestoreFence},
    protected_relay_stream_config, provision_jetstream_journal,
};
use trogon_nats::{
    jetstream::{is_get_key_value_not_found, is_get_stream_not_found},
    test_support::TlsTestServer,
};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::connections::{
    catalog::v1alpha1::{ApiDestination, CredentialInjection, ProxyProfile, api_destination, credential_injection},
    grants::v1alpha1::{ConnectionGrantTerms, connection_grant_terms},
};
use zeroize::Zeroizing;

use super::super::{gateway_tests::STREAM, local_stack_tests::rotated_access};
use super::{
    Endpoint, NativeBrokerFixture, Upstream,
    authority::{Connections, Permit},
    grants,
};

pub(super) struct Journal {
    store: JetStreamRelayJournal,
    _restore_authority: Option<TlsTestServer>,
}

impl Journal {
    pub(super) async fn open(js: &jetstream::Context) -> Result<Arc<Self>, ()> {
        let (server, _, client) = super::bus().await;
        Self::provision(js, jetstream::new(client), false, Some(server)).await
    }

    pub(super) async fn durable(
        js: &jetstream::Context,
        authority: jetstream::Context,
        resume: bool,
    ) -> Result<Arc<Self>, ()> {
        Self::provision(js, authority, resume, None).await
    }

    async fn provision(
        js: &jetstream::Context,
        authority: jetstream::Context,
        resume: bool,
        server: Option<TlsTestServer>,
    ) -> Result<Arc<Self>, ()> {
        // A missing independent fence must never be regenerated for an existing journal.
        let prefix = "connector-relay.journal";
        let stream = protected_relay_stream_config("CONNECTOR_RELAY_JOURNAL", prefix).map_err(|_| ())?;
        let existing = match js.get_stream(&stream.name).await {
            Ok(_) => true,
            Err(error) if !resume && is_get_stream_not_found(&error) => false,
            Err(_) => return Err(()),
        };
        match authority.get_key_value(RESTORE_FENCE_BUCKET).await {
            Ok(_) => {}
            Err(error) if !existing && is_get_key_value_not_found(&error) => {
                let bucket = authority
                    .create_key_value(jetstream::kv::Config {
                        bucket: RESTORE_FENCE_BUCKET.into(),
                        ..Default::default()
                    })
                    .await
                    .map_err(|_| ())?;
                RestoreFence::new(bucket).advance().await.map_err(|_| ())?;
            }
            Err(_) => return Err(()),
        }
        let fence = RestoreFence::open(&authority).await.map_err(|_| ())?;
        let snapshots = jetstream::kv::Config {
            bucket: "connector-relay-journal-snapshots".into(),
            history: 1,
            ..Default::default()
        };
        let store = provision_jetstream_journal(js, stream, snapshots, prefix, fence)
            .await
            .map_err(|_| ())?;
        Ok(Arc::new(Self {
            store,
            _restore_authority: server,
        }))
    }
}

type ModelStatuses = Arc<std::sync::Mutex<std::collections::VecDeque<u16>>>;

pub(super) struct Relay {
    pub(super) observations: super::observation_tests::Observations,
    #[cfg(test)]
    pub(super) model_statuses: ModelStatuses,
    journal: Arc<Journal>,
    peer: JoinHandle<()>,
    provider: Option<JoinHandle<()>>,
}

impl Relay {
    // Only the terminal record for this signed invocation can attest an
    // upstream status when the relay refused to release the provider reply.
    pub(super) async fn rejected_status(
        &self,
        grant: &super::ConnectionGrantRef,
        invocation: uuid::Uuid,
    ) -> Option<reqwest::StatusCode> {
        let (result, status) = self.terminal(grant, invocation).await?;
        matches!(
            result.as_str(),
            "PROVIDER_RESPONSE_REJECTED" | "CREDENTIAL_RESPONSE_REJECTED" | "RESPONSE_TOO_LARGE"
        )
        .then_some(status)
    }

    pub(super) async fn terminal(
        &self,
        grant: &super::ConnectionGrantRef,
        invocation: uuid::Uuid,
    ) -> Option<(String, reqwest::StatusCode)> {
        let key = RelayInvocationKey::new(
            "tenant",
            &grant.resource_parent.project_id.value,
            &grant.grant_id.value,
            invocation.to_string(),
        )
        .ok()?;
        let state = self.journal.store.load(&key).await.ok()?;
        let RelayInvocationOutcome::Completed { result, .. } = state.terminal_outcome()? else {
            return None;
        };
        Some((
            result.clone(),
            reqwest::StatusCode::from_u16(state.terminal_provider_status()?).ok()?,
        ))
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.peer.abort();
        if let Some(provider) = &self.provider {
            provider.abort();
        }
    }
}

fn verify_credential(headers: &HeaderMap) {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    assert!(
        bearer == Some(rotated_access()),
        "expected the broker's rotated access credential"
    );
    assert!(!headers.contains_key("signature") && !headers.contains_key("trogon-connection-context"));
}

#[derive(serde::Serialize)]
struct UsageReply {
    data: Usage,
}

#[derive(serde::Serialize)]
struct Usage {
    usage: u64,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum ModelsReply {
    List { object: &'static str, data: [Model; 1] },
    Error { error: ProviderError },
}

#[derive(serde::Serialize)]
struct Model {
    id: &'static str,
}

#[derive(serde::Serialize)]
struct ProviderError {
    message: &'static str,
}

async fn simulated_provider(statuses: ModelStatuses) -> (EgressPolicy, Option<JoinHandle<()>>) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
    let app = Router::new()
        .route(
            "/v1/responses",
            post(|headers: HeaderMap, Json(input): Json<serde_json::Value>| async move {
                verify_credential(&headers);
                assert!(input["model"].as_str().is_some_and(|id| !id.is_empty()));
                assert_eq!(input["stream"], true);
                assert_eq!(input["store"], false);
                let (status, kind, body) = match input["input"][0]["content"][0]["text"].as_str() {
                    Some(fixture @ ("fixture-cancel" | "fixture-slow-stream")) => {
                        let delay = if fixture == "fixture-slow-stream" { 32 } else { 4 };
                        let (initial, terminal) = STREAM.split_at(STREAM.rfind("data: ").unwrap());
                        let frames = stream::once(async move { Ok::<_, std::io::Error>(initial) })
                            .chain(stream::once(async move {
                                tokio::time::sleep(Duration::from_secs(delay)).await;
                                Ok(terminal)
                            }));
                        return (axum::http::StatusCode::OK, [(header::CONTENT_TYPE, "text/event-stream")], axum::body::Body::from_stream(frames));
                    }
                    Some("fixture-generic-stream") => (200, "application/octet-stream", STREAM),
                    Some("fixture-stream-limit") => (
                        200,
                        "text/event-stream",
                        concat!(
                            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"private \"}\n\n",
                            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
                            "data: {\"type\":\"error\",\"error\":{\"code\":\"usage_limit_reached\",\"message\":\"private provider detail\"}}\n\n"
                        ),
                    ),
                    Some("fixture-truncated") => (
                        200,
                        "text/event-stream",
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"private partial\"}\n\n",
                    ),
                    Some("fixture-tool") => (
                        200,
                        "application/vnd.example+json",
                        r#"{"status":"completed","output":[{"type":"function_call","arguments":"private provider detail"}]}"#,
                    ),
                    Some("fixture-plan-limit") => (
                        200,
                        "application/json",
                        r#"{"error":{"code":"usage_limit_reached","message":"private provider detail"}}"#,
                    ),
                    Some("fixture-unauthorized") => (
                        401,
                        "application/json",
                        r#"{"error":{"code":"invalid_token","message":"private provider detail"}}"#,
                    ),
                    Some("fixture-quota") => (
                        429,
                        "application/json",
                        r#"{"error":{"code":"insufficient_quota","message":"private provider detail"}}"#,
                    ),
                    Some("fixture-unsupported") => (200, "text/html", "<html>private provider detail</html>"),
                    _ => (200, "text/event-stream", STREAM),
                };
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    [(header::CONTENT_TYPE, kind)],
                    axum::body::Body::from(body),
                )
            }),
        )
        .route(
            "/api/v1/key",
            get(|headers: HeaderMap| async move {
                verify_credential(&headers);
                Json(UsageReply { data: Usage {usage: 0} })
            }),
        )
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| {
                let status = statuses.lock().unwrap().pop_front().unwrap_or(200);
                async move {
                    verify_credential(&headers);
                    let body = if status == 200 {
                        ModelsReply::List { object: "list", data: [Model {id: "gpt-6"}] }
                    } else {
                        ModelsReply::Error {error: ProviderError {message: "private provider detail"}}
                    };
                    (axum::http::StatusCode::from_u16(status).unwrap(), Json(body))
                }
            }),
        );
    (
        EgressPolicy::loopback_fixture_at(port),
        Some(tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })),
    )
}

fn effect(terms: &ConnectionGrantTerms, policy: EgressPolicy) -> HttpEffect {
    let binding = terms.proxy_binding.as_option().unwrap();
    let profile = ProxyProfile {
        credential_injections: vec![CredentialInjection {
            role: binding.credential_role.clone(),
            placement: Some(credential_injection::Placement::Bearer(Box::default())),
        }],
        restrictions: terms.authority_ceiling.http_requests.clone(),
        api_destinations: vec![ApiDestination {
            id: binding.api_destination_id.clone(),
            upstream: binding.upstream.clone(),
            default_for_authentication: true,
            authentication: Some(api_destination::Authentication::CredentialRole(Box::new(
                binding.credential_role.as_option().unwrap().clone(),
            ))),
            file_import_rules: Default::default(),
        }],
        transport_profile: binding.transport_profile,
        ..Default::default()
    };
    let mut effect = HttpEffect::for_bindings(
        std::slice::from_ref(binding),
        profile,
        vec![],
        policy,
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap();
    effect.enable_native_responses();
    effect
}

pub(super) struct Setup<'a> {
    pub journal: Arc<Journal>,
    pub js: &'a jetstream::Context,
    pub tenant: &'a TenantAccount,
    pub broker: &'a NativeBrokerFixture,
    pub terms: ConnectionGrantTerms,
    pub permissions: Option<trogon_connector_control::connection_permissions::ConnectionPermissionReader>,
    pub connections: Connections,
    pub signer: RelayConfirmationKey,
    pub upstream: Upstream,
}

impl Setup<'_> {
    pub(super) async fn serve(self, listener: TcpListener, tls: ServerConfig) -> Result<Relay, ()> {
        let stream = provision_connection_audit_stream(self.js, NonZeroUsize::new(1).unwrap())
            .await
            .map_err(|_| ())?;
        let audit = ConnectionAuditWriterAdapter::new(ConnectionAuditWriter::new(self.js.clone(), stream));
        let grants = grants(self.js).await?;
        let terms = Arc::new(self.terms);
        let permit = match (self.permissions, self.connections.access.is_some()) {
            (Some(reader), true) => Permit::Protected(Arc::new(reader)),
            (None, false) if !matches!(self.upstream, Upstream::Managed(_)) => Permit::IsolatedTest(terms.clone()),
            _ => return Err(()),
        };
        let admission = ConnectorIngressAdmission::new(grants.clone(), permit, self.connections, audit);
        let Some(connection_grant_terms::Holder::Workload(holder)) = &terms.holder else {
            return Err(());
        };
        let keys = ConfirmationKeyring::from_registered_jwks(
            "tenant",
            &[],
            [(
                holder.principal.as_option().unwrap().clone(),
                self.signer.public_jwk().clone(),
            )],
        )
        .unwrap();
        let binding = terms.proxy_binding.as_option().unwrap();
        let resolver = ConnectorHttpGrantResolver::new(grants, vec![binding.clone()], keys)
            .unwrap()
            .with_tenant("tenant");
        let seed = Zeroizing::new(self.broker.reply_key().seed().unwrap());
        let config = BrokerAcquisitionConfig::new(
            BrokerRoute::for_account("tenant", self.tenant.as_str(), "relay").unwrap(),
            BrokerServiceXkey::from_public_key(&self.broker.broker_public_key()).unwrap(),
            ExecutorXkey::from_seed(&seed).unwrap(),
            Duration::from_secs(10),
        )
        .unwrap();
        let model_statuses = ModelStatuses::default();
        let (policy, provider) = match self.upstream {
            Upstream::Simulated => simulated_provider(model_statuses.clone()).await,
            upstream => {
                let endpoint = match upstream {
                    Upstream::ChatGpt => Endpoint::Models,
                    Upstream::Managed(endpoint) => endpoint,
                    Upstream::Simulated => unreachable!(),
                };
                let (_, host, method, path) = endpoint.route();
                let rules = &terms.authority_ceiling.http_requests.rules;
                assert_eq!(rules.len(), 1);
                assert_eq!(rules[0].path_prefix, path);
                assert_eq!(rules[0].host.host, host);
                assert_eq!(rules[0].host.port, 443);
                assert_eq!(rules[0].host, binding.upstream);
                assert!(matches!(rules[0].methods.as_slice(), [value] if value.as_known() == Some(method)));
                (EgressPolicy::reviewed(), None)
            }
        };
        let observations = super::observation_tests::Observations::default();
        let factory = RelayIngressFactory::for_fixture(
            "tenant".into(),
            self.journal.store.clone(),
            super::observation_tests::ObservedBroker {
                client: BrokerAcquisitionClient::new(self.broker.executor(), config),
                pins: self.broker.relay_pins(),
                observations: observations.clone(),
            },
            LiveAuthorityInputs::new(admission.clone(), admission, resolver),
            effect(&terms, policy).with_send_observer(observations.clone()),
        );
        let config = HttpsListenerConfig::new(
            TrustedHttpsOrigin::parse(&binding.relay_origin).unwrap(),
            OwnerFence::new(1).unwrap(),
            IngressLimits::default(),
        );
        let listener =
            SupervisedHttpsListener::new(listener, RelayTlsConfig::for_fixture(tls), Arc::new(factory), config);
        Ok(Relay {
            observations,
            #[cfg(test)]
            model_statuses,
            journal: self.journal,
            peer: tokio::spawn(listener.run(CancellationToken::new())),
            provider,
        })
    }
}
