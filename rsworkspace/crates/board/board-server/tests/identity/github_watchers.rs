use anyhow::{Context, Result};
use board_client::trogonai::board::v1alpha1 as api;
use board_runtime::feed::{FeedEvent, FeedPayload};
use connectrpc::Protocol;
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

const ID: &str = "github-workflow";
const SUBJECT: &str = "board.watchers.targets.github-workflow";
const REPOSITORY_ACTOR: &str = "github:repo:123456";
const CHANNEL: &str = "ci/workflow/result";

pub(super) async fn register(
    endpoint: &str,
    board: &str,
    token: &str,
    nats: &async_nats::Client,
) -> Result<async_nats::Subscriber> {
    let sink = nats.subscribe(SUBJECT).await?;
    nats.flush().await?;
    let client = board_client::connect(endpoint, Protocol::Connect, Some(token), None)?;
    Box::pin(client.mutate_board(api::MutateBoardRequest {
        board_id: board.to_owned(),
        action: Some(api::mutate_board_request::Action::RegisterWatcher(Box::new(
            api::Watcher {
                id: ID.into(),
                filter: buffa::MessageField::some(api::Filter {
                    channel: Some(CHANNEL.into()),
                    kinds: vec!["message.posted".into()],
                    ..Default::default()
                }),
                target: Some(api::watcher::Target::NatsSubject(SUBJECT.into())),
                ..Default::default()
            },
        ))),
        ..Default::default()
    }))
    .await?;
    Ok(sink)
}

pub(super) async fn assert_delivery(sink: &mut async_nats::Subscriber, text: &str) -> Result<()> {
    let delivered = tokio::time::timeout(Duration::from_secs(2), sink.next())
        .await
        .context("authorized GitHub watcher did not deliver")?
        .context("GitHub watcher subscriber closed")?;
    let event: FeedEvent = serde_json::from_slice(&delivered.payload)?;
    assert_eq!(
        delivered
            .headers
            .as_ref()
            .and_then(|headers| headers.get("Board-Watcher"))
            .map(|header| header.as_str()),
        Some(ID)
    );
    let FeedPayload::Thread(event) = event.event else {
        anyhow::bail!("expected a thread event from the GitHub watcher");
    };
    assert_eq!(event.channel, CHANNEL);
    assert_eq!(
        event
            .message()
            .and_then(|message| message.content.as_option())
            .map(|content| content.markdown.as_str()),
        Some(text)
    );
    Ok(())
}

pub(super) async fn assert_withheld(sink: &mut async_nats::Subscriber) {
    assert!(
        tokio::time::timeout(Duration::from_millis(250), sink.next())
            .await
            .is_err(),
        "watcher delivered after the GitHub grant stopped matching"
    );
}

pub(super) async fn register_pull(
    client: &Client,
    mount: &str,
    workflow: &str,
    another_workload: &str,
    manager: &str,
) -> Result<()> {
    let endpoint = format!("{mount}/watchers");
    let register = async |token: &str, name: &str, tail: &str| -> Result<Value> {
        Ok(client
            .post(&endpoint)
            .bearer_auth(token)
            .header("x-board-profile", "Release-Bot")
            .json(&json!({"watch":{(name):{"tail":tail}}}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let list = async |token: &str| -> Result<Value> {
        let response: Value = client
            .get(&endpoint)
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response["watchers"].clone())
    };

    let registration = register(workflow, "workflow", CHANNEL).await?;
    assert_eq!(registration["owner"], REPOSITORY_ACTOR);
    assert_eq!(register(workflow, "workflow", CHANNEL).await?, registration);
    assert_eq!(list(workflow).await?, json!([registration]));
    assert_eq!(list(manager).await?, json!([registration]));
    assert_eq!(list(another_workload).await?, json!([]));
    let missing = client
        .get(format!("{endpoint}/matches"))
        .bearer_auth(another_workload)
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.json::<Value>().await?["error"]["code"], "no_registration");

    let other = register(another_workload, "other", "ci/workflow/other").await?;
    assert_eq!(other["owner"], REPOSITORY_ACTOR);
    assert_eq!(list(workflow).await?, json!([registration]));
    assert_eq!(list(another_workload).await?, json!([other]));
    Ok(())
}

pub(super) async fn assert_pull_delivery(
    client: &Client,
    mount: &str,
    workflow: &str,
    another_workload: &str,
    message: &str,
) -> Result<()> {
    assert!(pull(client, mount, another_workload).await?.is_empty());
    let matches = pull(client, mount, workflow).await?;
    assert_eq!(matches.len(), 1);
    let item = &matches[0];
    assert_eq!(item["event"]["message"]["id"], message);
    let id = item["id"].as_str().context("watcher match ID")?;
    let ack = async |token: &str| {
        client
            .post(format!("{mount}/watchers/matches/{id}/ack"))
            .bearer_auth(token)
            .json(&json!({"lease":item["lease"]}))
            .send()
            .await
    };
    let refused = ack(another_workload).await?;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "no_match");
    let acknowledged: Value = ack(workflow).await?.error_for_status()?.json().await?;
    assert_eq!(acknowledged["ok"], true);
    Ok(())
}

pub(super) async fn pull(client: &Client, mount: &str, token: &str) -> Result<Vec<Value>> {
    #[derive(serde::Deserialize)]
    struct Matches {
        matches: Vec<Value>,
    }
    let response: Matches = client
        .get(format!("{mount}/watchers/matches?limit=10"))
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(response.matches)
}
