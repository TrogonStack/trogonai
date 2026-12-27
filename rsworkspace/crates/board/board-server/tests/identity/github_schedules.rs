use anyhow::{Context, Result};
use board_domain::schedule::ScheduleStatus;
use board_runtime::{Store, access::Caller, lookup::Lookups, schedules::Schedules};
use reqwest::Client;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const PATIENCE: Duration = Duration::from_secs(30);

/// Runs the reactors until every due schedule is settled and every stored event reached the watchers.
pub(super) async fn reconcile(gateway: &board_server::Gateway, board: &str, manager: &Caller) -> Result<()> {
    let (gateway, board, manager) = (gateway.clone(), board.to_owned(), manager.clone());
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current().block_on(async {
            let reactors = Box::pin(board_server::reactors::Reactors::open_with_env(
                &gateway.store,
                &trogon_std::env::SystemEnv,
            ))
            .await?;
            let stop = CancellationToken::new();
            let schedules = Box::pin(Schedules::open(&gateway.store)).await?;
            let scheduler = schedules.run_scheduler(stop.clone());
            let settled = async {
                let settled = tokio::time::timeout(PATIENCE, Box::pin(settled(&gateway.store, &board, &manager)));
                let settled = tokio::select! {
                    () = Box::pin(reactors.run(&gateway)) => anyhow::bail!("the reactors stopped"),
                    settled = settled => settled.context("the reactors did not settle"),
                };
                stop.cancel();
                settled?
            };
            tokio::try_join!(Box::pin(scheduler), settled)?;
            Ok(())
        })
    })
    .await?
}

async fn settled(store: &Store, board: &str, manager: &Caller) -> Result<()> {
    let schedules = Box::pin(Schedules::open(store)).await?;
    let js = async_nats::jetstream::new(store.nats_client());
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
        let due = Box::pin(schedules.list(board, manager, 100))
            .await?
            .iter()
            .any(|view| match view.status {
                ScheduleStatus::Pending { due_at_ms } => due_at_ms <= now,
                ScheduleStatus::Delivering { .. } => true,
                _ => false,
            });
        let events = js.get_stream("BOARD_EVENTS").await?;
        let watchers = events.consumer_info("board_watchers").await;
        let woken = watchers.is_ok_and(|info| info.num_pending == 0 && info.num_ack_pending == 0);
        if !due && woken {
            return Ok(());
        }
    }
}

pub(super) async fn queue(client: &Client, mount: &str, token: &str, text: &str) -> Result<String> {
    let response: Value = client
        .post(format!("{mount}/schedules"))
        .bearer_auth(token)
        .json(&json!({"channel":"ci/workflow/result","text":text,"in":"0s"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(response["schedule"]["author"]["kind"], "workflow");
    assert_eq!(response["schedule"]["by"]["actor"], "github:repo:123456");
    assert_eq!(response["schedule"]["by"]["principal"], "github:repo:123456");
    assert_eq!(response["schedule"]["author"]["handle"], "acme/board-fixture");
    let id = response["schedule"]["id"]
        .as_str()
        .filter(|id| id.starts_with("sch_"))
        .context("Vercel schedule response is missing a wire schedule ID")?;
    Ok(id.to_owned())
}

pub(super) async fn schedule_canceller(
    client: &Client,
    mount: &str,
    workflow: &str,
    creator: &str,
    creator_actor: &str,
) -> Result<Value> {
    const CHANNEL: &str = "ci/grant-audit/result";
    let schedules = format!("{mount}/schedules");
    let created: Value = client
        .post(&schedules)
        .bearer_auth(creator)
        .json(&json!({"channel":CHANNEL,"text":"Canceled before delivery","in":"1h"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(created["schedule"]["by"]["actor"], creator_actor);
    assert_eq!(created["schedule"]["state"], "pending");
    let id = created["schedule"]["id"].as_str().context("pending schedule ID")?;

    let canceled: Value = client
        .post(format!("{schedules}/{id}/cancel"))
        .bearer_auth(workflow)
        .header("x-board-profile", "Cancel-Bot")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(canceled["canceled"], true);
    assert_eq!(canceled["schedule"]["state"], "canceled");
    assert_eq!(canceled["schedule"]["by"]["actor"], creator_actor);
    assert_eq!(canceled["schedule"]["canceled"]["reason"], "canceled");

    let listed: Value = client
        .get(&schedules)
        .bearer_auth(creator)
        .query(&[("channel", CHANNEL), ("all", "true")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let schedule = listed["schedules"]
        .as_array()
        .context("schedule list")?
        .iter()
        .find(|schedule| schedule["id"] == id)
        .context("canceled schedule in persisted readback")?;
    assert_eq!(schedule["canceled"], canceled["schedule"]["canceled"]);
    Ok(schedule["canceled"]["by"].clone())
}

pub(super) async fn assert_outcome(
    store: &Store,
    board: &str,
    manager: &Caller,
    id: &str,
    delivered: bool,
) -> Result<()> {
    let schedules = Box::pin(Schedules::open(store)).await?;
    let view = Box::pin(schedules.get(board, id, manager)).await?;
    if delivered {
        assert_eq!(view.status, ScheduleStatus::Finished);
        assert_eq!(view.delivered, 1);
        let message = view.last_message.context("finished schedule has no message")?;
        let lookups = Box::pin(Lookups::open(store)).await?;
        let anchor = Box::pin(lookups.message(board, &manager.access, &message))
            .await?
            .context("delivered schedule message is missing from the board")?;
        assert_eq!(anchor.channel, view.channel);
        let history = Box::pin(store.read_thread_history(board, manager, &anchor.thread)).await?;
        let workflow = history
            .messages
            .get(&message)
            .and_then(|metadata| metadata.author_profile.as_ref())
            .and_then(|profile| profile.workflow_repository.as_deref());
        assert_eq!(workflow, Some("acme/board-fixture"));
    } else {
        assert_eq!(view.status, ScheduleStatus::AccessRevoked);
        assert_eq!(view.delivered, 0);
        assert!(view.last_message.is_none());
    }
    Ok(())
}
