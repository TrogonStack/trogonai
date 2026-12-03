use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use reqwest::Client;
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};
use ulid::Ulid;

use super::{
    TestAuthority, common,
    trogonai_sync_backend_tests::{NativeMount, accepted},
};

struct Bridge {
    auth: Arc<TestAuthority>,
    http: Client,
    hosting: PathBuf,
    package: PathBuf,
    channel: String,
    key: String,
    external: String,
    root_thread: String,
    reply_thread: String,
}

impl Bridge {
    async fn setup(&self, mount: &NativeMount) -> Result<()> {
        self.mutate(mount, json!({"createName":"Source-bound hosted fixture"}))
            .await?;
        self.mutate(mount, json!({"createChannel":self.channel})).await?;
        for (id, grantee, permissions) in [
            (
                "source-owner",
                json!({"person":"owner"}),
                vec!["PERMISSION_READ", "PERMISSION_MANAGE"],
            ),
            (
                "source-workload",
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
        self.mutate(
            mount,
            json!({"setConnectorSync":{
                "channel":self.channel,"workloadId":"machine","key":self.key,"enabled":true
            }}),
        )
        .await?;
        self.mutate(
            mount,
            json!({"setConnectorSource":{"bind":{
                "channel":self.channel,"workloadId":"machine","key":self.key,"externalChannel":self.external
            }}}),
        )
        .await?;
        accepted(
            self.http
                .post(format!("{}/watchers", mount.url))
                .bearer_auth(self.auth.machine_credential())
                .json(&json!({"watch":{},"sync":[{"key":self.key,"platform":"slack"}]})),
        )
        .await?;
        Ok(())
    }

    async fn mutate(&self, mount: &NativeMount, body: Value) -> Result<()> {
        accepted(self.http.post(&mount.mutate).bearer_auth(&self.auth.owner).json(&body)).await?;
        Ok(())
    }

    fn event(&self, thread: &str, message: &str, text: &str, is_root: bool) -> Value {
        json!({"id":message,"event":{
            "kind":"message","channel":self.external,"thread":thread,"subthread":null,
            "message":message,"text":text,"isRoot":is_root,"context":null,
            "author":{"id":format!("{}:user:UREPLY",self.key),"handle":"reply","name":"Reply author",
                "avatar":null,"isBot":false}
        },"raw":{"marker":"source-intake"}})
    }

    async fn thread(&self, mount: &NativeMount, external: &str) -> Result<Value> {
        let found = accepted(
            self.http
                .get(format!("{}/sync/find", mount.url))
                .bearer_auth(self.auth.machine_credential())
                .query(&[("thread", external)]),
        )
        .await?;
        let root = found["thread"].as_str().context("source-bound root ID")?;
        accepted(
            self.http
                .get(format!("{}/messages/{root}", mount.url))
                .bearer_auth(&self.auth.owner),
        )
        .await
    }

    async fn run(&self, mount: &NativeMount, phase: &str, events: &Value, expected: &Value) -> Result<()> {
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::new("node")
                .args([
                    "--input-type=module",
                    "--eval",
                    include_str!("trogonai_source_backend.mjs"),
                ])
                .arg(&self.hosting)
                .arg(&self.package)
                .arg(phase)
                .env("BOARD_ADAPTER_TEST_URL", &mount.url)
                .env("BOARD_ADAPTER_TEST_TOKEN", self.auth.machine_credential())
                .env("BOARD_ADAPTER_TEST_CHANNEL", &self.channel)
                .env("BOARD_ADAPTER_TEST_KEY", &self.key)
                .env("BOARD_ADAPTER_TEST_REPLY_THREAD", &self.reply_thread)
                .env("BOARD_ADAPTER_TEST_EVENTS", serde_json::to_string(events)?)
                .env("BOARD_ADAPTER_TEST_EXPECTED", serde_json::to_string(expected)?)
                .env_remove("BOARD_URL")
                .env_remove("BOARD_TOKEN")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("source-bound hosted worker did not finish")??;
        let stderr = String::from_utf8_lossy(&output.stderr)
            .replace(&self.auth.machine_credential(), "[credential]")
            .replace(&self.auth.owner, "[credential]")
            .replace(&self.auth.observer, "[credential]");
        ensure!(output.status.success(), "source-bound worker {phase} failed: {stderr}");
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_hosted_intake_creates_first_roots_and_materializes_first_seen_replies() -> Result<()> {
    let bridge = Bridge {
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
        channel: "support/hosted-source".into(),
        key: "hosted-source".into(),
        external: "hosted-source:C0123ABC".into(),
        root_thread: "hosted-source:C0123ABC:1730000000.000001".into(),
        reply_thread: "hosted-source:C0123ABC:1730000000.000002".into(),
    };
    let board = format!("brd-{}", Ulid::new().to_string().to_ascii_lowercase());
    let broker = common::Server::start().await;
    let mount = NativeMount::open(&broker, bridge.auth.clone(), &board).await?;
    bridge.setup(&mount).await?;
    let before = accepted(
        bridge
            .http
            .get(format!("{}/messages", mount.url))
            .bearer_auth(&bridge.auth.owner)
            .query(&[("channel", bridge.channel.as_str())]),
    )
    .await?;
    ensure!(
        before["messages"] == json!([]),
        "fixture must begin with no linked Board thread"
    );
    accepted(
        bridge
            .http
            .post(format!("{}/inbox/{}", mount.url, bridge.key))
            .bearer_auth(bridge.auth.machine_credential())
            .json(&json!({"events":[
                bridge.event(&bridge.root_thread,"1730000000.000001","Root from inbox",true),
                bridge.event(&bridge.reply_thread,"1730000000.000003","Reply arrived first",false)
            ]})),
    )
    .await?;
    let history = accepted(
        bridge
            .http
            .get(format!("{}/inbox/{}", mount.url, bridge.key))
            .bearer_auth(bridge.auth.machine_credential()),
    )
    .await?;
    let events = json!(
        history["events"]
            .as_array()
            .context("inbox history")?
            .iter()
            .map(|event| json!({"id":event["id"],"thread":event["event"]["thread"]}))
            .collect::<Vec<_>>()
    );
    bridge.run(&mount, "retry", &events, &json!([])).await?;
    let root = bridge.thread(&mount, &bridge.root_thread).await?;
    let reply = bridge.thread(&mount, &bridge.reply_thread).await?;
    ensure!(
        root["message"]["text"] == "Root from inbox" && root["replies"] == json!([]),
        "queued root must create its own native thread"
    );
    ensure!(
        reply["message"]["text"] == "Fetched root before reply",
        "first-seen reply must materialize the provider root"
    );
    ensure!(
        reply["message"]["by"]["profile"] == format!("{}:user:UFETCH", bridge.key),
        "fetched root must retain its distinct author"
    );
    ensure!(
        reply["replies"].as_array().is_some_and(|replies| replies.len() == 1)
            && reply["replies"][0]["text"] == "Reply arrived first",
        "queued reply must follow the fetched root exactly once"
    );
    let expected = json!([
        {"thread":bridge.root_thread,"root":root["message"]["id"],"message":root["message"]["id"]},
        {"thread":bridge.reply_thread,"root":reply["message"]["id"],"message":reply["replies"][0]["id"]}
    ]);
    drop(mount);
    let broker = broker.restart().await;
    let mount = NativeMount::open(&broker, bridge.auth.clone(), &board).await?;
    bridge.run(&mount, "complete", &events, &expected).await?;
    ensure!(
        bridge.thread(&mount, &bridge.root_thread).await? == root,
        "root replay must preserve its native ID and content"
    );
    ensure!(
        bridge.thread(&mount, &bridge.reply_thread).await? == reply,
        "reply replay must preserve both native message IDs"
    );
    drop(mount);
    let broker = broker.restart().await;
    let mount = NativeMount::open(&broker, bridge.auth.clone(), &board).await?;
    let next = accepted(
        bridge
            .http
            .get(format!("{}/inbox/{}/next", mount.url, bridge.key))
            .bearer_auth(bridge.auth.machine_credential()),
    )
    .await?;
    ensure!(
        next["items"] == json!([]),
        "acknowledgments must survive a second broker restart"
    );
    Ok(())
}
