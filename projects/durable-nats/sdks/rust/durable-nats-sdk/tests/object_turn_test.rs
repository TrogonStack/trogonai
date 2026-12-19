use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::local_network::MockClock;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::{
    Client, ClientConfig, ClientError, ObjectDefinition, ObjectTurnOptions, Result,
    OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY,
};
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

fn options() -> ObjectTurnOptions {
    ObjectTurnOptions {
        lease: Duration::from_secs(1),
        wait_timeout: Duration::from_millis(200),
    }
}

fn client(network: Arc<LocalNetwork>, group: &str) -> Result<Client> {
    Client::try_with_network(
        ClientConfig::new("local://", "http://local").group(group),
        network,
    )
}

#[tokio::test(start_paused = true)]
async fn admission_precedes_handler_and_only_blocks_same_key_writes() -> Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let first = client(network.clone(), "one")?;
    let second = client(network.clone(), "one")?;
    let other = client(network.clone(), "two")?;
    let info = first.engine_info().await?;
    assert!(info.supports(OBJECT_TURN_CAPABILITY));
    assert!(info.supports(OBJECT_TURN_FIFO_CAPABILITY));
    let account = ObjectDefinition::new("balance", 0_i64)?;
    let alice = first.object(&account, "alice")?;
    let waiter = second
        .object(&account, "alice")?
        .with_turn_options(options())?;
    let (entered, entered_rx) = oneshot::channel();
    let (finish, finish_rx) = oneshot::channel();
    let owner = tokio::spawn(async move {
        alice
            .call_exclusive(
                "deposit",
                10_i64,
                Some("first"),
                async move |ctx, amount| {
                    *ctx.state += amount;
                    entered.send(()).unwrap();
                    finish_rx.await.unwrap();
                    Ok(*ctx.state)
                },
            )
            .await
    });
    entered_rx.await.unwrap();
    assert_eq!(waiter.view(|ctx| *ctx.state).await?, 0);
    let err = waiter
        .call_exclusive_no_input("inc", None, async |_| -> Result<()> {
            panic!("must wait for ownership")
        })
        .await;
    assert!(matches!(err, Err(ClientError::ObjectTurnTimeout)));
    let err = waiter.call_no_input("optimistic", None, |_| Ok(())).await;
    assert!(matches!(err, Err(ClientError::ObjectTurnBusy)));
    for independent in [
        second.object(&account, "bob")?,
        other.object(&account, "alice")?,
    ] {
        independent
            .with_turn_options(options())?
            .call_exclusive_no_input("inc", None, async |ctx| {
                *ctx.state += 1;
                Ok(())
            })
            .await?;
    }
    let waiter_call =
        waiter.call_exclusive("deposit", 5_i64, Some("second"), async |ctx, amount| {
            assert_eq!(*ctx.state, 10);
            *ctx.state += amount;
            Ok(*ctx.state)
        });
    tokio::pin!(waiter_call);
    assert!(timeout(Duration::from_millis(60), &mut waiter_call)
        .await
        .is_err());
    finish.send(()).unwrap();
    assert_eq!(owner.await.unwrap()?, 10);
    assert_eq!(waiter_call.await?, 15);
    assert_eq!(waiter.view(|ctx| *ctx.state).await?, 15);
    let recovered = waiter
        .call_exclusive(
            "deposit",
            10_i64,
            Some("first"),
            async |_, _| -> Result<i64> { panic!("an earlier receipt is enough") },
        )
        .await?;
    assert_eq!(recovered, 10);
    assert!(matches!(
        waiter
            .call_exclusive("deposit", 11_i64, Some("first"), async |_, _| Ok(()))
            .await,
        Err(ClientError::ObjectCommandConflict)
    ));
    assert_eq!(waiter.view(|ctx| *ctx.state).await?, 15);
    waiter
        .call_no_input("rollback guard", None, |_| Ok(()))
        .await?;
    Ok(())
}

async fn ticket(transport: &Transport, action: &str, id: &str) -> Result<serde_json::Value> {
    let mut data = json!({"name":"n","key":"k","action":action,"waiterId":id});
    if action != "withdraw" {
        data["leaseMs"] = json!(1000);
    }
    Ok(transport.send("object.turn", data).await?.data)
}

#[tokio::test(start_paused = true)]
async fn later_poll_and_optimistic_writes_cannot_overtake_the_front_waiter() -> Result<()> {
    let (clock, _control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Transport::new(network.clone(), "group");
    let client = client(network, "group")?;
    let object = client.object(&ObjectDefinition::new("n", 0)?, "k")?;
    let holder = ticket(&transport, "enqueue", "holder").await?;
    let first = object.call_exclusive_no_input("add", None, async |ctx| {
        *ctx.state += 1;
        Ok(*ctx.state)
    });
    let second = object.call_exclusive_no_input("multiply", None, async |ctx| {
        *ctx.state *= 2;
        Ok(*ctx.state)
    });
    tokio::pin!(first, second);
    // Poll each future once to establish enqueue order, then drive the second alone.
    assert!(futures::poll!(&mut first).is_pending());
    assert!(futures::poll!(&mut second).is_pending());
    let release = json!({"name":"n","key":"k","action":"release","turnToken":holder["turnToken"]});
    assert_eq!(
        transport.send("object.turn", release).await?.data["granted"],
        true
    );
    assert!(timeout(Duration::from_millis(60), &mut second)
        .await
        .is_err());
    let legacy = json!({"name":"n","key":"k","action":"acquire","leaseMs":1000});
    assert_eq!(
        transport.send("object.turn", legacy).await?.data["granted"],
        false
    );
    assert!(matches!(
        object.call_no_input("overwrite", None, |_| Ok(())).await,
        Err(ClientError::ObjectTurnBusy)
    ));
    assert_eq!(first.await?, 1);
    assert_eq!(second.await?, 2);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancelled_and_timed_out_calls_with_the_same_command_withdraw_only_their_tickets(
) -> Result<()> {
    let (clock, _control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Transport::new(network.clone(), "group");
    let client = client(network, "group")?;
    let def = ObjectDefinition::new("n", 0)?;
    let object = client.object(&def, "k")?;
    ticket(&transport, "enqueue", "holder").await?;
    let waiting = object.call_exclusive_no_input("work", Some("id"), async |_| Ok(()));
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let bounded = client.object(&def, "k")?.with_turn_options(options())?;
    let result = bounded
        .call_exclusive_no_input("work", Some("id"), async |_| Ok(()))
        .await;
    assert!(matches!(result, Err(ClientError::ObjectTurnTimeout)));
    tokio::task::yield_now().await;
    {
        let cancelled = object.call_exclusive_no_input("work", Some("id"), async |_| Ok(()));
        tokio::pin!(cancelled);
        assert!(futures::poll!(&mut cancelled).is_pending());
        assert_eq!(ticket(&transport, "enqueue", "probe").await?["position"], 3);
    }
    tokio::task::yield_now().await;
    assert_eq!(ticket(&transport, "poll", "probe").await?["position"], 2);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repeated_requests_preserve_grants_and_expired_waiters_are_skipped() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Transport::new(network.clone(), "group");
    let object = client(network, "group")?.object(&ObjectDefinition::new("n", 0)?, "k")?;
    let holder = ticket(&transport, "enqueue", "a").await?;
    assert_eq!(ticket(&transport, "withdraw", "a").await?["granted"], false);
    assert_eq!(ticket(&transport, "poll", "a").await?, holder);
    assert_eq!(ticket(&transport, "enqueue", "a").await?, holder);
    let abandoned = object.call_exclusive_no_input("add", None, async |_| -> Result<()> {
        panic!("a lost waiter must not rejoin or run its handler")
    });
    tokio::pin!(abandoned);
    assert!(futures::poll!(&mut abandoned).is_pending());
    assert_eq!(ticket(&transport, "enqueue", "b").await?["position"], 2);
    assert_eq!(ticket(&transport, "enqueue", "b").await?["position"], 2);
    control.advance_to_ms(2500);
    assert_eq!(ticket(&transport, "poll", "b").await?["position"], 2);
    control.advance_to_ms(5000);
    assert!(matches!(abandoned.await, Err(ClientError::ObjectTurnLost)));
    assert_eq!(
        ticket(&transport, "poll", "b").await?,
        json!({"granted":true,"turnToken":"2"})
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn renewal_extends_lease_and_expired_owner_cannot_commit_or_release_successor() -> Result<()>
{
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let object = client(network.clone(), "group")?
        .object(&ObjectDefinition::new("balance", 0)?, "alice")?
        .with_turn_options(options())?;
    let transport = Transport::new(network.clone(), "group");
    let acquire = json!({"name":"balance","key":"alice","action":"acquire","leaseMs":1000});
    let current = object
        .call_exclusive_no_input("inc", Some("one"), async |ctx| {
            for step in 1..=4 {
                control.advance_to_ms(step * 400);
                sleep(Duration::from_millis(400)).await;
                assert_eq!(
                    transport.send("object.turn", &acquire).await?.data["granted"],
                    false
                );
            }
            *ctx.state += 1;
            Ok(*ctx.state)
        })
        .await?;
    assert_eq!(current, 1);
    let result = object
        .call_exclusive_no_input("inc", Some("two"), async |ctx| {
            *ctx.state += 1;
            control.advance_to_ms(2600);
            assert_eq!(
                transport.send("object.turn", &acquire).await?.data["granted"],
                true
            );
            Ok(*ctx.state)
        })
        .await;
    assert!(
        matches!(result, Err(ClientError::ObjectTurnLost)),
        "{result:?}"
    );
    assert_eq!(
        transport.send("object.turn", &acquire).await?.data["granted"],
        false
    );
    assert_eq!(object.view(|ctx| *ctx.state).await?, 1);
    control.advance_to_ms(3600);
    let result = object
        .call_exclusive_no_input("inc", Some("two"), async |ctx| {
            *ctx.state += 1;
            Ok(*ctx.state)
        })
        .await?;
    assert_eq!(result, 2);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn heartbeat_loss_drops_handler_and_prevents_late_write() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let object = client(network, "group")?
        .object(&ObjectDefinition::new("balance", 0)?, "alice")?
        .with_turn_options(options())?;
    let result = object
        .call_exclusive_no_input("inc", Some("two"), async |ctx| -> Result<()> {
            *ctx.state += 1;
            control.advance_to_ms(1000);
            sleep(Duration::from_millis(600)).await;
            panic!("handler must stop on a denied renewal");
        })
        .await;
    assert!(matches!(result, Err(ClientError::ObjectTurnLost)));
    assert_eq!(object.view(|ctx| *ctx.state).await?, 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn caller_cancellation_and_handler_error_release_without_writing_or_retaining_receipts(
) -> Result<()> {
    let client = Client::local();
    let def = ObjectDefinition::new("n", 0)?;
    let first = client.object(&def, "test")?;
    let waiter = client.object(&def, "test")?.with_turn_options(options())?;
    let (entered, entered_rx) = oneshot::channel();
    let worker = tokio::spawn(async move {
        first
            .call_exclusive_no_input("work", Some("a"), async move |ctx| -> Result<()> {
                *ctx.state = -1;
                entered.send(()).unwrap();
                std::future::pending().await
            })
            .await
    });
    entered_rx.await.unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    let failure = waiter
        .call_exclusive_no_input("work", Some("a"), async |ctx| -> Result<()> {
            *ctx.state = -2;
            Err(ClientError::Rejected("bad input".into()))
        })
        .await;
    assert!(matches!(failure, Err(ClientError::Rejected(_))));
    assert_eq!(waiter.view(|ctx| *ctx.state).await?, 0);
    let applied = waiter
        .call_exclusive_no_input("work", Some("a"), async |ctx| {
            *ctx.state = 1;
            Ok(1)
        })
        .await?;
    assert_eq!(applied, 1);
    assert!(matches!(
        waiter
            .call_exclusive("work", (), Some("a"), async |_, _| Ok(()))
            .await,
        Err(ClientError::ObjectCommandConflict)
    ));
    assert_eq!(
        waiter
            .call_no_input("work", Some("a"), |_| -> Result<i32> {
                panic!("receipt should be shared")
            })
            .await?,
        1
    );
    Ok(())
}

#[test]
fn invalid_turn_bounds_are_rejected() {
    let client = Client::local();
    let def = ObjectDefinition::new("n", 0).unwrap();
    for lease in [
        Duration::from_millis(999),
        Duration::from_micros(1_000_001),
        Duration::from_millis(300_001),
    ] {
        assert!(client
            .object(&def, "k")
            .unwrap()
            .with_turn_options(ObjectTurnOptions { lease, ..options() })
            .is_err());
    }
    assert!(client
        .object(&def, "k")
        .unwrap()
        .with_turn_options(ObjectTurnOptions {
            wait_timeout: Duration::ZERO,
            ..options()
        })
        .is_err());
}

enum TurnFault {
    MissingPosition,
    LoseCommitReply,
    SlowRenewal,
}

struct InterruptedTurnNetwork {
    inner: LocalNetwork,
    fault: TurnFault,
}

#[async_trait::async_trait]
impl durable_nats_sdk::network::Network for InterruptedTurnNetwork {
    async fn send(&self, body: String) -> Result<String> {
        let request: serde_json::Value = serde_json::from_str(&body)?;
        let response = self.inner.send(body).await?;
        match self.fault {
            TurnFault::MissingPosition if request["data"]["action"] == "enqueue" => {
                let mut response: serde_json::Value = serde_json::from_str(&response)?;
                response["data"] = json!({"granted":false});
                return Ok(response.to_string());
            }
            TurnFault::LoseCommitReply if request["kind"] == "object.turn.commit" => {
                return Err(ClientError::ConnectionError("turn reply lost".into()));
            }
            TurnFault::SlowRenewal if request["data"]["action"] == "renew" => {
                sleep(Duration::from_millis(400)).await;
            }
            _ => (),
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
async fn ambiguous_turn_commit_does_not_repeat_handler_and_retries_recover_receipt() -> Result<()> {
    let network = Arc::new(InterruptedTurnNetwork {
        inner: LocalNetwork::new(),
        fault: TurnFault::LoseCommitReply,
    });
    let client = Client::try_with_network(
        ClientConfig::new("local://", "http://local").group("test"),
        network,
    )?;
    let item = client.object(&ObjectDefinition::new("n", 0)?, "k")?;
    let result = item
        .call_exclusive_no_input("inc", Some("one"), async |ctx| {
            *ctx.state += 1;
            Ok(*ctx.state)
        })
        .await;
    assert!(matches!(result, Err(ClientError::ConnectionError(_))));
    let retry = item
        .call_exclusive_no_input("inc", Some("one"), async |_| -> Result<i32> {
            panic!("the original result should be retained")
        })
        .await?;
    assert_eq!(retry, 1);
    assert_eq!(item.view(|ctx| *ctx.state).await?, 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn renewal_taking_more_than_one_third_of_the_lease_still_polls_the_handler() -> Result<()> {
    let client = Client::try_with_network(
        ClientConfig::new("local://", "http://local").group("test"),
        Arc::new(InterruptedTurnNetwork {
            inner: LocalNetwork::new(),
            fault: TurnFault::SlowRenewal,
        }),
    )?;
    let item = client
        .object(&ObjectDefinition::new("n", 0)?, "k")?
        .with_turn_options(options())?;
    let update = item.call_exclusive_no_input("inc", None, async |ctx| {
        sleep(Duration::from_millis(800)).await;
        *ctx.state += 1;
        Ok(*ctx.state)
    });
    let value = timeout(Duration::from_secs(3), update)
        .await
        .expect("renewal starved the handler")?;
    assert_eq!(value, 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn denied_enqueue_without_position_is_malformed() -> Result<()> {
    let client = Client::try_with_network(
        ClientConfig::new("local://", "http://local").group("test"),
        Arc::new(InterruptedTurnNetwork {
            inner: LocalNetwork::new(),
            fault: TurnFault::MissingPosition,
        }),
    )?;
    let object = client.object(&ObjectDefinition::new("n", 0)?, "k")?;
    let result = object
        .call_exclusive_no_input("add", None, async |_| Ok(()))
        .await;
    assert!(matches!(result, Err(ClientError::MalformedReply(_))));
    Ok(())
}
