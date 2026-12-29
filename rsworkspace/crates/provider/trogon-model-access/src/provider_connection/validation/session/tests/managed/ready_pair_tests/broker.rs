use acp_nats::{AcpPrefix, AcpSessionId, NatsJetStreamClient, jetstream::provision::provision_streams};
use acp_nats_agent::AgentPermissions;
use nkeys::KeyPair;
use serde_json::json;
use trogon_nats::{Location, NKeySeed, NatsAuth, NatsConfig, NatsTls, test_support::TlsTestServer};
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerPermissions, PeerPrincipal, PeerRequestTimeout, PeerRequester,
    PeerRequesterConfig, PeerRpcClient, PeerTenant,
};
use trogon_std::env::{ReadEnv, SystemEnv};

mod owner_tests;

/// Ready Session person token used by managed Session fixtures (`History::create`).
const READY_PERSON: &str = "person.fixture";

/// TLS JetStream broker for verified Ready Session to packaged Peer handoff tests.
pub(crate) struct Broker {
    server: TlsTestServer,
    pub(crate) account_id: String,
    service: KeyPair,
    /// Least-privilege Session RPC service identity for the approved Ready person.
    owner: KeyPair,
    host: KeyPair,
    relay: KeyPair,
    agents: Vec<(String, KeyPair)>,
    responders: Vec<(String, KeyPair, AgentPermissions)>,
}

fn account() -> PeerAccount {
    PeerAccount::TenantAccount {
        tenant: PeerTenant::new("demo").expect("demo tenant"),
    }
}

fn acp_prefix(caller: &str) -> &'static str {
    match caller {
        "remy" => "checkout_reviewer",
        _ => "checkout_lead",
    }
}

/// Only the launch owner may publish Session bindings and assignment inventory.
fn host_denied_kv_writes() -> Vec<&'static str> {
    vec![
        "$KV.TEAM_SESSIONS.>",
        "$KV.TEAM_SESSION_ASSIGNMENTS.>",
        "$KV.RESOURCE_HIERARCHY.>",
        "$KV.TEAM_ROLE_ASSIGNMENTS.>",
        "$KV.TEAM_PRIVATE_OFFER_POLICIES.>",
        "$KV.TEAM_INPUT_GRANTS.>",
        "$KV.TEAM_WORK_LIMITS.>",
    ]
}

/// Serve one Ready person's Session RPC surface and reply only on that inbox.
fn owner_permissions(account_id: &str) -> serde_json::Value {
    json!({
        "publish": [format!("_INBOX.{account_id}.{READY_PERSON}.>")],
        "subscribe": [
            format!("{account_id}.model_access.v1.{READY_PERSON}.ProviderSessionService.RunSessionTurn"),
            "$SRV.>",
        ],
    })
}

fn peer_acp_grants(caller: &str, publish: &mut Vec<String>, subscribe: &mut Vec<String>) {
    let prefix = acp_prefix(caller);
    if caller == "remy" {
        publish.push(format!("_INBOX.demo.acp.{prefix}.>"));
    }
    let stream_prefix = prefix.to_ascii_uppercase();
    publish.push(format!("$JS.API.CONSUMER.CREATE.{stream_prefix}_CLIENT_OPS"));
    publish.push(format!("$JS.ACK.{stream_prefix}_RESPONSES.>"));
    subscribe.push(format!("{prefix}.v1.session.*.client.>"));
    for method in ["prompt", "cancel"] {
        publish.push(format!("{prefix}.v1.session.session-{caller}.agent.{method}"));
    }
    for kind in ["CLIENT_OPS", "RESPONSES"] {
        let stream = format!("{stream_prefix}_{kind}");
        publish.push(format!("$JS.API.STREAM.INFO.{stream}"));
        publish.push(format!("$JS.API.STREAM.MSG.GET.{stream}"));
        for verb in ["CREATE", "INFO", "DELETE", "MSG.NEXT"] {
            publish.push(format!("$JS.API.CONSUMER.{verb}.{stream}.>"));
        }
    }
}

impl Broker {
    pub(crate) async fn start() -> Self {
        Self::with_review_input(false).await
    }

    pub(super) async fn with_review_input(enabled: bool) -> Self {
        let service = KeyPair::new_user();
        let owner = KeyPair::new_user();
        let account_id = KeyPair::new_account().public_key();
        let host = KeyPair::new_user();
        let relay = KeyPair::new_user();
        let agents: Vec<_> = ["quinn", "remy"]
            .into_iter()
            .map(|name| (name.to_owned(), KeyPair::new_user()))
            .collect();

        let responders: Vec<_> = agents
            .iter()
            .map(|(caller, _)| {
                let prefix = AcpPrefix::new(acp_prefix(caller)).unwrap();
                let session = AcpSessionId::new(format!("session-{caller}")).unwrap();
                let inbox = format!("_INBOX.demo.acp.{}", prefix.as_str());
                let grants = AgentPermissions::for_assigned_session(&prefix, &session, &inbox).unwrap();
                (caller.clone(), KeyPair::new_user(), grants)
            })
            .collect();

        let mut users = vec![
            json!({
                "nkey": service.public_key(),
                "permissions": {"publish": [">"], "subscribe": [">"]}
            }),
            json!({
                "nkey": owner.public_key(),
                "permissions": owner_permissions(&account_id),
            }),
            json!({
                "nkey": relay.public_key(),
                "permissions": {
                    "publish": [format!("{account_id}.model_access.v1.{READY_PERSON}.ProviderSessionService.RunSessionTurn")],
                    "subscribe": [format!("_INBOX.{account_id}.{READY_PERSON}.guest-handoff.*")],
                }
            }),
            json!({
                "nkey": host.public_key(),
                "permissions": {
                    "publish": {
                        "allow": [">"],
                        "deny": host_denied_kv_writes(),
                    },
                    "subscribe": [">"],
                }
            }),
        ];

        for (caller, key) in &agents {
            let principal = PeerPrincipal::new(
                PeerTenant::new("demo").expect("demo tenant"),
                PeerCaller::new(caller).expect("peer caller"),
            );
            let grants = PeerPermissions::for_connection(
                &account(),
                &principal,
                &PeerConnectionId::new("conn").expect("peer connection"),
            )
            .expect("peer permissions");
            let mut publish = grants.publish_allow().to_vec();
            let mut subscribe = grants.subscribe_allow().to_vec();
            peer_acp_grants(caller, &mut publish, &mut subscribe);
            if enabled && caller == "remy" {
                publish.extend(trogon_team_rpc::input_publish_subjects(&account(), &principal).unwrap());
            }
            users.push(json!({
                "nkey": key.public_key(),
                "permissions": {
                    "publish": publish,
                    "subscribe": subscribe,
                }
            }));
        }

        for (_, key, grants) in &responders {
            users.push(json!({
                "nkey": key.public_key(),
                "permissions": {
                    "publish": grants.publish_allow(),
                    "subscribe": grants.subscribe_allow(),
                }
            }));
        }

        let configuration = format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {}}}",
            serde_json::to_string(&users).expect("broker authorization")
        );
        let server = TlsTestServer::start_with_configuration(&configuration).await;
        Self {
            server,
            account_id,
            service,
            owner,
            host,
            relay,
            agents,
            responders,
        }
    }

    pub(super) async fn relay(&self) -> async_nats::Client {
        self.connect(&self.relay, None).await
    }

    pub(crate) async fn service(&self) -> async_nats::Client {
        self.connect(&self.service, None).await
    }

    async fn connect(&self, key: &KeyPair, inbox: Option<String>) -> async_nats::Client {
        let seed = NKeySeed::parse(&key.seed().expect("nkey seed")).expect("nkey seed");
        let options = self
            .server
            .connect_options(NatsAuth::NKey(seed))
            .await
            .expect("TLS setup");
        let options = match inbox {
            Some(prefix) => options.custom_inbox_prefix(prefix),
            None => options,
        };
        let client = options.connect(self.server.address()).await.expect("broker connect");
        assert!(client.server_info().tls_required);
        client
    }

    fn worker_key(&self, caller: &str) -> &KeyPair {
        &self.agents.iter().find(|(id, _)| id == caller).expect("known Peer").1
    }

    pub(super) fn requester(&self, caller: &str) -> PeerRequesterConfig {
        PeerRequesterConfig::new(
            account(),
            PeerCaller::new(caller).unwrap(),
            PeerConnectionId::new("conn").unwrap(),
            PeerRequestTimeout::new(PeerRequestTimeout::MAX).unwrap(),
        )
    }

    /// Restricted worker client with the same inbox partition `authenticated_worker` opens.
    pub(super) async fn worker_client(&self, caller: &str) -> async_nats::Client {
        self.connect(self.worker_key(caller), Some(format!("_INBOX.demo.{caller}.conn")))
            .await
    }

    fn responder(&self, caller: &str) -> (&KeyPair, &AgentPermissions) {
        let (_, key, grants) = self
            .responders
            .iter()
            .find(|(name, _, _)| name == caller)
            .expect("known ACP responder");
        (key, grants)
    }

    /// Provision as the operator before opening the Session-scoped responder.
    pub(super) async fn agent_client(&self, caller: &str) -> async_nats::Client {
        let (key, grants) = self.responder(caller);
        let prefix = AcpPrefix::new(acp_prefix(caller)).unwrap();
        let operator = NatsJetStreamClient::new(async_nats::jetstream::new(self.service().await));
        provision_streams(&operator, &prefix).await.unwrap();
        self.connect(key, Some(grants.inbox_prefix().to_owned())).await
    }

    /// Least-privilege NATS config for the Session RPC surface on this TLS broker.
    ///
    /// Serves `ProviderSessionService.RunSessionTurn` for the approved Ready person and
    /// replies only on that principal's inbox. Distinct from the broad `service` identity.
    pub(super) fn owner_config(&self) -> NatsConfig {
        let seed = NKeySeed::parse(&self.owner.seed().expect("nkey seed")).expect("nkey seed");
        NatsConfig::new(vec![self.server.address().to_owned()], NatsAuth::NKey(seed)).with_tls(NatsTls::Enabled {
            ca: Some(Location::Path(self.server.ca())),
            client_cert: None,
        })
    }

    pub(super) async fn rpc(&self, caller: &str) -> PeerRpcClient {
        let config = self.requester(caller);
        let client = self.worker_client(caller).await;
        PeerRpcClient::new(
            PeerRequester::new(client, config),
            grpc_nats_micro::ContentType::Protobuf,
        )
    }

    fn process(&self, executable: &str, key: &KeyPair) -> tokio::process::Command {
        let path = SystemEnv.var_os(executable).expect("packaged Team executable");
        let mut command = tokio::process::Command::new(path);
        command
            .env_clear()
            .envs(
                SystemEnv
                    .var_os("LLVM_PROFILE_FILE")
                    .map(|path| ("LLVM_PROFILE_FILE", path)),
            )
            .env("NATS_CA", self.server.ca())
            .env("NATS_URL", self.server.address())
            .env("NATS_NKEY", key.seed().expect("fixture credential"))
            .kill_on_drop(true);
        command
    }

    pub(super) fn host(&self) -> tokio::process::Command {
        self.process("TROGONAI_TEAM_TEST_HOST", &self.host)
    }

    pub(super) fn peer(&self, caller: &str) -> tokio::process::Command {
        let mut command = self.process("TROGONAI_TEAM_TEST_PEER", self.worker_key(caller));
        command
            .args(["--tenant", "demo", "--caller", caller, "--connection", "conn"])
            .args(["--collaboration", "checkout"])
            .arg("--installation")
            .arg(format!("installation-{caller}"))
            .arg("--session")
            .arg(format!("session-{caller}"));
        command
    }
}
