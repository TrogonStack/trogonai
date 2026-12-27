use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::local_network::MockClock;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::{
    ActorStatus, ActorWorker, Client, ClientConfig, ClientError, ObjectDefinition, Result,
    OBJECT_INVOKE_CAPABILITY,
};
use serde_json::{json, Value};

fn client(network: Arc<LocalNetwork>, group: &str) -> Result<Client> {
    Client::try_with_network(
        ClientConfig::new("local://", "http://local").group(group),
        network,
    )
}

fn adder(client: &Client) -> Result<ActorWorker<i64>> {
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    worker.register("add", |ctx, n: i64| {
        Box::pin(async move {
            if ctx.invocation().progress.is_none() {
                ctx.state += n;
                ctx.checkpoint(1).await?;
            }
            Ok(ctx.state)
        })
    })?;
    Ok(worker)
}

#[tokio::test]
async fn submitted_input_outlives_sender_and_only_matching_workers_can_claim_the_head() -> Result<()>
{
    let network = Arc::new(LocalNetwork::new());
    let input = json!({"count":2,"params":{"n":4,"m":1}});
    let pending = {
        let sender = client(network.clone(), "one")?;
        assert!(sender
            .engine_info()
            .await?
            .supports(OBJECT_INVOKE_CAPABILITY));
        let actor = sender.actor("counter", "alice")?;
        let first = actor.submit("init", "id", input.clone()).await?;
        assert_eq!(first.status, ActorStatus::Queued);
        assert_eq!(
            (first.sequence, first.attempt, first.max_attempts),
            (1, 0, 3)
        );
        assert_eq!(actor.submit("add", "next", 5).await?.sequence, 2);
        first
    };

    let peer = client(network.clone(), "one")?;
    let actor = peer.actor("counter", "alice")?;
    assert_eq!(actor.get("id").await?, pending);
    assert_eq!(
        actor
            .submit("init", "id", json!({"params":{"m":1,"n":4},"count":2}))
            .await?,
        pending
    );
    for conflict in [
        actor.submit("add", "id", &input).await,
        actor.submit("init", "id", json!({"count":3})).await,
        actor
            .submit_with_max_attempts("init", "id", &input, 2)
            .await,
    ] {
        assert!(matches!(
            conflict,
            Err(ClientError::ActorInvocationConflict)
        ));
    }
    let add = adder(&peer)?;
    assert!(add.run_once().await?.is_none());
    let other = client(network, "two")?;
    assert!(other.actor("counter", "alice")?.get("id").await.is_err());
    other
        .actor("counter", "alice")?
        .submit("add", "id", 3)
        .await?;
    assert!(add.run_once().await?.is_none());
    peer.actor("counter", "bob")?.submit("add", "id", 4).await?;
    assert_eq!(add.run_once().await?.unwrap().key, "bob");

    let mut init = peer.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    init.register("init", |ctx, arg: Value| {
        Box::pin(async move {
            assert_eq!(ctx.invocation().invocation_id, "id");
            ctx.state = arg["count"].as_i64().unwrap();
            Ok(())
        })
    })?;
    let first = init.run_once().await?.unwrap();
    assert_eq!(first.result, Some(Value::Null));
    assert_eq!(actor.submit("init", "id", &input).await?, first);
    assert_eq!(actor.cancel("id").await?, first);
    let next = add.run_once().await?.unwrap();
    assert_eq!(next.result, Some(json!(7)));
    assert_eq!(actor.get("next").await?, next);
    assert!(add.run_once().await?.is_none());
    Ok(())
}

#[tokio::test]
async fn checkpoint_recovery_pins_the_key_and_fences_stale_or_out_of_order_updates() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Transport::new(network.clone(), "one");
    let peer = client(network, "one")?;
    let actor = peer.actor("counter", "alice")?;
    actor.submit("add", "id", 3).await?;
    actor.submit("add", "next", 7).await?;
    let claim = json!({"action":"claim","name":"counter","method":"add","leaseMs":1000});
    let owner = transport.send("object.invoke", &claim).await?.data;
    let checkpoint = json!({"name":"counter","key":"alice","invocationId":"id","action":"checkpoint",
        "turnToken":owner["turnToken"],"checkpointIndex":0,"state":{"data":"Mw"},"progress":{"data":"MQ"}});
    let recorded = transport.send("object.invoke", &checkpoint).await?.data;
    assert_eq!(recorded["checkpointIndex"], 1);
    assert!(recorded.get("turnToken").is_none() && recorded.get("state").is_none());
    assert!(matches!(
        transport.send("object.invoke", &checkpoint).await,
        Err(ClientError::ObjectTurnLost)
    ));
    let object = peer.object(&ObjectDefinition::new("counter", 0_i64)?, "alice")?;
    assert_eq!(object.view(|ctx| *ctx.state).await?, 3);
    let worker = adder(&peer)?;
    assert!(worker.run_once().await?.is_none());
    peer.actor("counter", "bob")?.submit("add", "id", 5).await?;
    assert_eq!(worker.run_once().await?.unwrap().result, Some(json!(5)));
    control.advance_to_ms(1000);
    let stale = json!({"name":"counter","key":"alice","invocationId":"id","action":"complete",
        "turnToken":owner["turnToken"],"checkpointIndex":1,"state":{"data":"MA"},"result":{"data":"MA"}});
    assert!(matches!(
        transport.send("object.invoke", &stale).await,
        Err(ClientError::ObjectTurnLost)
    ));
    let pending = actor.get("id").await?;
    assert_eq!(pending.status, ActorStatus::Queued);
    assert_eq!(pending.progress, Some(json!(1)));
    let resumed = worker.run_once().await?.unwrap();
    assert_eq!((resumed.attempt, resumed.checkpoint_index), (2, 1));
    assert_eq!(resumed.invocation_id, "id");
    assert_eq!(resumed.result, Some(json!(3)));
    assert_eq!(worker.run_once().await?.unwrap().result, Some(json!(10)));
    assert_eq!(object.view(|ctx| *ctx.state).await?, 10);
    Ok(())
}

#[tokio::test]
async fn failures_retry_until_capped_and_terminal_errors_release_the_key() -> Result<()> {
    let client = Client::local();
    let actor = client.actor("counter", "alice")?;
    actor
        .submit_with_max_attempts("fail", "transient", true, 2)
        .await?;
    actor.submit("fail", "terminal", false).await?;
    actor.submit("add", "after", 10).await?;
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    worker.register("fail", |ctx, retry: bool| {
        Box::pin(async move {
            ctx.state = 999;
            Err::<(), _>(if retry {
                ClientError::Rejected("transient".into())
            } else {
                ClientError::ActorTerminal
            })
        })
    })?;
    let retry = worker.run_once().await?.unwrap();
    assert_eq!((retry.status, retry.attempt), (ActorStatus::Queued, 1));
    let failed = worker.run_once().await?.unwrap();
    assert_eq!((failed.status, failed.attempt), (ActorStatus::Failed, 2));
    assert_eq!(actor.get("transient").await?, failed);
    let terminal = worker.run_once().await?.unwrap();
    assert_eq!(
        (terminal.status, terminal.attempt),
        (ActorStatus::Failed, 1)
    );
    assert_eq!(actor.get("terminal").await?, terminal);
    assert_eq!(
        adder(&client)?.run_once().await?.unwrap().result,
        Some(json!(10))
    );
    Ok(())
}

#[tokio::test]
async fn p1_helpers_submit_child_steer_suspend_and_resume() -> Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let client = client(network.clone(), "p1")?;
    let parent = client.actor("counter", "parent")?;
    let child = parent
        .call_actor("counter", "child", "add", "parent/child/1", 4)
        .await?;
    assert_eq!(child.status, ActorStatus::Queued);

    let child_actor = client.actor("counter", "child")?;
    let suspended = child_actor.suspend("parent/child/1", "approval-1").await?;
    assert_eq!(suspended.status, ActorStatus::Suspended);
    let steered = child_actor
        .steer("parent/child/1", json!({"priority":"high"}))
        .await?;
    assert_eq!(steered.status, ActorStatus::Suspended);
    let resumed = child_actor
        .resume("parent/child/1", "approval-1", json!(true))
        .await?;
    assert_eq!(resumed.status, ActorStatus::Queued);
    assert_eq!(
        adder(&client)?.run_once().await?.unwrap().result,
        Some(json!(4))
    );
    Ok(())
}

#[tokio::test]
async fn approval_resumes_the_last_attempt_without_spending_a_retry() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    actor.submit_with_max_attempts("approve", "a", 4, 1).await?;
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    worker.register("approve", |ctx, n: i64| {
        Box::pin(async move {
            if ctx.invocation().resume_value.is_none() {
                ctx.suspend("approval").await?;
            }
            assert_eq!(ctx.invocation().resume_value, Some(json!(true)));
            ctx.state += n;
            Ok(ctx.state)
        })
    })?;
    let suspended = worker.run_once().await?.unwrap();
    assert_eq!(suspended.wait_id.as_deref(), Some("approval"));
    control.advance_to_ms(86_400_000);
    assert!(worker.run_once().await?.is_none());
    let queued = actor.resume("a", "approval", true).await?;
    assert_eq!(queued.status, ActorStatus::Queued);
    assert_eq!(queued.resume_value, None);
    assert_eq!(actor.get("a").await?, queued);
    let done = worker.run_once().await?.unwrap();
    assert_eq!((done.attempt, done.result), (1, Some(json!(4))));
    Ok(())
}

#[tokio::test]
async fn approval_requires_the_current_wait_id_and_cancellation_invalidates_it() -> Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let transport = Transport::new(network.clone(), "one");
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    actor.submit("add", "a", 4).await?;
    let parked = actor.suspend("a", "approval").await?;
    let missing = json!({"action":"resume","name":"counter","key":"alice","invocationId":"a"});
    assert!(matches!(
        transport.send("object.invoke", &missing).await,
        Err(ClientError::ServerError { code: 409, message }) if message == "not_suspended"
    ));
    assert!(matches!(
        actor.resume("a", "stale", true).await,
        Err(ClientError::ServerError { code: 409, message }) if message == "not_suspended"
    ));
    assert_eq!(actor.get("a").await?, parked);
    let cancelled = actor.cancel("a").await?;
    assert_eq!(cancelled.wait_id, None);
    assert!(matches!(
        actor.resume("a", "approval", true).await,
        Err(ClientError::ServerError { code: 409, message }) if message == "not_suspended"
    ));
    Ok(())
}

#[tokio::test]
async fn approval_survives_reparking_and_lease_loss_until_checkpoint() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Transport::new(network.clone(), "one");
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    actor.submit("add", "a", 4).await?;
    actor.suspend("a", "approval").await?;
    actor.resume("a", "approval", true).await?;
    actor.suspend("a", "hold").await?;
    assert!(matches!(
        actor.resume("a", "hold", false).await,
        Err(ClientError::ServerError { code: 409, message }) if message == "resume_pending"
    ));
    let resume = json!({"name":"counter","key":"alice","invocationId":"a","action":"resume","waitId":"hold"});
    transport.send("object.invoke", &resume).await?;
    let claim = json!({"action":"claim","name":"counter","method":"add","leaseMs":1000});
    let first = transport.send("object.invoke", &claim).await?.data;
    assert_eq!(first["resumeValue"]["data"], "dHJ1ZQ");
    control.advance_to_ms(1_000);
    let replacement = transport.send("object.invoke", &claim).await?.data;
    assert_eq!(replacement["attempt"], 2);
    assert_eq!(replacement["resumeValue"], first["resumeValue"]);
    let checkpoint = json!({"name":"counter","key":"alice","invocationId":"a","action":"checkpoint",
        "turnToken":replacement["turnToken"],"checkpointIndex":0,"state":{"data":"NA"},"progress":{"data":"MQ"}});
    transport.send("object.invoke", &checkpoint).await?;
    control.advance_to_ms(2_000);
    let after = transport.send("object.invoke", &claim).await?.data;
    assert_eq!(after["attempt"], 3);
    assert!(after.get("resumeValue").is_none());
    Ok(())
}

#[tokio::test]
async fn cancellation_preserves_last_checkpoint_and_invalidates_owner() -> Result<()> {
    let client = Client::local();
    let actor = client.actor("counter", "alice")?;
    actor.submit("pause", "first", ()).await?;
    actor.submit("add", "skip", 1).await?;
    actor.submit("add", "after", 10).await?;
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    let canceller = actor.clone();
    worker.register("pause", move |ctx, (): ()| {
        let actor = canceller.clone();
        Box::pin(async move {
            ctx.state = 4;
            ctx.checkpoint(()).await?;
            assert_eq!(actor.cancel("skip").await?.status, ActorStatus::Cancelled);
            let cancelled = actor.cancel("first").await?;
            assert_eq!(cancelled.status, ActorStatus::Cancelled);
            assert_eq!(cancelled.progress, Some(Value::Null));
            ctx.state = 999;
            Ok(())
        })
    })?;
    assert!(matches!(
        worker.run_once().await,
        Err(ClientError::ObjectTurnLost)
    ));
    assert_eq!(actor.cancel("first").await?, actor.get("first").await?);
    assert_eq!(
        adder(&client)?.run_once().await?.unwrap().result,
        Some(json!(14))
    );
    Ok(())
}

async fn ticket(transport: &Transport, action: &str, id: &str) -> Result<Value> {
    let mut data = json!({"action":action,"name":"counter","key":"alice"});
    if action == "release" {
        data["turnToken"] = json!(id);
    } else {
        data["leaseMs"] = json!(1000);
        if action != "acquire" {
            data["waiterId"] = json!(id);
        }
    }
    Ok(transport.send("object.turn", data).await?.data)
}

#[tokio::test]
async fn earlier_live_waiters_keep_their_place_but_later_calls_cannot_bypass_an_actor() -> Result<()>
{
    let (clock, _control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Transport::new(network.clone(), "one");
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    let object = client.object(&ObjectDefinition::new("counter", 0_i64)?, "alice")?;
    let owner = ticket(&transport, "acquire", "").await?;
    assert_eq!(
        ticket(&transport, "enqueue", "early").await?["granted"],
        false
    );
    actor.submit("add", "first", 2).await?;
    let worker = adder(&client)?;
    assert!(worker.run_once().await?.is_none());
    ticket(&transport, "release", owner["turnToken"].as_str().unwrap()).await?;
    assert!(worker.run_once().await?.is_none());
    let early = ticket(&transport, "poll", "early").await?;
    assert_eq!(early["granted"], true);
    ticket(&transport, "release", early["turnToken"].as_str().unwrap()).await?;
    assert_eq!(ticket(&transport, "acquire", "").await?["granted"], false);
    assert!(matches!(
        object.call_no_input("update", None, |_| Ok(())).await,
        Err(ClientError::ObjectTurnBusy)
    ));
    assert_eq!(
        ticket(&transport, "enqueue", "late").await?["granted"],
        false
    );
    actor.submit("add", "second", 3).await?;
    assert_eq!(ticket(&transport, "poll", "late").await?["granted"], false);
    assert_eq!(worker.run_once().await?.unwrap().invocation_id, "first");
    assert!(worker.run_once().await?.is_none());
    let late = ticket(&transport, "poll", "late").await?;
    assert_eq!(late["granted"], true);
    ticket(&transport, "release", late["turnToken"].as_str().unwrap()).await?;
    assert_eq!(worker.run_once().await?.unwrap().invocation_id, "second");
    assert_eq!(object.view(|ctx| *ctx.state).await?, 5);
    Ok(())
}

#[tokio::test]
async fn rejected_submissions_do_not_consume_a_sequence_and_expiry_honors_the_cap() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network =
        Arc::new(LocalNetwork::with_clock(Arc::new(clock)).with_payload_limit(Some(2048)));
    let transport = Transport::new(network.clone(), "one");
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    assert!(actor
        .submit_with_max_attempts("add", "id", 1, 0)
        .await
        .is_err());
    assert!(actor
        .submit_with_max_attempts("add", "id", 1, 101)
        .await
        .is_err());
    assert!(actor
        .submit("add", "id", "x".repeat(4096))
        .await
        .unwrap_err()
        .is_payload_too_large());
    let accepted = actor.submit_with_max_attempts("add", "id", 1, 1).await?;
    assert_eq!(accepted.sequence, 1);
    let claim = json!({"name":"counter","action":"claim","method":"add","leaseMs":1000});
    let running = transport.send("object.invoke", claim).await?;
    assert_eq!(running.data["attempt"], 1);
    control.advance_to_ms(1000);
    assert_eq!(actor.get("id").await?.status, ActorStatus::Failed);
    assert_eq!(actor.submit("add", "new", 2).await?.sequence, 2);
    assert_eq!(
        adder(&client)?.run_once().await?.unwrap().result,
        Some(json!(2))
    );
    Ok(())
}

#[tokio::test]
async fn invalid_ids_leases_and_registration_are_rejected() -> Result<()> {
    let client = Client::local();
    assert!(client.actor("counter", "").is_err());
    let actor = client.actor("counter", "alice")?;
    assert!(actor.get("bad\0id").await.is_err());
    assert!(actor.submit("", "id", 1).await.is_err());
    assert!(adder(&client)?
        .with_lease(Duration::from_millis(999))
        .is_err());
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    assert!(worker.run_once().await.is_err());
    worker.register("first", |_, (): ()| Box::pin(async { Ok(()) }))?;
    assert!(worker
        .register("first", |_, (): ()| Box::pin(async { Ok(()) }))
        .is_err());
    worker.register("other", |_, (): ()| Box::pin(async { Ok(()) }))?;
    actor.submit("other", "id", ()).await?;
    assert_eq!(
        worker.run_once().await?.unwrap().status,
        ActorStatus::Succeeded
    );
    Ok(())
}

struct LostReply {
    network: LocalNetwork,
    action: &'static str,
    dropped: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl durable_nats_sdk::network::Network for LostReply {
    async fn send(&self, body: String) -> Result<String> {
        let request: Value = serde_json::from_str(&body)?;
        let response = self.network.send(body).await?;
        if request["data"]["action"] == self.action
            && !self.dropped.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ClientError::ConnectionError("lost actor reply".into()));
        }
        Ok(response)
    }

    async fn subscribe(
        &self,
        _: &str,
    ) -> Result<std::pin::Pin<Box<dyn futures::Stream<Item = Vec<u8>> + Send>>> {
        unreachable!()
    }

    fn new_inbox(&self) -> String {
        unreachable!()
    }
}

#[tokio::test]
async fn lost_replies_reconcile_the_original_invocation_without_repeating_the_add() -> Result<()> {
    for action in ["submit", "checkpoint", "complete"] {
        let (clock, control) = MockClock::new(0);
        let client = Client::try_with_network(
            ClientConfig::new("local://", "http://local").group("one"),
            Arc::new(LostReply {
                network: LocalNetwork::with_clock(Arc::new(clock)),
                action,
                dropped: false.into(),
            }),
        )?;
        let actor = client.actor("counter", "alice")?;
        let worker = adder(&client)?;
        let accepted = actor.submit("add", "id", 7).await;
        if action == "submit" {
            assert!(matches!(accepted, Err(ClientError::ConnectionError(_))));
            assert_eq!(actor.submit("add", "id", 7).await?.sequence, 1);
            worker.run_once().await?;
        } else {
            accepted?;
            assert!(matches!(
                worker.run_once().await,
                Err(ClientError::ConnectionError(_))
            ));
        }
        if action == "checkpoint" {
            let record = actor.get("id").await?;
            assert_eq!(record.status, ActorStatus::Running);
            assert_eq!(record.checkpoint_index, 1);
            control.advance_to_ms(30_000);
            assert_eq!(worker.run_once().await?.unwrap().attempt, 2);
        }
        let result = actor.get("id").await?;
        assert_eq!(result.result, Some(json!(7)));
        assert_eq!(result.checkpoint_index, 1);
        assert_eq!(actor.submit("add", "id", 7).await?, result);
        assert!(worker.run_once().await?.is_none());
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn heartbeat_loss_stops_the_current_handler_before_the_next_mutation() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    actor.submit("add", "id", 1).await?;
    let mut worker = client
        .actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?
        .with_lease(Duration::from_secs(1))?;
    let control = Arc::new(control);
    worker.register::<_, (), _>("add", move |ctx, n: i64| {
        let control = control.clone();
        Box::pin(async move {
            ctx.state += n;
            control.advance_to_ms(1000);
            tokio::time::sleep(Duration::from_millis(600)).await;
            panic!("handler must stop on denied renewal")
        })
    })?;
    assert!(matches!(
        worker.run_once().await,
        Err(ClientError::ObjectTurnLost)
    ));
    assert_eq!(actor.get("id").await?.status, ActorStatus::Queued);
    assert_eq!(
        adder(&client)?.run_once().await?.unwrap().result,
        Some(json!(1))
    );
    Ok(())
}

#[tokio::test]
async fn replacement_reconciles_the_unrecorded_fourth_effect_using_an_independent_ledger(
) -> Result<()> {
    use std::sync::Mutex;
    use tokio::sync::Notify;

    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let first = client(network.clone(), "one")?;
    let actor = first.actor("account", "alice")?;
    actor.submit("charge", "payment-1", 5).await?;
    let definition = ObjectDefinition::new("account", 0_i64)?;
    // This ledger belongs to a simulated provider, outside both the engine and workers.
    let ledger = Arc::new(Mutex::new(Vec::new()));
    let charged = Arc::new(Notify::new());
    let make_worker = |client: &Client| -> Result<ActorWorker<i64>> {
        let mut worker = client
            .actor_worker(&definition)?
            .with_lease(Duration::from_secs(1))?;
        let ledger = ledger.clone();
        let charged = charged.clone();
        worker.register("charge", move |ctx, amount: i64| {
            let ledger = ledger.clone();
            let charged = charged.clone();
            Box::pin(async move {
                let current = ctx.invocation();
                let done = current
                    .progress
                    .as_ref()
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if current.attempt == 2 {
                    assert_eq!((done, current.checkpoint_index, ctx.state), (3, 3, 15));
                }
                for step in done + 1..=4 {
                    let id = ctx.invocation().invocation_id.clone();
                    let receipt = (id, step, amount);
                    {
                        let mut provider = ledger.lock().unwrap();
                        if !provider.contains(&receipt) {
                            provider.push(receipt);
                        }
                    }
                    if step == 4 && ctx.invocation().attempt == 1 {
                        // The provider accepted this charge, but the worker lost its reply.
                        charged.notify_one();
                        std::future::pending::<()>().await;
                    }
                    ctx.state += amount;
                    ctx.checkpoint(step).await?;
                }
                Ok(ctx.state)
            })
        })?;
        Ok(worker)
    };
    let worker = make_worker(&first)?;
    let task = tokio::spawn(async move { worker.run_once().await });
    tokio::time::timeout(Duration::from_secs(2), charged.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(actor.get("payment-1").await?.progress, Some(json!(3)));
    assert_eq!(ledger.lock().unwrap().len(), 4);
    control.advance_to_ms(1000);
    let replacement = client(network, "one")?;
    let settled = make_worker(&replacement)?.run_once().await?.unwrap();
    assert_eq!((settled.attempt, settled.checkpoint_index), (2, 4));
    assert_eq!(settled.result, Some(json!(20)));
    let expected: Vec<_> = (1..=4)
        .map(|step| ("payment-1".to_string(), step, 5))
        .collect();
    assert_eq!(*ledger.lock().unwrap(), expected);
    Ok(())
}

#[path = "actor/coordination.rs"]
mod coordination;
