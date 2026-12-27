//! Durable object state shared between transports and a replacement server.

use std::sync::Arc;

use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::network::{NatsNetwork, Network, Transport};
use durable_nats_sdk::{
    Client, ClientConfig, ClientError, ObjectDefinition, OBJECT_STATE_CAPABILITY,
};
use serde_json::json;

mod support;
use support::{HarnessOptions, LiveHarness};

const ORIGIN: &str = "object-live";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn object_survives_server_replacement_and_interoperates_on_both_transports() {
    let Some(mut live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let def = ObjectDefinition::new("account", 0_i64).unwrap();
    let nats: Arc<dyn Network> =
        Arc::new(NatsNetwork::connect(live.nats_url(), ORIGIN).await.unwrap());
    let config = ClientConfig::new(live.nats_url(), live.http_url()).group(ORIGIN);
    let writer = Client::try_with_network(config.clone(), nats.clone()).unwrap();
    assert!(writer
        .engine_info()
        .await
        .unwrap()
        .supports(OBJECT_STATE_CAPABILITY));
    let alice = writer.object(&def, "alice").unwrap();
    assert_eq!(
        alice
            .call("deposit", 10_i64, Some("p1"), |ctx, n| {
                *ctx.state += n;
                Ok(*ctx.state)
            })
            .await
            .unwrap(),
        10
    );
    live.restart_engine().await.unwrap();
    // A bad NATS URL makes any unintended fallback from Connect fail.
    let connect: Arc<dyn Network> = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:1",
        ORIGIN,
        live.http_url(),
    ));
    let reader = Client::try_with_network(config, connect.clone()).unwrap();
    let restored = reader.object(&def, "alice").unwrap();
    assert_eq!(restored.view(|ctx| *ctx.state).await.unwrap(), 10);
    assert_eq!(
        restored
            .call("deposit", 5_i64, Some("p2"), |ctx, n| {
                *ctx.state += n;
                Ok(*ctx.state)
            })
            .await
            .unwrap(),
        15
    );
    assert_eq!(
        restored
            .call(
                "deposit",
                10_i64,
                Some("p1"),
                |_, _| -> durable_nats_sdk::Result<i64> {
                    panic!("matching command must return its retained receipt")
                }
            )
            .await
            .unwrap(),
        10
    );
    assert_eq!(alice.view(|ctx| *ctx.state).await.unwrap(), 15);

    // A competing commit can win between the SDK's initial read and its write.
    for network in [nats, connect] {
        let transport = Transport::new(network, ORIGIN);
        let error = transport
            .send(
                "object.commit",
                json!({
                    "name":"account","key":"alice","expectedVersion":0,
                    "state":{"data":"MA"},"commandId":"p1","fingerprint":"a".repeat(64)
                }),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, ClientError::ObjectCommandConflict),
            "{error:?}"
        );
    }
    assert_eq!(restored.view(|ctx| *ctx.state).await.unwrap(), 15);
    live.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn exclusive_turns_renew_across_transports_and_fence_expired_writers() {
    use durable_nats_sdk::{
        ObjectTurnOptions, OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY,
    };
    use std::time::Duration;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let config = ClientConfig::new(live.nats_url(), live.http_url()).group(ORIGIN);
    let nats: Arc<dyn Network> =
        Arc::new(NatsNetwork::connect(live.nats_url(), ORIGIN).await.unwrap());
    let connect: Arc<dyn Network> = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:1",
        ORIGIN,
        live.http_url(),
    ));
    let writer = Client::try_with_network(config.clone(), nats.clone()).unwrap();
    let reader = Client::try_with_network(config, connect.clone()).unwrap();
    let info = reader.engine_info().await.unwrap();
    assert!(info.supports(OBJECT_TURN_CAPABILITY));
    assert!(info.supports(OBJECT_TURN_FIFO_CAPABILITY));
    let def = ObjectDefinition::new("account", 0_i64).unwrap();
    let alice = writer
        .object(&def, "alice")
        .unwrap()
        .with_turn_options(ObjectTurnOptions {
            lease: Duration::from_secs(2),
            ..ObjectTurnOptions::default()
        })
        .unwrap();
    let peer = reader.object(&def, "alice").unwrap();
    let bob = reader.object(&def, "bob").unwrap();
    let (entered, entry) = oneshot::channel();
    let (finish, finished) = oneshot::channel();
    let owner = tokio::spawn(async move {
        alice
            .call_exclusive("add", 4_i64, Some("payment-1"), async move |ctx, amount| {
                *ctx.state += amount;
                entered.send(()).unwrap();
                finished.await.unwrap();
                Ok(*ctx.state)
            })
            .await
    });
    entry.await.unwrap();
    assert_eq!(peer.view(|ctx| *ctx.state).await.unwrap(), 0);
    assert!(matches!(
        peer.call_no_input("change", None, |_| Ok(())).await,
        Err(ClientError::ObjectTurnBusy)
    ));
    assert_eq!(
        bob.call_exclusive_no_input("add", None, async |ctx| {
            *ctx.state += 10;
            Ok(*ctx.state)
        })
        .await
        .unwrap(),
        10
    );

    let next = peer.call_exclusive("add", 3_i64, Some("payment-2"), async |ctx, n| {
        assert_eq!(*ctx.state, 4);
        *ctx.state += n;
        Ok(*ctx.state)
    });
    tokio::pin!(next);
    assert!(timeout(Duration::from_millis(2300), &mut next)
        .await
        .is_err());
    // The Connect future is suspended. A NATS caller that polls first after
    // release must stay behind it, even while there is no active lease.
    let tail = Transport::new(nats.clone(), ORIGIN);
    let request = |action| {
        json!({"name":"account","key":"alice","action":action,
        "waiterId":"tail","leaseMs":2000})
    };
    let queued = tail.send("object.turn", request("enqueue")).await.unwrap();
    assert_eq!(queued.data, json!({"granted":false,"position":2}));
    finish.send(()).unwrap();
    assert_eq!(owner.await.unwrap().unwrap(), 4);
    let polled = tail.send("object.turn", request("poll")).await.unwrap();
    assert_eq!(polled.data, queued.data);
    assert!(matches!(
        peer.call_no_input("change", None, |_| Ok(())).await,
        Err(ClientError::ObjectTurnBusy)
    ));
    assert_eq!(next.await.unwrap(), 7);
    let withdrawn = Transport::new(connect.clone(), ORIGIN)
        .send(
            "object.turn",
            json!({
                "name":"account","key":"alice","action":"withdraw","waiterId":"tail"
            }),
        )
        .await
        .unwrap();
    assert_eq!(withdrawn.data["granted"], true);
    assert_eq!(
        peer.call_exclusive(
            "add",
            4_i64,
            Some("payment-1"),
            async |_, _| -> durable_nats_sdk::Result<i64> {
                panic!("an exclusive retry reads its retained receipt")
            }
        )
        .await
        .unwrap(),
        4
    );
    for network in [connect, nats] {
        let t = Transport::new(network, ORIGIN);
        let grant = t
            .send(
                "object.turn",
                json!({"name":"account","key":"alice","action":"acquire","leaseMs":1000}),
            )
            .await
            .unwrap();
        assert_eq!(grant.data["granted"], true);
        let token = &grant.data["turnToken"];
        let release = t
            .send(
                "object.turn",
                json!({"name":"account","key":"alice","action":"release","turnToken":token}),
            )
            .await
            .unwrap();
        assert_eq!(release.data["granted"], true);
        let stale = t.send("object.turn.commit", json!({"name":"account","key":"alice","turnToken":token,"expectedVersion":2,"state":{"data":"MA"}})).await;
        assert!(
            matches!(stale, Err(ClientError::ObjectTurnLost)),
            "{stale:?}"
        );
    }
    assert_eq!(peer.view(|ctx| *ctx.state).await.unwrap(), 7);
    live.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn actor_checkpoint_survives_worker_loss_and_engine_restart() -> anyhow::Result<()> {
    use durable_nats_sdk::{ActorStatus, OBJECT_INVOKE_CAPABILITY};
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    let Some(mut live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let config = ClientConfig::new(live.nats_url(), live.http_url()).group(ORIGIN);
    let nats: Arc<dyn Network> = Arc::new(NatsNetwork::connect(live.nats_url(), ORIGIN).await?);
    let connect: Arc<dyn Network> = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:1",
        ORIGIN,
        live.http_url(),
    ));
    let def = ObjectDefinition::new("counter", 0_i64)?;
    {
        let sender = Client::try_with_network(config.clone(), nats.clone())?;
        let actor = sender.actor("counter", "a")?;
        assert_eq!(
            actor.submit("add", "a1", 3).await?.status,
            ActorStatus::Queued
        );
        assert_eq!(actor.submit("add", "a2", 4).await?.sequence, 2);
    }

    let peer = Client::try_with_network(config.clone(), connect.clone())?;
    assert!(peer.engine_info().await?.supports(OBJECT_INVOKE_CAPABILITY));
    let actor = peer.actor("counter", "a")?;
    assert!(matches!(
        actor.submit("add", "a1", 99).await,
        Err(ClientError::ActorInvocationConflict)
    ));
    let mut first = peer
        .actor_worker(&def)?
        .with_lease(Duration::from_secs(1))?;
    let marker = Arc::new(tokio::sync::Notify::new());
    let checkpointed = marker.clone();
    first.register("add", move |ctx, n: i64| {
        let checkpointed = checkpointed.clone();
        Box::pin(async move {
            ctx.state += n;
            ctx.checkpoint(1).await?;
            checkpointed.notify_one();
            std::future::pending::<durable_nats_sdk::Result<i64>>().await
        })
    })?;
    let owner = tokio::spawn(async move { first.run_once().await });
    timeout(Duration::from_secs(5), marker.notified()).await?;
    sleep(Duration::from_millis(1300)).await;
    assert_eq!(actor.get("a1").await?.status, ActorStatus::Running);
    let receiver = Client::try_with_network(config, nats.clone())?;
    let mut worker = receiver.actor_worker(&def)?;
    worker.register("add", |ctx, n: i64| {
        Box::pin(async move {
            if ctx.invocation().progress.is_none() {
                ctx.state += n;
            }
            Ok(ctx.state)
        })
    })?;
    assert!(worker.run_once().await?.is_none());
    peer.actor("counter", "b")?.submit("add", "a1", 7).await?;
    let independent = worker.run_once().await?.unwrap();
    assert_eq!(independent.key, "b");
    assert_eq!(independent.result, Some(json!(7)));

    owner.abort();
    assert!(owner.await.unwrap_err().is_cancelled());
    live.restart_engine().await.unwrap();
    sleep(Duration::from_millis(1100)).await;
    let resumed = worker.run_once().await?.unwrap();
    assert_eq!(resumed.invocation_id, "a1");
    assert_eq!((resumed.attempt, resumed.checkpoint_index), (2, 1));
    assert_eq!(resumed.progress, Some(json!(1)));
    assert_eq!(resumed.result, Some(json!(3)));
    assert_eq!(actor.submit("add", "a1", 3).await?, resumed);
    let next = worker.run_once().await?.unwrap();
    assert_eq!(next.invocation_id, "a2");
    assert_eq!(next.result, Some(json!(7)));
    assert_eq!(peer.object(&def, "a")?.view(|ctx| *ctx.state).await?, 7);
    for network in [nats, connect] {
        let transport = Transport::new(network, ORIGIN);
        let stale = transport.send("object.invoke",json!({
            "name":"counter","key":"a","action":"complete","invocationId":"a1",
            "turnToken":"stale","checkpointIndex":1,"state":{"data":"MA"},"result":{"data":"MA"}
        })).await;
        assert!(
            matches!(stale, Err(ClientError::ObjectTurnLost)),
            "{stale:?}"
        );
    }
    live.close().await.unwrap();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn actor_message_intent_delivers_once_across_nats_connect_and_restart() -> anyhow::Result<()>
{
    use durable_nats_sdk::ActorMessage;

    let Some(mut live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let origin = format!("{ORIGIN}-messages");
    let config = ClientConfig::new(live.nats_url(), live.http_url()).group(&origin);
    let nats: Arc<dyn Network> = Arc::new(NatsNetwork::connect(live.nats_url(), &origin).await?);
    let connect: Arc<dyn Network> = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:1",
        &origin,
        live.http_url(),
    ));

    let sender = Client::try_with_network(config.clone(), nats.clone())?;
    let source = sender.actor("sender", "one")?;
    eprintln!("marker submit");
    source.submit("produce", "source-1", json!(())).await?;
    let mut producer = sender.actor_worker(&ObjectDefinition::new("sender", 0_i64)?)?;
    producer.register("produce", |ctx, (): ()| {
        Box::pin(async move {
            ctx.checkpoint_with_messages(
                "sent",
                &[ActorMessage::new(
                    "message-1",
                    "receiver",
                    "alice",
                    json!({"amount": 7}),
                )?],
            )
            .await?;
            Ok(())
        })
    })?;
    eprintln!("marker produce");
    let produced = producer.run_once().await?.expect("producer claim");
    assert_eq!(produced.status, durable_nats_sdk::ActorStatus::Succeeded);

    // The intent was accepted into the recipient inbox before the engine was
    // replaced. A recovery pass must not create a second invocation.
    live.restart_engine().await?;
    let receiver = Client::try_with_network(config, connect.clone())?;
    let mut worker = receiver.actor_worker(&ObjectDefinition::new("receiver", 0_i64)?)?;
    worker.register("message", |ctx, payload: serde_json::Value| {
        Box::pin(async move {
            assert_eq!(payload, json!({"amount": 7}));
            ctx.state += payload["amount"].as_i64().unwrap();
            Ok(ctx.state)
        })
    })?;
    let delivered = worker.run_once().await?.expect("recipient delivery");
    assert_eq!(delivered.invocation_id, "message-1");
    assert_eq!(delivered.result, Some(json!(7)));
    assert!(worker.run_once().await?.is_none(), "message redelivered");

    // A repeated source intent is idempotent and retains the original target.
    let duplicate = Transport::new(nats.clone(), &origin)
        .send(
            "object.invoke",
            json!({
                "name":"sender", "key":"one", "invocationId":"source-1",
                "action":"send", "messageId":"message-1", "targetName":"receiver",
                "targetKey":"alice", "payload": {"data":"eyJhbW91bnQiOjd9"}
            }),
        )
        .await?;
    assert_eq!(duplicate.data["invocationId"], "source-1");
    assert!(
        worker.run_once().await?.is_none(),
        "duplicate message delivered"
    );

    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn actor_coordination_recovers_on_either_transport() -> anyhow::Result<()> {
    use durable_nats_sdk::{ActorAddress, ActorStatus, OBJECT_COORDINATION_CAPABILITY};
    use std::time::Duration;

    let Some(mut live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let config = ClientConfig::new(live.nats_url(), live.http_url()).group(ORIGIN);
    let nats = Client::try_with_network(
        config.clone(),
        Arc::new(NatsNetwork::connect(live.nats_url(), ORIGIN).await?),
    )?;
    let connect = Client::try_with_network(
        config,
        Arc::new(ConnectNetwork::new(
            "nats://127.0.0.1:1",
            ORIGIN,
            live.http_url(),
        )),
    )?;
    for (key, owner, peer) in [("native", &nats, &connect), ("http", &connect, &nats)] {
        assert!(owner
            .engine_info()
            .await?
            .supports(OBJECT_COORDINATION_CAPABILITY));
        let actor = owner.actor("support", key)?;
        let observer = peer.actor("support", key)?;
        assert!(actor.inspect(0, 1).await?.entries.is_empty());
        actor
            .submit_with_max_attempts("chat", "first", 7, 2)
            .await?;
        actor.submit("chat", "next", 0).await?;

        let definition = ObjectDefinition::new("support", 0_i64)?;
        let mut interrupted = owner
            .actor_worker(&definition)?
            .with_lease(Duration::from_secs(1))?;
        let external = observer.clone();
        interrupted.register("chat", move |ctx, _: i64| {
            let external = external.clone();
            Box::pin(async move {
                assert!(ctx.read_steering().await?.is_empty());
                ctx.steer("legacy").await?;
                ctx.enqueue_instruction("one", "brief").await?;
                external
                    .enqueue_instruction("first", "two", "urgent")
                    .await?;
                let read = ctx.read_steering().await?;
                assert_eq!(read[0].instruction, "brief");
                assert_eq!(read[1].instruction, "urgent");
                assert!(ctx.read_steering().await?.is_empty());
                // Drop this attempt after its read and before any checkpoint.
                Err::<i64, _>(ClientError::ObjectTurnLost)
            })
        })?;
        assert!(matches!(
            interrupted.run_once().await,
            Err(ClientError::ObjectTurnLost)
        ));
        live.restart_engine().await?;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let page = observer.inspect(0, 1).await?;
        assert_eq!(page.next_sequence, Some(1));
        assert_eq!(page.entries[0].pending_instructions, 2);
        assert_eq!(page.entries[0].lease_expirations, 1);
        assert_eq!(page.entries[0].status, ActorStatus::Queued);
        assert_eq!(actor.inspect(1, 1).await?.entries[0].invocation_id, "next");

        let mut worker = peer.actor_worker(&definition)?;
        worker.register("chat", move |ctx, amount: i64| {
            Box::pin(async move {
                if ctx.invocation().invocation_id == "next" {
                    return Ok(json!("next"));
                }
                let instructions = ctx.read_steering().await?;
                if ctx.invocation().checkpoint_index == 0 {
                    assert_eq!(ctx.invocation().steering, Some(json!("legacy")));
                    assert_eq!(
                        instructions
                            .iter()
                            .map(|item| (
                                item.sequence,
                                item.instruction_id.as_str(),
                                item.instruction.as_str()
                            ))
                            .collect::<Vec<_>>(),
                        vec![(1, "one", Some("brief")), (2, "two", Some("urgent"))]
                    );
                    ctx.state = amount;
                    ctx.checkpoint("reviewed").await?;
                    assert!(ctx.read_steering().await?.is_empty());
                }
                let child = ctx
                    .call_actor("payment", key, "pay", "refund", amount)
                    .await?;
                let settled = ctx.wait_for_child(&child).await?;
                assert_eq!(settled.result, Some(json!(amount)));
                if instructions.is_empty() {
                    ctx.state = 999;
                    ctx.enqueue_instruction("late", "check").await?;
                    return Ok(json!("discard"));
                }
                assert_eq!(instructions.len(), 1);
                assert_eq!(instructions[0].instruction, "check");
                Ok(json!([ctx.state, settled.result]))
            })
        })?;
        let blocked = worker.run_once().await?.unwrap();
        assert_eq!(blocked.status, ActorStatus::Suspended);
        let waiting = &actor.inspect(0, 1).await?.entries[0];
        assert_eq!(waiting.pending_instructions, 0);
        assert_eq!(
            waiting.child,
            Some(ActorAddress {
                name: "payment".into(),
                key: key.into(),
                invocation_id: "refund".into()
            })
        );
        assert!(worker.run_once().await?.is_none());
        let mut payments = owner.actor_worker(&ObjectDefinition::new("payment", 0_i64)?)?;
        payments.register("pay", |ctx, n: i64| {
            Box::pin(async move {
                ctx.state += n;
                Ok(ctx.state)
            })
        })?;
        assert_eq!(payments.run_once().await?.unwrap().result, Some(json!(7)));
        let raced = worker.run_once().await?.unwrap();
        assert_eq!((raced.status, raced.attempt), (ActorStatus::Queued, 2));
        let outcome = worker.run_once().await?.unwrap();
        assert_eq!((outcome.result, outcome.attempt), (Some(json!([7, 7])), 2));
        assert_eq!(
            actor.inspect(0, 1).await?.entries[0].pending_instructions,
            0
        );
        assert!(payments.run_once().await?.is_none());
        assert_eq!(worker.run_once().await?.unwrap().invocation_id, "next");
    }
    live.close().await?;
    Ok(())
}
