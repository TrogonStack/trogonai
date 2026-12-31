use super::*;
use async_nats::jetstream::kv;
use buffa::Message as _;
use futures_util::StreamExt as _;
use nkeys::XKey;
use std::io::Write as _;
use std::time::Duration;
use tokio::sync::mpsc;
use trogon_connector_control::authorization_attempts::{
    CallbackOutcome, ClaimedCallback, ConsentAction, ConsentContext, ConsentMutationKey,
    callback_gateway::GatewayCallbackRequest,
    callback_transport::{
        CallbackHandoffHandler, CallbackHandoffRoute, CallbackHandoffServer, CallbackReceiverXkey, GatewayCallbackXkey,
        RegisteredCallbackCaller, StaticCallbackCallerRegistry, connect_callback_edge,
    },
};
use trogon_connector_control::consent_control::browser::BROWSER_PROOFS_BUCKET;
use trogon_nats::{NatsConfig, NatsTls, test_support::JetStreamTestServer};
use trogon_secrets_client::TenantAccount;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{self as types, ConnectionResourceName};
use trogonai_connections_proto::control::v1alpha1 as rpc;

struct Receiver(
    mpsc::Sender<GatewayCallbackRequest>,
    Arc<std::sync::OnceLock<types::ConnectionId>>,
);
impl CallbackHandoffHandler for Receiver {
    async fn deliver(&self, request: GatewayCallbackRequest) -> Option<CallbackIngressReply> {
        let claimed = matches!(
            request.raw_query.as_str(),
            "state=bound&error=access_denied" | "state=bound&code=fixture%2Bcode%3D"
        );
        self.0.send(request).await.ok()?;
        Some(if claimed {
            CallbackIngressReply::Claimed(ClaimedCallback {
                connection_id: self.1.get()?.clone(),
                attempt_id: types::AuthorizationAttemptId {
                    value: "attempt".into(),
                },
                stream_revision: 7,
                outcome: CallbackOutcome::OutcomeUnknown,
            })
        } else {
            CallbackIngressReply::Neutral
        })
    }
}

pub(in crate::console) async fn fixture(
    tenant: &TenantAccount,
) -> (JetStreamTestServer, Personal, mpsc::Receiver<GatewayCallbackRequest>) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    for (name, max_age) in [
        (BROWSER_PROOFS_BUCKET, Duration::from_secs(600)),
        ("MODEL_OAUTH_PERSONAL_LINKS", Duration::ZERO),
    ] {
        js.create_key_value(kv::Config {
            bucket: name.into(),
            max_age,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let config = NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled);
    let route = CallbackHandoffRoute::new(tenant.to_string(), "console").unwrap();
    let sender = GatewayCallbackXkey::from_seed(&XKey::new().seed().unwrap()).unwrap();
    let receiver = CallbackReceiverXkey::from_seed(&XKey::new().seed().unwrap()).unwrap();
    let mut registry = StaticCallbackCallerRegistry::new();
    registry
        .insert(RegisteredCallbackCaller::new(tenant.to_string(), "console", sender.pin()).unwrap())
        .unwrap();
    let (tx, rx) = mpsc::channel(2);
    let claimed = Arc::new(std::sync::OnceLock::new());
    let handler = CallbackHandoffServer::bind(
        server.client().await,
        Receiver(tx, claimed.clone()),
        registry,
        receiver.clone(),
        2,
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        let _ = handler.run(std::future::pending()).await;
    });
    let client = connect_callback_edge(&config, Duration::from_secs(5), &route)
        .await
        .unwrap();
    let registration = StaticXkeyRegistration::new([sender.public_key()]);
    let edge = TrustedCallbackEdge::new(client, route, sender, receiver.pin(), registration);
    let redirect = "https://console.example/auth/provider/callback".to_owned();
    let control = control::Control::new(
        tenant.clone(),
        config,
        "project".into(),
        control::tests::release(),
        Url::parse("https://identity.example.org/authorize").unwrap(),
        redirect.clone(),
    )
    .unwrap();
    let client = server.client().await;
    let mut requests = client
        .subscribe(format!(
            "{tenant}.connections.v1.person.*.ConnectionControlService.StartConnect"
        ))
        .await
        .unwrap();
    client.flush().await.unwrap();
    let tenant = tenant.to_string();
    let context_tenant = tenant.clone();
    tokio::spawn(async move {
        let message = requests.next().await.unwrap();
        let request = rpc::StartConnectRequest::decode_from_slice(&message.payload).unwrap();
        let context = ConsentContext {
            tenant: context_tenant,
            principal: message.subject.split('.').nth(4).unwrap().to_owned(),
        };
        let key = ConsentMutationKey::new(
            &context,
            ConsentAction::StartConnect,
            &request.parent,
            &request.mutation.request_id.value,
        );
        let resource = ConnectionResourceName {
            resource_parent: request.parent.clone(),
            connection_id: key.new_connection_id().unwrap().into(),
        };
        claimed
            .set(resource.connection_id.as_option().unwrap().clone())
            .unwrap();
        let reply = rpc::StartConnectResponse {
            consent: control::tests::loopback_tests::consent(&request.mutation, &key, &resource).into(),
        };
        client
            .publish(message.reply.unwrap(), reply.encode_to_vec().into())
            .await
            .unwrap();
        client.flush().await.unwrap();
    });
    (
        server,
        Personal {
            enrollment: None,
            tenant,
            gateways: Default::default(),
            control,
            edge,
            key: BrowserBindingKey::generate().unwrap(),
            redirect,
            profiles: test_profiles(),
            project: "project".into(),
        },
        rx,
    )
}

pub(in crate::console) async fn reload_with_gateway(
    tenant: &TenantAccount,
    config: &NatsConfig,
    person: &str,
    port: u16,
    bearer: &str,
    origin: &str,
) -> Personal {
    let dir = tempfile::tempdir().unwrap();
    let sender = XKey::new();
    let mut seed = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    seed.write_all(sender.seed().unwrap().as_bytes()).unwrap();
    let mut binding = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    binding.write_all(&[1; 32]).unwrap();
    let mut client = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    writeln!(client, "{bearer}").unwrap();
    let policy = dir.path().join("provider.toml");
    std::fs::write(
        &policy,
        format!(
            r#"
label = "Personal"
project = "project"
connector_id = "test"
release_id = "one"
definition_digest = "{}"
authorization_endpoint = "https://auth.openai.com/api/accounts/authorize"
callback_service = "console"
sender_public_key = "{}"
receiver_public_key = "{}"
sender_seed_file = '{}'
browser_binding_key_file = '{}'
additional_accounts = [{{slot = "work", label = "Work"}}]
[[gateway_routes]]
slot = "default"
person = "{person}"
model = "gpt-6"
port = {port}
bearer_file = '{}'
"#,
            "01".repeat(32),
            sender.public_key(),
            XKey::new().public_key(),
            seed.path().display(),
            binding.path().display(),
            client.path().display()
        ),
    )
    .unwrap();
    Personal::load(&policy, origin, tenant, config).await.unwrap()
}
