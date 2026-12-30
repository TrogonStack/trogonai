use anyhow::Result;
use async_nats::ServerError;
use nkeys::KeyPair;
use serde_json::json;
use tokio::sync::mpsc::{self, Receiver};
use trogon_nats::{NKeySeed, NatsAuth, test_support::TlsTestServer};
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerPermissions, PeerPrincipal, PeerRequestTimeout, PeerRequester,
    PeerRequesterConfig, PeerRpcClient, PeerTenant,
};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::super::grants_tests::{
    authorization_users, caller_user, packaged_grants, render_grant_block, render_permissions, service_user,
};

pub(super) enum ReviewerGrants {
    SignedInput,
    OnDemandInput,
    PrivateRole,
}

pub(super) struct Broker {
    server: TlsTestServer,
    service: KeyPair,
    agents: Vec<(String, KeyPair)>,
    /// Read-only inventory identity for packaged `approved-post`. Absent unless
    /// [`Self::tool_reviewer`] built this broker.
    tool_reader: Option<KeyPair>,
}

fn account() -> Result<PeerAccount> {
    Ok(PeerAccount::TenantAccount {
        tenant: PeerTenant::new("demo")?,
    })
}

fn acp_prefix(caller: &str) -> &'static str {
    match caller {
        "remy" => "checkout_reviewer",
        "sage" => "checkout_sage",
        _ => "checkout_lead",
    }
}

impl Broker {
    pub async fn start() -> Result<Self> {
        Self::start_with(&["quinn", "remy"], None).await
    }

    /// Opt-in three-agent broker. Default [`Self::start`] stays two-agent.
    pub async fn with_sage() -> Result<Self> {
        Self::start_with(&["quinn", "remy", "sage"], None).await
    }

    pub async fn private_reviewer() -> Result<Self> {
        Self::start_with(&["quinn", "remy"], Some("remy")).await
    }

    /// Keep the worker, sender and ACP responder on three distinct connections.
    pub async fn packaged_review_grants(profile: ReviewerGrants) -> Result<Option<(Self, async_nats::Client)>> {
        let Some(program) = packaged_grants()? else {
            return Ok(None);
        };
        let service = KeyPair::new_user();
        let lead = KeyPair::new_user();
        let reviewer = KeyPair::new_user();
        let quinn = render_grant_block(&program, "quinn", "conn", &["peer"]).await?;
        let responder = KeyPair::new_user();
        let assignment = ["--acp-prefix", "checkout_reviewer", "--acp-session", "session-remy"];
        let mut worker = vec![
            "--tenant",
            "demo",
            "--caller",
            "remy",
            "--connection",
            "conn",
            "--grant",
            "peer",
            "--grant",
            match profile {
                ReviewerGrants::SignedInput | ReviewerGrants::OnDemandInput => "input",
                ReviewerGrants::PrivateRole => "private-role",
            },
            "--grant",
            "acp-client",
        ];
        worker.extend(assignment);
        let mut agent = vec!["--tenant", "demo", "--grant", "acp-responder"];
        agent.extend(assignment);
        if matches!(profile, ReviewerGrants::OnDemandInput) {
            worker.push("--acp-replies");
            agent.push("--acp-elicitation");
        }
        let remy = render_permissions(&program, &worker).await?;
        let permissions = render_permissions(&program, &agent).await?;
        let users = json!([
            service_user(&service),
            caller_user(&lead, quinn),
            caller_user(&reviewer, remy),
            caller_user(&responder, permissions),
        ]);
        let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;
        let broker = Self {
            server,
            service,
            agents: vec![("quinn".into(), lead), ("remy".into(), reviewer)],
            tool_reader: None,
        };
        let client = broker
            .options(&responder)
            .await?
            .custom_inbox_prefix("_INBOX.demo.acp:responder.checkout_reviewer")
            .connect(broker.server.address())
            .await?;
        Ok(Some((broker, client)))
    }

    /// Packaged `run-post`: peer/channel/tool grants, restricted ACP responder, and
    /// a read-only operations inventory identity. No Decide or unrelated services.
    pub async fn packaged_run_post_grants()
    -> Result<Option<(Self, async_nats::Client, trogon_team_rpc::ChannelRpcClient)>> {
        let Some(program) = packaged_grants()? else {
            return Ok(None);
        };
        let service = KeyPair::new_user();
        let lead = KeyPair::new_user();
        let reviewer = KeyPair::new_user();
        let responder = KeyPair::new_user();
        let reader = KeyPair::new_user();
        let member = KeyPair::new_user();
        let membership = render_grant_block(&program, "remy", "member", &["channel"]).await?;
        let quinn = render_permissions(
            &program,
            &[
                "--tenant",
                "demo",
                "--caller",
                "quinn",
                "--connection",
                "conn",
                "--grant",
                "peer",
                "--grant",
                "channel",
                "--grant",
                "acp-client",
                "--acp-prefix",
                "checkout_lead",
                "--acp-session",
                "session-quinn",
            ],
        )
        .await?;
        let remy = render_permissions(
            &program,
            &[
                "--tenant",
                "demo",
                "--caller",
                "remy",
                "--connection",
                "conn",
                "--grant",
                "peer",
                "--grant",
                "channel-post",
                "--grant",
                "tool-permission",
                "--grant",
                "acp-client",
                "--acp-prefix",
                "checkout_reviewer",
                "--acp-session",
                "session-remy",
                "--acp-replies",
            ],
        )
        .await?;
        let agent = render_permissions(
            &program,
            &[
                "--tenant",
                "demo",
                "--grant",
                "acp-responder",
                "--acp-prefix",
                "checkout_reviewer",
                "--acp-session",
                "session-remy",
                "--acp-elicitation",
            ],
        )
        .await?;
        let users = json!([
            service_user(&service),
            caller_user(&lead, quinn),
            caller_user(&reviewer, remy),
            caller_user(&member, membership),
            caller_user(&responder, agent),
            {
                "nkey": reader.public_key(),
                "permissions": {
                    "publish": [
                        "$JS.API.INFO",
                        "$JS.API.STREAM.INFO.KV_TEAM_TOOL_OPERATIONS",
                        "$JS.API.STREAM.MSG.GET.KV_TEAM_TOOL_OPERATIONS",
                    ],
                    "subscribe": ["_INBOX.team_tool_reader.>"]
                }
            },
        ]);
        let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;
        let broker = Self {
            server,
            service,
            agents: vec![("quinn".into(), lead), ("remy".into(), reviewer)],
            tool_reader: Some(reader),
        };
        let client = broker
            .options(&responder)
            .await?
            .custom_inbox_prefix("_INBOX.demo.acp:responder.checkout_reviewer")
            .connect(broker.server.address())
            .await?;
        let membership = broker
            .options(&member)
            .await?
            .custom_inbox_prefix("_INBOX.demo.remy.member")
            .connect(broker.server.address())
            .await?;
        let config = PeerRequesterConfig::new(
            account()?,
            PeerCaller::new("remy")?,
            PeerConnectionId::new("member")?,
            PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
        );
        Ok(Some((
            broker,
            client,
            trogon_team_rpc::ChannelRpcClient::new(membership, config),
        )))
    }

    pub(super) async fn start_with(names: &[&str], private_worker: Option<&str>) -> Result<Self> {
        Self::with_workers(names, private_worker, None).await
    }
    pub async fn tool_reviewer() -> Result<Self> {
        Self::with_workers(&["quinn", "remy"], None, Some("remy")).await
    }
    pub async fn tool_client(&self, caller: &str) -> Result<trogon_team_rpc::ToolPermissionRpcClient> {
        let (client, config) = self.requester(caller).await?;
        Ok(trogon_team_rpc::ToolPermissionRpcClient::new(client, config))
    }
    async fn with_workers(names: &[&str], private_worker: Option<&str>, tool_worker: Option<&str>) -> Result<Self> {
        let service = KeyPair::new_user();
        let agents: Vec<_> = names
            .iter()
            .map(|name| ((*name).to_owned(), KeyPair::new_user()))
            .collect();
        let mut users = vec![json!({"nkey": service.public_key(), "permissions":{"publish":[">"], "subscribe":[">"]}})];
        for (caller, key) in &agents {
            let principal = PeerPrincipal::new(PeerTenant::new("demo")?, PeerCaller::new(caller)?);
            let grants = PeerPermissions::for_connection(&account()?, &principal, &PeerConnectionId::new("conn")?)?;
            let mut publish = grants.publish_allow().to_vec();
            publish.extend(trogon_team_rpc::channel_publish_subjects(&account()?, &principal)?);
            if private_worker == Some(caller.as_str()) {
                publish.extend(trogon_team_rpc::private_role_publish_subjects(&account()?, &principal)?);
            } else {
                publish.extend(trogon_team_rpc::input_publish_subjects(&account()?, &principal)?);
                publish.extend(trogon_team_rpc::work_publish_subjects(&account()?, &principal)?);
            }
            if tool_worker == Some(caller.as_str()) {
                publish.extend(trogon_team_rpc::tool_permission_publish_subjects(
                    &account()?,
                    &principal,
                )?);
            }
            publish.extend(trogon_team_rpc::job_publish_subjects(&account()?, &principal)?);
            let mut subscribe = grants.subscribe_allow().to_vec();
            let prefix = acp_prefix(caller);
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
            users.push(json!({"nkey":key.public_key(), "permissions":{
                "publish":publish, "subscribe":subscribe
            }}));
        }
        // Packaged approved-post opens TEAM_TOOL_OPERATIONS on a dedicated identity.
        // Read-only JetStream subjects only; never service `>` and never `$KV...` writes.
        let tool_reader = if tool_worker.is_some() {
            let reader = KeyPair::new_user();
            users.push(json!({
                "nkey": reader.public_key(),
                "permissions": {
                    "publish": [
                        "$JS.API.INFO",
                        "$JS.API.STREAM.INFO.KV_TEAM_TOOL_OPERATIONS",
                        "$JS.API.STREAM.MSG.GET.KV_TEAM_TOOL_OPERATIONS",
                    ],
                    "subscribe": ["_INBOX.team_tool_reader.>"]
                }
            }));
            Some(reader)
        } else {
            None
        };
        let configuration = format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {}}}",
            serde_json::to_string(&users)?
        );
        let server = TlsTestServer::start_with_configuration(&configuration).await;
        Ok(Self {
            server,
            service,
            agents,
            tool_reader,
        })
    }
    async fn options(&self, key: &KeyPair) -> Result<async_nats::ConnectOptions> {
        let seed = NKeySeed::parse(&key.seed()?).ok_or_else(|| anyhow::anyhow!("invalid credential"))?;
        let options = self
            .server
            .connect_options(NatsAuth::NKey(seed))
            .await
            .map_err(|_| anyhow::anyhow!("TLS setup failed"))?;
        let options = if let Some((caller, _)) = self
            .agents
            .iter()
            .find(|(_, agent)| agent.public_key() == key.public_key())
        {
            options.custom_inbox_prefix(format!("_INBOX.demo.{caller}.conn"))
        } else {
            options
        };
        Ok(options)
    }
    async fn connect(&self, key: &KeyPair) -> Result<async_nats::Client> {
        let client = self.options(key).await?.connect(self.server.address()).await?;
        assert!(client.server_info().tls_required);
        Ok(client)
    }
    pub async fn worker_with_errors(&self, caller: &str) -> Result<(async_nats::Client, Receiver<ServerError>)> {
        let (_, key) = self
            .agents
            .iter()
            .find(|(name, _)| name == caller)
            .ok_or_else(|| anyhow::anyhow!("unknown test caller"))?;
        let (send, errors) = mpsc::channel(8);
        let client = self
            .options(key)
            .await?
            .event_callback(move |event| {
                if let async_nats::Event::ServerError(error) = event {
                    let _ = send.try_send(error);
                }
                std::future::ready(())
            })
            .connect(self.server.address())
            .await?;
        assert!(client.server_info().tls_required);
        Ok((client, errors))
    }

    pub async fn lead(&self) -> Result<async_nats::Client> {
        self.connect(&self.agents[0].1).await
    }
    pub async fn reviewer(&self) -> Result<async_nats::Client> {
        self.connect(&self.agents[1].1).await
    }
    pub async fn sage(&self) -> Result<async_nats::Client> {
        let (_, key) = self
            .agents
            .iter()
            .find(|(name, _)| name == "sage")
            .ok_or_else(|| anyhow::anyhow!("sage is not in this broker"))?;
        self.connect(key).await
    }
    fn process(&self, name: &str, executable: &str) -> Result<Option<tokio::process::Command>> {
        let Some(path) = SystemEnv.var_os(executable) else {
            // Cargo unit tests do not receive sibling binaries. Bazel supplies
            // the packaged worker as an explicit test dependency.
            anyhow::ensure!(
                SystemEnv.var_os("TEST_SRCDIR").is_none(),
                "missing packaged executable in Bazel runfiles"
            );
            return Ok(None);
        };
        let (_, key) = self
            .agents
            .iter()
            .find(|(id, _)| id == name)
            .ok_or_else(|| anyhow::anyhow!("missing broker principal"))?;
        let mut command = tokio::process::Command::new(path);
        command
            .env_clear()
            .envs(
                SystemEnv
                    .var_os("LLVM_PROFILE_FILE")
                    .map(|profile| ("LLVM_PROFILE_FILE", profile)),
            )
            .env("NATS_CA", self.server.ca())
            .env("NATS_URL", self.server.address())
            .env("NATS_NKEY", key.seed()?)
            .args(["--tenant", "demo", "--caller", name, "--connection", "conn"])
            .kill_on_drop(true);
        Ok(Some(command))
    }

    pub fn host_process(&self) -> Result<Option<tokio::process::Command>> {
        let Some(path) = SystemEnv.var_os("TROGONAI_TEAM_TEST_HOST") else {
            anyhow::ensure!(SystemEnv.var_os("TEST_SRCDIR").is_none(), "missing packaged Team host");
            return Ok(None);
        };
        let mut command = tokio::process::Command::new(path);
        command
            .env_clear()
            .envs(
                SystemEnv
                    .var_os("LLVM_PROFILE_FILE")
                    .map(|value| ("LLVM_PROFILE_FILE", value)),
            )
            .env("NATS_CA", self.server.ca())
            .env("NATS_URL", self.server.address())
            .env("NATS_NKEY", self.service.seed()?)
            .kill_on_drop(true);
        Ok(Some(command))
    }

    pub fn peer_process(&self, name: &str) -> Result<Option<tokio::process::Command>> {
        let Some(mut command) = self.process(name, "TROGONAI_TEAM_TEST_PEER")? else {
            return Ok(None);
        };
        command
            .args(["--collaboration", "checkout"])
            .arg("--installation")
            .arg(format!("installation-{name}"))
            .arg("--session")
            .arg(format!("session-{name}"));
        Ok(Some(command))
    }

    fn team_process(&self, name: &str, executable: &str) -> Result<Option<tokio::process::Command>> {
        let Some(mut command) = self.process(name, executable)? else {
            return Ok(None);
        };
        command.args(["--project", "shop", "--team", "checkout"]);
        Ok(Some(command))
    }

    pub fn work_process(&self, name: &str) -> Result<Option<tokio::process::Command>> {
        self.team_process(name, "TROGONAI_TEAM_TEST_WORK")
    }

    pub fn channel_process(&self, name: &str) -> Result<Option<tokio::process::Command>> {
        let Some(mut command) = self.team_process(name, "TROGONAI_TEAM_TEST_CHANNEL")? else {
            return Ok(None);
        };
        self.attach_operations_reader(&mut command)?;
        Ok(Some(command))
    }

    pub fn attach_operations_reader(&self, command: &mut tokio::process::Command) -> Result<()> {
        if let Some(reader) = &self.tool_reader {
            // Same ephemeral TLS broker, dedicated read-only nkey. Seeds stay in
            // process env only; never printed or written to disk.
            command
                .env("TEAM_OPERATIONS_NATS_URL", format!("nats://{}", self.server.address()))
                .env("TEAM_OPERATIONS_NATS_CA", self.server.ca())
                .env("TEAM_OPERATIONS_NATS_NKEY", reader.seed()?);
        }
        Ok(())
    }

    pub async fn service(&self) -> Result<async_nats::Client> {
        self.connect(&self.service).await
    }
    async fn requester(&self, caller: &str) -> Result<(async_nats::Client, PeerRequesterConfig)> {
        let (_, key) = self
            .agents
            .iter()
            .find(|(name, _)| name == caller)
            .ok_or_else(|| anyhow::anyhow!("unknown peer"))?;
        let config = PeerRequesterConfig::new(
            account()?,
            PeerCaller::new(caller)?,
            PeerConnectionId::new("conn")?,
            PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
        );
        Ok((self.connect(key).await?, config))
    }
    pub async fn channels(&self, caller: &str) -> Result<trogon_team_rpc::ChannelRpcClient> {
        let (client, config) = self.requester(caller).await?;
        Ok(trogon_team_rpc::ChannelRpcClient::new(client, config))
    }
    pub async fn work(&self, caller: &str) -> Result<trogon_team_rpc::WorkRpcClient> {
        let (client, config) = self.requester(caller).await?;
        Ok(trogon_team_rpc::WorkRpcClient::new(client, config))
    }
    pub async fn jobs(&self, caller: &str) -> Result<trogon_team_rpc::JobRpcClient> {
        let (client, config) = self.requester(caller).await?;
        Ok(trogon_team_rpc::JobRpcClient::new(client, config))
    }
    pub async fn rpc(&self, caller: &str) -> Result<PeerRpcClient> {
        let (client, config) = self.requester(caller).await?;
        Ok(PeerRpcClient::new(
            PeerRequester::new(client, config),
            grpc_nats_micro::ContentType::Protobuf,
        ))
    }
}
