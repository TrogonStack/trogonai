//! Packaged Team host process with signed Console oversight for Ready pair tests.

#[path = "../../../../../../../../../teams/trogon-team-rpc/src/console/tests/handoff_tests/issuer.rs"]
mod issuer;

use std::{net::SocketAddr, process::Stdio, time::Duration};

use anyhow::{Result, anyhow, ensure};
use buffa::Message;
use rand_core::{OsRng, RngCore};
use reqwest::StatusCode;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};
use trogon_peer_nats::{
    PeerTenant,
    peer::{PeerJetStreamStore, PeerStorageBudget, PeerStoreConfig},
};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole};
use trogonai_proto::teams::{
    ControlHandoffRequest, ControlHandoffResponse, GetActivityRequest, GetActivityResponse, ProjectId, TeamId,
};
use zeroize::Zeroizing;

use self::issuer::Issuer;

mod review;

const ORIGIN: &str = "https://console.example";
const AUDIENCE: &str = "console";
const TENANT: &str = "demo";
const TEAM: &str = "checkout";
const ACTIVITY: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity";
const CONTROL: &str = "/trogonai.teams.v1alpha1.TeamCollaborationService/ControlHandoff";
const MAX_BYTES: &str = "16777216";

/// Running packaged Team host with a signed Project administrator.
pub(super) struct Host {
    process: Child,
    endpoint: SocketAddr,
    http: reqwest::Client,
    issuer: Issuer,
    vault: Zeroizing<String>,
    project: String,
}

impl Host {
    /// Activity can disappear as soon as the reviewer observes the reply ACK.
    /// Replay both protected Peer histories to verify the final receipts.
    pub(super) async fn verify_receipts(
        js: async_nats::jetstream::Context,
        reviewer: &str,
        original: &str,
        reply: &str,
    ) -> Result<()> {
        let config = PeerStoreConfig::new(PeerTenant::new(TENANT)?, PeerStorageBudget::new(MAX_BYTES.parse()?)?);
        let store = PeerJetStreamStore::open(js, &config).await?;
        let peers = store.enrolled(2).await?;
        ensure!(peers.len() == 2 && peers.iter().any(|peer| peer.as_str() == reviewer));
        for peer in peers {
            let history = store.history(&peer).await?;
            let state = history.state();
            let (received, sent) = if peer.as_str() == reviewer {
                (original, reply)
            } else {
                (reply, original)
            };
            ensure!(state.outbox.len() == 1 && state.outbox[0].message.message_id.as_deref() == Some(sent));
            ensure!(state.batches.len() == 1 && state.batches[0].message_ids.as_slice() == [received]);
            ensure!(state.batches[0].acknowledged_at.is_set());
        }
        Ok(())
    }

    /// Launch the packaged host against `js` for `project`.
    ///
    /// `command` must already carry NATS env and `kill_on_drop(true)`.
    pub(super) async fn start(command: Command, js: &async_nats::jetstream::Context, project: &str) -> Result<Self> {
        ensure!(!project.is_empty(), "a Project is required");
        let issuer = Issuer::start(project).await?;
        js.get_key_value(PROJECT_MEMBERSHIP_BUCKET)
            .await?
            .put(&issuer.membership_key(), ProjectRole::Administrator.as_str().into())
            .await?;

        let mut key = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *key);
        ensure!(*key != [0; 32], "invalid managed peer vault key");
        let vault = Zeroizing::new(hex::encode(key.as_slice()));

        drop(key);
        Self::launch(command, project, issuer, vault).await
    }

    /// Preserve only the independently supplied authority and vault material.
    /// Membership, delivery and the administrator's hold must survive in storage.
    pub(super) async fn replace(mut self, command: Command) -> Result<Self> {
        timeout(Duration::from_secs(10), self.process.kill()).await??;
        Self::launch(command, &self.project, self.issuer, self.vault).await
    }

    async fn launch(mut command: Command, project: &str, issuer: Issuer, vault: Zeroizing<String>) -> Result<Self> {
        let mut process = command
            .args([
                "--listen",
                "127.0.0.1:0",
                "--origin",
                ORIGIN,
                "--audience",
                AUDIENCE,
                "--issuer",
                &issuer.endpoint,
                "--tenant",
                TENANT,
                "--project",
                project,
                "--managed-peers",
                "--require-session-assignments",
                "--agent-stream",
                "TEAM_AGENT_REGISTRY",
                "--agent-prefix",
                "fixture.team.registry",
                "--agent-minimum-replicas",
                "1",
                "--max-bytes",
                MAX_BYTES,
            ])
            .env("TROGONAI_PEER_VAULT_KEY_HEX", vault.as_str())
            .env("TROGONAI_TEAM_OIDC_CA_PEM", &issuer.ca)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        drop(command);

        let output = process.stdout.take().ok_or_else(|| anyhow!("missing host stdout"))?;
        let mut stdout = BufReader::new(output).lines();
        let address = timeout(Duration::from_secs(25), stdout.next_line())
            .await??
            .ok_or_else(|| anyhow!("Team host exited before reporting its address"))?;
        let endpoint: SocketAddr = address.parse()?;
        ensure!(
            endpoint.ip().is_loopback() && endpoint.port() != 0,
            "unexpected host address"
        );
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            process,
            endpoint,
            http,
            issuer,
            vault,
            project: project.to_owned(),
        })
    }

    pub(super) async fn activity(&self) -> Result<GetActivityResponse> {
        let body = self
            .post(
                ACTIVITY,
                GetActivityRequest {
                    before_handoff_id: None,
                    project_id: ProjectId {
                        value: self.project.clone(),
                    }
                    .into(),
                    team_id: TeamId {
                        value: Some(TEAM.into()),
                    }
                    .into(),
                },
                StatusCode::OK,
            )
            .await?;
        Ok(GetActivityResponse::decode_from_slice(&body)?)
    }

    pub(super) async fn control(&self, id: &str, action: &str, revision: u64) -> Result<()> {
        let change = ControlHandoffRequest {
            project_id: ProjectId {
                value: self.project.clone(),
            }
            .into(),
            team_id: TeamId {
                value: Some(TEAM.into()),
            }
            .into(),
            handoff_id: Some(id.into()),
            action: Some(action.into()),
            expected_revision: Some(revision),
            request_id: Some(format!("host-{action}")),
            reason: Some("Check assignment before delivery".into()),
        };
        let body = self.post(CONTROL, change, StatusCode::OK).await?;
        let result = ControlHandoffResponse::decode_from_slice(&body)?;
        ensure!(
            result.entry.revision == Some(revision + 1),
            "unexpected control revision"
        );
        Ok(())
    }

    /// Stop the host process and release the issuer fixture.
    pub(super) async fn stop(mut self) -> Result<()> {
        timeout(Duration::from_secs(10), self.process.kill()).await??;
        Ok(())
    }

    async fn post(&self, path: &str, body: impl Message, expected: StatusCode) -> Result<Vec<u8>> {
        let response = self.request(path, body).await?;
        ensure!(response.status() == expected, "host returned {}", response.status());
        Ok(response.bytes().await?.to_vec())
    }

    async fn request(&self, path: &str, body: impl Message) -> Result<reqwest::Response> {
        let response = self
            .http
            .post(format!("http://{}{path}", self.endpoint))
            .headers(self.issuer.headers.clone())
            .header(reqwest::header::ORIGIN, ORIGIN)
            .header(reqwest::header::CONTENT_TYPE, "application/proto")
            .header("connect-protocol-version", "1")
            .body(body.encode_to_vec())
            .send()
            .await?;
        if response.status() == StatusCode::OK {
            ensure!(
                response
                    .headers()
                    .get(reqwest::header::CACHE_CONTROL)
                    .map(|v| v.as_bytes())
                    == Some(b"no-store"),
                "missing no-store cache control"
            );
        }
        Ok(response)
    }
}
