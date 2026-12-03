use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use trogon_std::env::{ReadEnv, SystemEnv};
use ulid::Ulid;

use super::{Gateway, Store, TestAuthority, common};

pub(super) struct NativeMount {
    server: JoinHandle<std::io::Result<()>>,
    pub(super) url: String,
    pub(super) mutate: String,
}

impl NativeMount {
    pub(super) async fn open(broker: &common::Server, auth: Arc<TestAuthority>, board: &str) -> Result<Self> {
        let gateway = Gateway {
            store: Store::open(broker.jetstream().await).await?,
            auth,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let url = format!("{endpoint}/compat/vercel");
        let router = gateway.router_with_vercel_reads(board, url.parse()?, "adapter-inbox")?;
        Ok(Self {
            server: tokio::spawn(async move { axum::serve(listener, router).await }),
            url,
            mutate: format!("{endpoint}/v1/boards/{board}:mutate"),
        })
    }
}

impl Drop for NativeMount {
    fn drop(&mut self) {
        self.server.abort();
    }
}

enum Phase {
    Retry,
    Complete,
    Revoked,
}

impl Phase {
    fn name(&self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Complete => "complete",
            Self::Revoked => "revoked",
        }
    }
}

struct Fixture {
    auth: Arc<TestAuthority>,
    http: Client,
    hosting: PathBuf,
    package: PathBuf,
    channel: String,
    key: String,
    external_channel: String,
    external_thread: String,
}

impl Fixture {
    async fn mutate(&self, mount: &NativeMount, body: Value) -> Result<()> {
        accepted(self.http.post(&mount.mutate).bearer_auth(&self.auth.owner).json(&body)).await?;
        Ok(())
    }

    async fn root(&self, mount: &NativeMount) -> Result<String> {
        self.mutate(mount, json!({"createName":"Hosted connector fixture"}))
            .await?;
        self.mutate(mount, json!({"createChannel":self.channel})).await?;
        for (id, grantee, permissions) in [
            (
                "hosted-inbox-manager",
                json!({"person":"owner"}),
                vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
            ),
            (
                "hosted-inbox-workload",
                json!({"workload":"machine"}),
                vec!["PERMISSION_READ", "PERMISSION_POST"],
            ),
        ] {
            self.mutate(
                mount,
                json!({"grant":{
                    "id":id,"pattern":self.channel,"grantee":grantee,"permissions":permissions
                }}),
            )
            .await?;
        }
        self.mutate(mount, self.opt_in(true)).await?;
        let imported = accepted(
            self.http
                .post(format!("{}/sync/imports", mount.url))
                .bearer_auth(self.auth.machine_credential())
                .json(&json!({
                    "op":"post","channel":self.channel,"from":self.key,"id":"hosted-inbox-root",
                    "source":{"key":self.key,"channel":self.external_channel,"thread":self.external_thread},
                    "text":"Hosted inbox root","noSync":false,
                    "author":{"id":format!("{}:user:U0123ABC",self.key),"handle":"ada","name":"Ada",
                        "avatar":null,"isBot":false},
                    "origin":{"channel":self.external_channel,"thread":self.external_thread,
                        "message":"1730000000.000001","subthread":null,"context":null}
                })),
        )
        .await?;
        accepted(
            self.http
                .post(format!("{}/watchers", mount.url))
                .bearer_auth(self.auth.machine_credential())
                .json(&json!({"watch":{},"sync":[{"key":self.key,"platform":"slack"}]})),
        )
        .await?;
        Ok(imported["message"].as_str().context("linked root ID")?.to_owned())
    }

    fn opt_in(&self, enabled: bool) -> Value {
        json!({"setConnectorSync":{
            "channel":self.channel,"workloadId":"machine","key":self.key,"enabled":enabled
        }})
    }

    async fn push(&self, mount: &NativeMount, id: &str, message: &str) -> Result<()> {
        accepted(
            self.http
                .post(format!("{}/inbox/{}", mount.url, self.key))
                .bearer_auth(self.auth.machine_credential())
                .json(&json!({"events":[{"id":id,"event":{
                    "kind":"message","channel":self.external_channel,"thread":self.external_thread,
                    "subthread":null,"message":message,"isRoot":false,"text":"Mounted Slack reply",
                    "context":null,"author":{"id":format!("{}:user:U0456DEF",self.key),
                        "handle":"bill","name":"Bill","avatar":null,"isBot":false}
                },"raw":{"marker":"hosted-inbox"}}]})),
        )
        .await?;
        Ok(())
    }

    async fn replies(&self, mount: &NativeMount, root: &str) -> Result<Vec<Value>> {
        let read = accepted(
            self.http
                .get(format!("{}/messages/{root}", mount.url))
                .bearer_auth(&self.auth.owner),
        )
        .await?;
        Ok(read["replies"].as_array().context("native thread replies")?.clone())
    }

    async fn run(&self, mount: &NativeMount, phase: Phase, inbox_id: &str, message_id: &str) -> Result<()> {
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::new("node")
                .args([
                    "--input-type=module",
                    "--eval",
                    include_str!("trogonai_sync_backend.mjs"),
                ])
                .arg(&self.hosting)
                .arg(&self.package)
                .arg(phase.name())
                .env("BOARD_ADAPTER_TEST_URL", &mount.url)
                .env("BOARD_ADAPTER_TEST_TOKEN", self.auth.machine_credential())
                .env("BOARD_ADAPTER_TEST_CHANNEL", &self.channel)
                .env("BOARD_ADAPTER_TEST_KEY", &self.key)
                .env("BOARD_ADAPTER_TEST_INBOX_ID", inbox_id)
                .env("BOARD_ADAPTER_TEST_MESSAGE_ID", message_id)
                .env_remove("BOARD_URL")
                .env_remove("BOARD_TOKEN")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("hosted connector worker did not finish")??;
        let stderr = String::from_utf8_lossy(&output.stderr)
            .replace(&self.auth.machine_credential(), "[credential]")
            .replace(&self.auth.owner, "[credential]")
            .replace(&self.auth.observer, "[credential]");
        ensure!(
            output.status.success(),
            "hosted connector {} failed: {stderr}",
            phase.name()
        );
        Ok(())
    }
}

pub(super) async fn accepted(request: RequestBuilder) -> Result<Value> {
    Ok(request.send().await?.error_for_status()?.json().await?)
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_hosted_connector_preserves_writes_and_acknowledgments_across_restart() -> Result<()> {
    let fixture = Fixture {
        auth: Arc::new(TestAuthority {
            owner: Ulid::new().to_string(),
            observer: Ulid::new().to_string(),
        }),
        http: Client::new(),
        hosting: PathBuf::from(
            SystemEnv
                .var_os("BOARD_TEST_HOSTING_PACKAGE")
                .context("set BOARD_TEST_HOSTING_PACKAGE")?,
        )
        .canonicalize()?,
        package: PathBuf::from(
            SystemEnv
                .var_os("BOARD_TEST_VERCEL_PACKAGE")
                .context("set BOARD_TEST_VERCEL_PACKAGE")?,
        )
        .canonicalize()?,
        channel: "support/hosted-inbox".into(),
        key: "hosted-inbox".into(),
        external_channel: "hosted-inbox:C0123ABC".into(),
        external_thread: "hosted-inbox:C0123ABC:1730000000.000001".into(),
    };
    let board = format!("brd-{}", Ulid::new().to_string().to_ascii_lowercase());
    let broker = common::Server::start().await;
    let mount = NativeMount::open(&broker, fixture.auth.clone(), &board).await?;
    let root = fixture.root(&mount).await?;
    fixture.push(&mount, "hosted-event", "1730000000.000002").await?;
    let history = accepted(
        fixture
            .http
            .get(format!("{}/inbox/{}", mount.url, fixture.key))
            .bearer_auth(fixture.auth.machine_credential()),
    )
    .await?;
    let inbox_id = history["events"][0]["id"].as_str().context("durable inbox ID")?;
    fixture.run(&mount, Phase::Retry, inbox_id, "").await?;
    let first = fixture.replies(&mount, &root).await?;
    ensure!(first.len() == 1, "first callback must commit one reply");
    let reply_id = first[0]["id"].as_str().context("native reply ID")?.to_owned();
    ensure!(
        first[0]["by"]["principal"] == "machine",
        "callback must use its connector workload"
    );
    ensure!(
        first[0]["text"] == "Mounted Slack reply",
        "callback must import the queued text"
    );
    drop(mount);

    let broker = broker.restart().await;
    let mount = NativeMount::open(&broker, fixture.auth.clone(), &board).await?;
    fixture.run(&mount, Phase::Complete, inbox_id, &reply_id).await?;
    ensure!(
        fixture.replies(&mount, &root).await? == first,
        "replayed callback must preserve one native reply"
    );
    drop(mount);

    let broker = broker.restart().await;
    let mount = NativeMount::open(&broker, fixture.auth.clone(), &board).await?;
    let next = accepted(
        fixture
            .http
            .get(format!("{}/inbox/{}/next", mount.url, fixture.key))
            .bearer_auth(fixture.auth.machine_credential()),
    )
    .await?;
    ensure!(
        next["items"] == json!([]),
        "successful acknowledgment must survive reopening"
    );
    fixture.push(&mount, "revoked-event", "1730000000.000003").await?;
    fixture.mutate(&mount, fixture.opt_in(false)).await?;
    fixture.run(&mount, Phase::Revoked, inbox_id, &reply_id).await?;
    let refused = fixture
        .http
        .get(format!("{}/inbox/{}/next", mount.url, fixture.key))
        .bearer_auth(fixture.auth.machine_credential())
        .send()
        .await?;
    ensure!(
        refused.status() == StatusCode::FORBIDDEN,
        "revoked connector must not lease accepted work"
    );
    ensure!(
        fixture.replies(&mount, &root).await? == first,
        "revoked work must not become a Board reply"
    );
    Ok(())
}
