//! Packaged `team-grants` channel blocks exercised on a real TLS broker.
//!
//! Bazel supplies `TROGONAI_TEAM_TEST_GRANTS`. Cargo unit tests skip when the
//! packaged binary is absent.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use async_nats::ServerError;
use futures::StreamExt;
use nkeys::KeyPair;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::mpsc::{self, Receiver};
use trogon_nats::{NKeySeed, NatsAuth, test_support::TlsTestServer};
use trogon_std::env::{ReadEnv, SystemEnv};

const DENIAL: Duration = Duration::from_secs(2);
const REPLY: Duration = Duration::from_secs(5);
const TENANT: &str = "demo";
const CALLER: &str = "sol";
const CONNECTION: &str = "c1";
const OWN_LIST: &str = "peer.v1.sol.TeamChannelService.ListChannels";
const OTHER_LIST: &str = "peer.v1.remy.TeamChannelService.ListChannels";
const ADMIN_CREATE: &str = "peer.v1.sol.TeamChannelService.CreateChannel";
const DIRECT_HISTORY: &str = "$JS.API.STREAM.MSG.GET.CHANNEL_HISTORY";
const OTHER_INBOX: &str = "_INBOX.demo.sol.c2.>";
const OWN_INBOX: &str = "_INBOX.demo.sol.c1";
const ACK: &[u8] = b"channel-ok";

fn packaged_grants() -> Result<Option<std::path::PathBuf>> {
    let Some(path) = SystemEnv.var_os("TROGONAI_TEAM_TEST_GRANTS") else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        ensure!(
            SystemEnv.var_os("TEST_SRCDIR").is_none(),
            "missing packaged team-grants"
        );
        return Ok(None);
    };
    Ok(Some(path.into()))
}

async fn render_channel_block(program: &std::path::Path) -> Result<Value> {
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(
            SystemEnv
                .var_os("LLVM_PROFILE_FILE")
                .map(|profile| ("LLVM_PROFILE_FILE", profile)),
        )
        .args([
            "--tenant",
            TENANT,
            "--caller",
            CALLER,
            "--connection",
            CONNECTION,
            "--grant",
            "channel",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = command.output().await?;
    ensure!(output.status.success(), "packaged team-grants failed");
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn connect(
    server: &TlsTestServer,
    key: &KeyPair,
    inbox: Option<&str>,
) -> Result<(async_nats::Client, Receiver<ServerError>)> {
    let seed = NKeySeed::parse(&key.seed()?).ok_or_else(|| anyhow!("invalid generated credential"))?;
    let (send, errors) = mpsc::channel(8);
    let mut options = server
        .connect_options(NatsAuth::NKey(seed))
        .await
        .map_err(|_| anyhow!("TLS setup failed"))?
        .event_callback(move |event| {
            if let async_nats::Event::ServerError(error) = event {
                let _ = send.try_send(error);
            }
            std::future::ready(())
        });
    if let Some(inbox) = inbox {
        options = options.custom_inbox_prefix(inbox.to_owned());
    }
    let client = options.connect(server.address()).await?;
    assert!(client.server_info().tls_required);
    Ok((client, errors))
}

async fn deny_publish(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) -> Result<()> {
    client.publish(subject.to_owned(), "probe".into()).await?;
    client.flush().await?;
    let error = tokio::time::timeout(DENIAL, errors.recv())
        .await
        .map_err(|_| anyhow!("permissions denial timed out for publish {subject}"))?
        .ok_or_else(|| anyhow!("missing permissions denial for publish {subject}"))?;
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
    Ok(())
}

async fn deny_subscribe(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) -> Result<()> {
    let _subscription = client.subscribe(subject.to_owned()).await?;
    client.flush().await?;
    let error = tokio::time::timeout(DENIAL, errors.recv())
        .await
        .map_err(|_| anyhow!("permissions denial timed out for subscribe {subject}"))?
        .ok_or_else(|| anyhow!("missing permissions denial for subscribe {subject}"))?;
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Subscription to {subject:?}"))
    );
    Ok(())
}

#[tokio::test]
async fn packaged_team_grants_channel_block_admits_own_publish_and_reply_over_tls() -> Result<()> {
    let Some(program) = packaged_grants()? else {
        return Ok(());
    };
    let permissions = render_channel_block(&program).await?;

    let service = KeyPair::new_user();
    let caller = KeyPair::new_user();
    let users = json!([
        {
            "nkey": service.public_key(),
            "permissions": { "publish": [">"], "subscribe": [">"] }
        },
        {
            "nkey": caller.public_key(),
            "permissions": permissions
        }
    ]);
    let configuration = format!("jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {users}}}");
    let server = TlsTestServer::start_with_configuration(&configuration).await;

    let (responder, _) = connect(&server, &service, None).await?;
    let mut requests = responder.subscribe(OWN_LIST.to_owned()).await?;
    trogon_nats::test_support::confirm_subscribed(&responder).await?;
    let reply = tokio::spawn(async move {
        let request = requests
            .next()
            .await
            .ok_or_else(|| anyhow!("missing channel list request"))?;
        let inbox = request
            .reply
            .ok_or_else(|| anyhow!("channel list request missing reply subject"))?;
        responder.publish(inbox, ACK.into()).await?;
        responder.flush().await?;
        Ok::<_, anyhow::Error>(())
    });

    let (client, mut errors) = connect(&server, &caller, Some(OWN_INBOX)).await?;
    let response = tokio::time::timeout(REPLY, client.request(OWN_LIST.to_owned(), "list".into()))
        .await
        .map_err(|_| anyhow!("authorized channel publish reply timed out"))??;
    assert_eq!(response.payload.as_ref(), ACK);
    assert!(
        errors.try_recv().is_err(),
        "authorized publish produced a broker denial"
    );
    reply.await??;

    deny_publish(&client, &mut errors, OTHER_LIST).await?;
    deny_publish(&client, &mut errors, ADMIN_CREATE).await?;
    deny_publish(&client, &mut errors, DIRECT_HISTORY).await?;
    deny_publish(&client, &mut errors, "peer.v1.sol.PeerService.Send").await?;
    deny_publish(&client, &mut errors, "peer.v1.sol.TeamInputService.AnswerSessionInput").await?;
    deny_subscribe(&client, &mut errors, OTHER_INBOX).await?;

    Ok(())
}
