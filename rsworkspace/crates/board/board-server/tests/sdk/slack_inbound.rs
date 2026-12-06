use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use ulid::Ulid;

use super::{Gateway, Store, TestAuthority, common};

const CHANNEL: &str = "support/slack-inbound";
const KEY: &str = "slack-inbound";
const EXTERNAL_CHANNEL: &str = "slack-inbound:C0123ABC";
const EXTERNAL_THREAD: &str = "slack-inbound:C0123ABC:1730000000.000001";

async fn serve(
    broker: &common::Server,
    auth: Arc<TestAuthority>,
    board: &str,
) -> Result<(Gateway, String, tokio::task::JoinHandle<std::io::Result<()>>)> {
    let gateway = Gateway {
        store: Box::pin(Store::open(broker.jetstream().await)).await?,
        auth,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let mount = format!("{address}/compat/vercel");
    let router = gateway.router_with_vercel_reads(board, mount.parse()?, "test-audience")?;
    Ok((
        gateway,
        address,
        tokio::spawn(async move { axum::serve(listener, router).await }),
    ))
}

fn sync(enabled: bool) -> Value {
    json!({"setConnectorSync":{
        "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":enabled
    }})
}

fn event(sequence: u32, text: &str, root: Option<&str>) -> Value {
    let mut input = json!({
        "op":"post","from":KEY,"id":format!("event-{sequence}"),
        "source":{"key":KEY,"channel":EXTERNAL_CHANNEL,"thread":EXTERNAL_THREAD},
        "text":text,"noSync":true,
        "author":{"id":format!("{KEY}:user:U0123ABC"),"handle":"ada",
            "name":"Ada","avatar":null,"isBot":false},
        "origin":{"channel":EXTERNAL_CHANNEL,"thread":EXTERNAL_THREAD,
            "message":format!("1730000000.{sequence:06}"),"subthread":null,"context":null}
    });
    if let Some(root) = root {
        input["re"] = json!(root);
    } else {
        input["channel"] = json!(CHANNEL);
    }
    input
}

async fn replies(http: &Client, address: &str, token: &str, root: &str) -> Result<Vec<String>> {
    let body: Value = http
        .get(format!("{address}/compat/vercel/messages/{root}"))
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    body["replies"]
        .as_array()
        .context("thread replies")?
        .iter()
        .map(|reply| reply["text"].as_str().map(str::to_owned).context("reply text"))
        .collect()
}

#[tokio::test]
async fn slack_inbound_replays_ordered_replies_across_broker_restart() -> Result<()> {
    let auth = Arc::new(TestAuthority {
        owner: Ulid::new().to_string(),
        observer: Ulid::new().to_string(),
    });
    let machine = auth.machine_credential();
    let board = format!("brd-{}", Ulid::new().to_string().to_ascii_lowercase());
    let broker = common::Server::start().await;
    let (gateway, address, server) = serve(&broker, auth.clone(), &board).await?;
    let http = Client::new();
    let mutate = async |address: &str, body: Value| {
        http.post(format!("{address}/v1/boards/{board}:mutate"))
            .bearer_auth(&auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        anyhow::Ok(())
    };
    mutate(&address, json!({"createName":"Slack inbound"})).await?;
    mutate(&address, json!({"createChannel":CHANNEL})).await?;
    for (id, subject, permissions) in [
        (
            "inbound-owner",
            json!({"person":"owner"}),
            vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
        ),
        (
            "inbound-machine",
            json!({"workload":"machine"}),
            vec!["PERMISSION_READ", "PERMISSION_POST"],
        ),
    ] {
        mutate(
            &address,
            json!({"grant":{
                "id":id,"pattern":CHANNEL,"grantee":subject,"permissions":permissions
            }}),
        )
        .await?;
    }
    mutate(&address, sync(true)).await?;
    let root: Value = http
        .post(format!("{address}/compat/vercel/sync/imports"))
        .bearer_auth(&machine)
        .json(&event(1, "Slack root", None))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = root["message"].as_str().context("root id")?;
    let first = event(2, "First Slack reply", Some(root));
    let second = event(3, "Second Slack reply", Some(root));
    let later = event(4, "Revoked Slack reply", Some(root));
    let enqueue = async |address: &str, token: &str, body: &Value| {
        http.post(format!("{address}/compat/vercel/sync/slack/replies"))
            .bearer_auth(token)
            .json(body)
            .send()
            .await
    };

    assert_eq!(
        enqueue(&address, &machine, &first).await?.status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        enqueue(&address, &machine, &second).await?.status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        enqueue(&address, &machine, &first).await?.status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        enqueue(&address, &auth.owner, &later).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert!(replies(&http, &address, &auth.owner, root).await?.is_empty());
    server.abort();
    let _ = server.await;
    drop(gateway);

    let broker = broker.restart().await;
    let (gateway, address, server) = serve(&broker, auth.clone(), &board).await?;
    gateway.tick_slack_replies(&board).await?;
    gateway.tick_slack_replies(&board).await?;
    assert_eq!(
        replies(&http, &address, &auth.owner, root).await?,
        ["First Slack reply", "Second Slack reply"]
    );
    let mut retry = first.clone();
    retry["id"] = json!("independent-Slack-delivery");
    assert_eq!(
        enqueue(&address, &machine, &retry).await?.status(),
        StatusCode::ACCEPTED
    );
    gateway.tick_slack_replies(&board).await?;
    let direct = event(5, "Already imported Slack reply", Some(root));
    let final_reply = event(6, "Reply after the lost result", Some(root));
    assert_eq!(
        enqueue(&address, &machine, &direct).await?.status(),
        StatusCode::ACCEPTED
    );
    http.post(format!("{address}/compat/vercel/sync/imports"))
        .bearer_auth(&machine)
        .json(&direct)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        enqueue(&address, &machine, &final_reply).await?.status(),
        StatusCode::ACCEPTED
    );
    server.abort();
    let _ = server.await;
    drop(gateway);

    let broker = broker.restart().await;
    let (gateway, address, server) = serve(&broker, auth.clone(), &board).await?;
    gateway.tick_slack_replies(&board).await?;
    gateway.tick_slack_replies(&board).await?;
    let expected = [
        "First Slack reply",
        "Second Slack reply",
        "Already imported Slack reply",
        "Reply after the lost result",
    ];
    assert_eq!(replies(&http, &address, &auth.owner, root).await?, expected);
    assert_eq!(
        enqueue(&address, &machine, &later).await?.status(),
        StatusCode::ACCEPTED
    );
    mutate(&address, sync(false)).await?;
    gateway.tick_slack_replies(&board).await?;
    assert_eq!(
        enqueue(&address, &machine, &later).await?.status(),
        StatusCode::FORBIDDEN
    );
    ensure!(
        replies(&http, &address, &auth.owner, root).await? == expected,
        "duplicates and revoked events must not publish replies"
    );
    mutate(&address, sync(true)).await?;
    gateway.tick_slack_replies(&board).await?;
    assert_eq!(replies(&http, &address, &auth.owner, root).await?, expected);
    for index in 100..132 {
        assert_eq!(
            enqueue(&address, &machine, &event(index, "Queued", Some(root)))
                .await?
                .status(),
            StatusCode::ACCEPTED
        );
    }
    let overflow = enqueue(&address, &machine, &event(132, "Overflow", Some(root))).await?;
    assert_eq!(overflow.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(overflow.json::<Value>().await?["error"]["code"], "slack_queue_full");
    assert_eq!(
        enqueue(&address, &machine, &event(100, "Queued", Some(root)))
            .await?
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(replies(&http, &address, &auth.owner, root).await?, expected);
    server.abort();
    Ok(())
}
