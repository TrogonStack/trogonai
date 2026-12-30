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

use super::super::plan::{ARTIFACT_STREAM, REGISTRY_STREAM};
use crate::provider_connection::validation::session::{
    APPROVAL_STREAM, ApprovalPermissions, ApprovalRole, TenantAccount,
};

mod journals;
pub(super) use journals::JournalRole;
mod owner_tests;

/// Ready Session person token used by managed Session fixtures (`History::create`).
const READY_PERSON: &str = "person.fixture";

/// TLS JetStream broker for verified Ready Session to packaged Peer handoff tests.
pub(crate) struct Broker {
    pub(super) leases: Option<super::lease_fixture::LeaseFixture>,
    pub(super) server: TlsTestServer,
    pub(crate) account_id: String,
    service: KeyPair,
    /// Least-privilege Session RPC service identity for the approved Ready person.
    owner: KeyPair,
    host: KeyPair,
    relay: KeyPair,
    /// Independent launch-role approval issuer. Distinct from primary and reader.
    launch_issuer: KeyPair,
    /// Independent primary-role approval issuer. Distinct from launch and reader.
    primary_issuer: KeyPair,
    /// Independent scheduler-role approval issuer. Distinct from launch, primary, exit, and reader.
    scheduler_issuer: KeyPair,
    /// Independent exit-observer approval issuer. Distinct from launch, primary, scheduler, and reader.
    exit_observer_issuer: KeyPair,
    source_issuer: KeyPair,
    /// Independent turn-role approval issuer. Distinct from launch, primary, source, and reader.
    turn_issuer: KeyPair,
    /// Read-only approval history identity. Cannot grant any role.
    approval_reader: KeyPair,
    plan_reader: KeyPair,
    journals: journals::JournalUsers,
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
        "$KV.TEAM_DIRECTORY.>",
        "$KV.TEAM_ACP_SESSIONS.>",
        "$KV.TEAM_SESSIONS.>",
        "$KV.TEAM_SESSION_ASSIGNMENTS.>",
        "$KV.RESOURCE_HIERARCHY.>",
        "$KV.TEAM_ROLE_ASSIGNMENTS.>",
        "$KV.TEAM_PRIVATE_OFFER_POLICIES.>",
        "$KV.TEAM_INPUT_GRANTS.>",
        "$KV.TEAM_WORK_LIMITS.>",
    ]
}

/// Team host must not forge attempt approvals or sealed sender recovery, and
/// must not read those streams through the JetStream API.
fn host_denied_publishes() -> Vec<String> {
    let mut deny: Vec<String> = host_denied_kv_writes().into_iter().map(str::to_owned).collect();
    deny.extend([
        "fixture.team.registry.>".to_owned(),
        "fixture.team.configurations.>".to_owned(),
        "_INBOX.*.approvals.>".to_owned(),
        "*.model-access.approvals.>".to_owned(),
        "*.model_access.v1.sender_recovery.>".to_owned(),
        "$JS.API.STREAM.LIST".to_owned(),
        "$JS.API.STREAM.NAMES".to_owned(),
    ]);
    for operation in [
        "CREATE",
        "UPDATE",
        "DELETE",
        "PURGE",
        "RESTORE",
        "SNAPSHOT",
        "MSG.DELETE",
    ] {
        for stream in ["TEAM_AGENT_REGISTRY", "KV_TEAM_DIRECTORY", "KV_TEAM_ACP_SESSIONS"] {
            deny.push(format!("$JS.API.STREAM.{operation}.{stream}"));
        }
    }
    for stream in [APPROVAL_STREAM, "PROVIDER_SENDER_RECOVERIES", "TEAM_AGENT_CONFIG"] {
        // Stream and consumer APIs place the stream name after one or
        // two operation tokens. Deny both exact and suffixed forms.
        for prefix in ["$JS.API.*.*", "$JS.API.*.*.*"] {
            deny.push(format!("{prefix}.{stream}"));
            deny.push(format!("{prefix}.{stream}.>"));
        }
    }
    deny
}

// Registry replay uses ordered pull consumers. Configuration artifacts
// are fetched by subject and never need a consumer.
fn plan_reader_permissions() -> serde_json::Value {
    json!({
        "publish": [
            format!("$JS.API.STREAM.INFO.{REGISTRY_STREAM}"),
            format!("$JS.API.STREAM.MSG.GET.{REGISTRY_STREAM}"),
            format!("$JS.API.CONSUMER.CREATE.{REGISTRY_STREAM}"),
            format!("$JS.API.CONSUMER.MSG.NEXT.{REGISTRY_STREAM}.*"),
            format!("$JS.API.CONSUMER.DELETE.{REGISTRY_STREAM}.*"),
            format!("$JS.API.STREAM.INFO.{ARTIFACT_STREAM}"),
            format!("$JS.API.STREAM.MSG.GET.{ARTIFACT_STREAM}"),
        ],
        "subscribe": ["_INBOX.plan-reader.>"]
    })
}

fn approval_grants(account: &TenantAccount, role: ApprovalRole) -> ApprovalPermissions {
    ApprovalPermissions::for_role(account, role).expect("fixture approval grants")
}

fn approval_user(key: &KeyPair, grants: &ApprovalPermissions) -> serde_json::Value {
    json!({
        "nkey": key.public_key(),
        "permissions": {
            "publish": grants.publish_allow(),
            "subscribe": grants.subscribe_allow(),
        }
    })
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
    let prefix = AcpPrefix::new(acp_prefix(caller)).expect("fixture ACP prefix");
    let session = AcpSessionId::new(format!("session-{caller}")).expect("fixture ACP session");
    // Only the reviewer Peer answers agent-side request/reply on the responder inbox.
    let responder_inbox = (caller == "remy").then(|| format!("_INBOX.demo.acp.{}", prefix.as_str()));
    let grants =
        trogon_team_rpc::AcpClientPermissions::for_assigned_session(&prefix, &session, responder_inbox.as_deref())
            .expect("fixture ACP client grants");
    publish.extend(grants.publish_allow().iter().cloned());
    subscribe.extend(grants.subscribe_allow().iter().cloned());
}

impl Broker {
    pub(in super::super::super) async fn creator_codec(&self) -> Option<super::super::super::history::Codec> {
        let leases = self.leases.as_ref()?;
        Some(super::super::super::history::Codec::Leased(
            leases.creator_codec().await,
            leases.kms.clone(),
        ))
    }

    pub(crate) async fn start() -> Self {
        Self::with_review_input(false).await
    }

    pub(super) async fn with_review_input(enabled: bool) -> Self {
        let service = KeyPair::new_user();
        let owner = KeyPair::new_user();
        let account_id = KeyPair::new_account().public_key();
        let host = KeyPair::new_user();
        let relay = KeyPair::new_user();
        let launch_issuer = KeyPair::new_user();
        let primary_issuer = KeyPair::new_user();
        let scheduler_issuer = KeyPair::new_user();
        let exit_observer_issuer = KeyPair::new_user();
        let source_issuer = KeyPair::new_user();
        let turn_issuer = KeyPair::new_user();
        let approval_reader = KeyPair::new_user();
        let plan_reader = KeyPair::new_user();
        let tenant = TenantAccount::parse(&account_id).expect("fixture broker tenant");
        let launch_grants = approval_grants(&tenant, ApprovalRole::Launch);
        let primary_grants = approval_grants(&tenant, ApprovalRole::Primary);
        let scheduler_grants = approval_grants(&tenant, ApprovalRole::Scheduler);
        let exit_observer_grants = approval_grants(&tenant, ApprovalRole::ExitObserver);
        let source_grants = approval_grants(&tenant, ApprovalRole::Source);
        let turn_grants = approval_grants(&tenant, ApprovalRole::Turn);
        let reader_grants = approval_grants(&tenant, ApprovalRole::ReadOnly);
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
                        "deny": host_denied_publishes(),
                    },
                    "subscribe": {
                        "allow": [">"],
                        "deny": ["fixture.team.registry.>", "fixture.team.configurations.>", "_INBOX.*.approvals.>", "*.model-access.approvals.>", "*.model_access.v1.sender_recovery.>"]
                    },
                }
            }),
            json!({
                "nkey": plan_reader.public_key(),
                "permissions": plan_reader_permissions(),
            }),
            approval_user(&launch_issuer, &launch_grants),
            approval_user(&primary_issuer, &primary_grants),
            approval_user(&scheduler_issuer, &scheduler_grants),
            approval_user(&exit_observer_issuer, &exit_observer_grants),
            approval_user(&source_issuer, &source_grants),
            approval_user(&turn_issuer, &turn_grants),
            approval_user(&approval_reader, &reader_grants),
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

        let journals = journals::JournalUsers::provision(&tenant, &mut users);
        let configuration = format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {}}}",
            serde_json::to_string(&users).expect("broker authorization")
        );
        let server = TlsTestServer::start_with_configuration(&configuration).await;
        Self {
            leases: None,
            server,
            account_id,
            service,
            owner,
            host,
            relay,
            launch_issuer,
            primary_issuer,
            scheduler_issuer,
            exit_observer_issuer,
            source_issuer,
            turn_issuer,
            approval_reader,
            plan_reader,
            journals,
            agents,
            responders,
        }
    }

    pub(in super::super) async fn relay(&self) -> async_nats::Client {
        self.connect(&self.relay, None).await
    }

    pub(crate) async fn service(&self) -> async_nats::Client {
        self.connect(&self.service, None).await
    }

    fn approval_tenant(&self) -> TenantAccount {
        TenantAccount::parse(&self.account_id).expect("fixture broker tenant")
    }

    /// Least-privilege JetStream client that may grant launch-role attempt approvals.
    pub(super) async fn launch_issuer(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::Launch)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.launch_issuer, Some(inbox)).await)
    }

    /// Least-privilege JetStream client that may grant primary-role attempt approvals.
    pub(super) async fn primary_issuer(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::Primary)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.primary_issuer, Some(inbox)).await)
    }

    /// Least-privilege JetStream client that may grant scheduler-role attempt approvals.
    pub(in super::super::super) async fn scheduler(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::Scheduler)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.scheduler_issuer, Some(inbox)).await)
    }

    /// Least-privilege JetStream client that may grant exit-observer attempt approvals.
    pub(in super::super::super) async fn exit_observer(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::ExitObserver)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.exit_observer_issuer, Some(inbox)).await)
    }

    pub(in super::super::super) async fn source_issuer(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::Source)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.source_issuer, Some(inbox)).await)
    }

    /// Least-privilege JetStream client that may grant managed-turn approvals.
    pub(in super::super::super) async fn turn_issuer(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::Turn)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.turn_issuer, Some(inbox)).await)
    }

    /// Least-privilege JetStream client that may inspect attempt-approval history only.
    pub(in super::super::super) async fn approval_reader(&self) -> async_nats::jetstream::Context {
        let inbox = approval_grants(&self.approval_tenant(), ApprovalRole::ReadOnly)
            .inbox_prefix()
            .to_owned();
        async_nats::jetstream::new(self.connect(&self.approval_reader, Some(inbox)).await)
    }

    pub(super) async fn plan_reader(&self) -> async_nats::jetstream::Context {
        async_nats::jetstream::new(self.connect(&self.plan_reader, Some("_INBOX.plan-reader".into())).await)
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
    pub(in super::super) fn owner_config(&self) -> NatsConfig {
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
