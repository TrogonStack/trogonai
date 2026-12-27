use super::*;
use durable_nats_sdk::{ActorAddress, OBJECT_COORDINATION_CAPABILITY};

fn delegating_worker(client: &Client) -> Result<ActorWorker<i64>> {
    let mut worker = client.actor_worker(&ObjectDefinition::new("parent", 0_i64)?)?;
    worker.register("delegate", |ctx, amount: i64| {
        Box::pin(async move {
            let child = ctx
                .call_actor("counter", "refund", "add", "payment", amount)
                .await?;
            let settled = ctx.wait_for_child(&child).await?;
            Ok(json!([settled.status, settled.result]))
        })
    })?;
    Ok(worker)
}

#[tokio::test]
async fn terminal_results_survive_both_orders_of_submission_and_waiting() -> Result<()> {
    for early in [true, false] {
        let client = Client::local();
        assert!(client
            .engine_info()
            .await?
            .supports(OBJECT_COORDINATION_CAPABILITY));
        let actor = client.actor("parent", "alice")?;
        assert!(actor.inspect(0, 1).await?.entries.is_empty());
        actor
            .submit_with_max_attempts("delegate", "first", 7, 1)
            .await?;
        actor.submit("chat", "next", ()).await?;
        let worker = delegating_worker(&client)?;
        if early {
            client
                .actor("counter", "refund")?
                .submit("add", "payment", 7)
                .await?;
        } else {
            let blocked = worker.run_once().await?.unwrap();
            assert_eq!(blocked.status, ActorStatus::Suspended);
            assert_eq!(
                blocked.child,
                Some(ActorAddress {
                    name: "counter".into(),
                    key: "refund".into(),
                    invocation_id: "payment".into()
                })
            );
            assert!(actor.resume("first", "payment", true).await.is_err());
            assert!(worker.run_once().await?.is_none());
            let page = actor.inspect(0, 1).await?;
            assert_eq!(page.entries[0].child, blocked.child);
            assert_eq!(page.next_sequence, Some(1));
            let tail = actor.inspect(1, 1).await?;
            assert_eq!(tail.entries[0].invocation_id, "next");
            assert!(tail.next_sequence.is_none());
        }
        let counter = adder(&client)?;
        assert_eq!(counter.run_once().await?.unwrap().result, Some(json!(7)));
        let result = worker.run_once().await?.unwrap();
        assert_eq!(result.attempt, 1);
        assert_eq!(result.result, Some(json!(["succeeded", 7])));
        assert!(counter.run_once().await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn losing_the_wait_reply_cannot_complete_or_fail_a_parked_attempt() -> Result<()> {
    let client = Client::try_with_network(
        ClientConfig::new("local://", "http://local").group("one"),
        Arc::new(LostReply {
            network: LocalNetwork::new(),
            action: "waitchild",
            dropped: false.into(),
        }),
    )?;
    let actor = client.actor("parent", "alice")?;
    actor
        .submit_with_max_attempts("delegate", "first", 4, 1)
        .await?;
    let worker = delegating_worker(&client)?;
    assert!(matches!(
        worker.run_once().await,
        Err(ClientError::ConnectionError(_))
    ));
    assert_eq!(actor.get("first").await?.status, ActorStatus::Suspended);
    client.actor("counter", "refund")?.cancel("payment").await?;
    let result = worker.run_once().await?.unwrap();
    assert_eq!(result.attempt, 1);
    assert_eq!(result.result, Some(json!(["cancelled", null])));
    Ok(())
}

#[tokio::test]
async fn a_wait_rejects_cycles_and_wakes_after_the_childs_last_lease_expires() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let wire = Transport::new(network.clone(), "one");
    let client = client(network, "one")?;
    let parent = client.actor("parent", "alice")?;
    let child = client.actor("counter", "refund")?;
    parent.submit("delegate", "first", 2).await?;
    parent.submit("chat", "next", ()).await?;
    child
        .submit_with_max_attempts("add", "payment", 2, 1)
        .await?;
    let mut worker = client.actor_worker(&ObjectDefinition::new("parent", 0_i64)?)?;
    worker.register("delegate", |ctx, _: i64| {
        Box::pin(async move {
            let settled = ctx
                .wait_for_child(ActorAddress {
                    name: "counter".into(),
                    key: "refund".into(),
                    invocation_id: "payment".into(),
                })
                .await?;
            Ok(settled.status)
        })
    })?;
    assert_eq!(
        worker.run_once().await?.unwrap().status,
        ActorStatus::Suspended
    );
    let claim = json!({"name":"counter","action":"claim","method":"add","leaseMs":1000});
    let turn = wire.send("object.invoke", claim).await?.data;
    let cycle = json!({"name":"counter","key":"refund","invocationId":"payment",
        "action":"waitchild","turnToken":turn["turnToken"],"targetName":"parent",
        "targetKey":"alice","childInvocationId":"next"});
    assert!(matches!(wire.send("object.invoke",cycle).await,
        Err(ClientError::ServerError{code:409,message}) if message == "child_cycle"));
    control.advance_to_ms(1000);
    assert_eq!(
        worker.run_once().await?.unwrap().result,
        Some(json!("failed"))
    );
    assert_eq!(child.inspect(0, 1).await?.entries[0].lease_expirations, 1);
    Ok(())
}

#[tokio::test]
async fn a_late_result_cannot_revive_a_cancelled_waiter() -> Result<()> {
    let client = Client::local();
    let actor = client.actor("parent", "alice")?;
    actor.submit("delegate", "first", 4).await?;
    let worker = delegating_worker(&client)?;
    worker.run_once().await?;
    assert!(actor.cancel("first").await?.child.is_none());
    adder(&client)?.run_once().await?;
    assert!(worker.run_once().await?.is_none());
    assert_eq!(
        actor.inspect(0, 1).await?.entries[0].status,
        ActorStatus::Cancelled
    );
    Ok(())
}

#[tokio::test]
async fn a_lost_lease_replays_only_uncommitted_instructions_and_fences_stale_reads() -> Result<()> {
    let (clock, control) = MockClock::new(0);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let wire = Transport::new(network.clone(), "one");
    let client = client(network, "one")?;
    let actor = client.actor("counter", "alice")?;
    actor.submit("chat", "first", ()).await?;
    actor.submit("chat", "next", ()).await?;
    let claim = json!({"name":"counter","method":"chat","action":"claim","leaseMs":1000});
    let owner = wire.send("object.invoke", &claim).await?.data;
    let mut read = json!({"name":"counter","key":"alice","invocationId":"first",
        "action":"readsteering","turnToken":owner["turnToken"]});
    actor
        .enqueue_instruction("first", "a", json!({"x":1,"y":2}))
        .await?;
    actor
        .enqueue_instruction("first", "a", json!({"y":2,"x":1}))
        .await?;
    assert_eq!(
        wire.send("object.invoke", &read).await?.data["instructions"][0]["instructionId"],
        "a"
    );
    actor.enqueue_instruction("first", "b", "urgent").await?;
    let mut commit = json!({"name":"counter","key":"alice","invocationId":"first","action":"checkpoint",
        "checkpointIndex":0,"turnToken":owner["turnToken"],"state":{"data":"MA"},
        "progress":{"data":"MQ"},"ackSteeringThrough":2});
    assert!(
        matches!(wire.send("object.invoke",&commit).await,Err(ClientError::ServerError{code:409,message}) if message=="invalid_ack")
    );
    commit["ackSteeringThrough"] = json!(1);
    wire.send("object.invoke", &commit).await?;
    control.advance_to_ms(1000);
    assert!(matches!(
        wire.send("object.invoke", &read).await,
        Err(ClientError::ObjectTurnLost)
    ));
    read["action"] = json!("enqueueinstruction");
    read["instructionId"] = json!("stale");
    read["instruction"] = json!({"data":"MQ"});
    assert!(matches!(
        wire.send("object.invoke", read).await,
        Err(ClientError::ObjectTurnLost)
    ));
    let page = actor.inspect(0, 2).await?;
    assert_eq!(page.entries[0].pending_instructions, 1);
    assert_eq!(page.entries[0].lease_expirations, 1);
    assert_eq!(page.entries[1].attempt, 0);
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    worker.register("chat", |ctx, (): ()| {
        Box::pin(async move {
            let batch = ctx.read_steering().await?;
            assert!(ctx.read_steering().await?.is_empty());
            if ctx.invocation().checkpoint_index == 1 {
                assert_eq!(batch.len(), 1);
                assert_eq!(batch[0].sequence, 2);
                assert_eq!(batch[0].instruction, "urgent");
                ctx.checkpoint("recorded").await?;
                ctx.enqueue_instruction("c", "new").await?;
                return Ok("discard".to_owned());
            }
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].sequence, 3);
            assert_eq!(batch[0].instruction, "new");
            Ok("done".to_owned())
        })
    })?;
    let raced = worker.run_once().await?.unwrap();
    assert_eq!((raced.status, raced.attempt), (ActorStatus::Queued, 2));
    let done = worker.run_once().await?.unwrap();
    assert_eq!(done.result, Some(json!("done")));
    assert_eq!(done.attempt, 2);
    assert_eq!(
        actor.inspect(0, 1).await?.entries[0].pending_instructions,
        0
    );
    assert_eq!(
        actor.enqueue_instruction("first", "b", "urgent").await?,
        done
    );
    assert!(
        matches!(actor.enqueue_instruction("first","b","changed").await,Err(ClientError::ServerError{code:409,message}) if message=="instruction_conflict")
    );
    Ok(())
}

#[tokio::test]
async fn recipient_collision_keeps_the_checkpoint_and_steering_prefix_atomic() -> Result<()> {
    use durable_nats_sdk::ActorMessage;

    let client = Client::local();
    let counter = ObjectDefinition::new("counter", 0_i64)?;
    let actor = client.actor("counter", "alice")?;
    let recipient = client.actor("audit", "alice")?;
    recipient.submit("message", "accepted", 5).await?;
    recipient.submit("message", "receipt", 7).await?;
    actor.submit("record", "first", ()).await?;
    actor.enqueue_instruction("first", "a", 5).await?;
    let mut worker = client.actor_worker(&counter)?;
    worker.register("record", |ctx, (): ()| {
        Box::pin(async move {
            assert_eq!(ctx.read_steering().await?[0].instruction, 5);
            ctx.state = 5;
            let matching = ActorMessage::new("accepted", "audit", "alice", 5)?;
            ctx.checkpoint_with_messages("saved", &[matching]).await?;
            assert!(ctx.read_steering().await?.is_empty());
            ctx.enqueue_instruction("b", 3).await?;
            let batch = ctx.read_steering().await?;
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].sequence, 2);
            ctx.state = 8;
            let collision = ActorMessage::new("receipt", "audit", "alice", 8)?;
            ctx.checkpoint_with_messages("discard", &[collision]).await
        })
    })?;
    assert!(matches!(
        worker.run_once().await,
        Err(ClientError::ServerError { code: 409, message }) if message == "recipient_conflict"
    ));
    let entry = &actor.inspect(0, 1).await?.entries[0];
    assert_eq!((entry.checkpoint_index, entry.pending_instructions), (1, 1));
    assert_eq!(actor.get("first").await?.progress, Some(json!("saved")));
    let view = client.object(&counter, "alice")?;
    assert_eq!(view.view(|ctx| *ctx.state).await?, 5);
    Ok(())
}

#[tokio::test]
async fn sender_collision_preserves_steering_and_message_ids_are_origin_local() -> Result<()> {
    use durable_nats_sdk::ActorMessage;
    let network = Arc::new(LocalNetwork::new());
    let one = client(network.clone(), "one")?;
    let two = client(network, "two")?;
    let sender = ObjectDefinition::new("sender", 0_i64)?;
    for (client, key) in [(&one, "alice"), (&two, "bob")] {
        client
            .actor("sender", key)?
            .submit("send", "first", ())
            .await?;
        let mut worker = client.actor_worker(&sender)?;
        worker.register("send", |ctx, (): ()| {
            Box::pin(async move { ctx.send("receipt", "audit", "log", 5).await })
        })?;
        assert_eq!(
            worker.run_once().await?.unwrap().status,
            ActorStatus::Succeeded
        );
    }
    let actor = one.actor("sender", "bob")?;
    actor.submit("record", "next", ()).await?;
    actor.enqueue_instruction("next", "a", 5).await?;
    let mut worker = one.actor_worker(&sender)?;
    worker.register("record", |ctx, (): ()| {
        Box::pin(async move {
            assert_eq!(ctx.read_steering().await?[0].instruction, 5);
            let collision = ActorMessage::new("receipt", "audit", "log", 5)?;
            ctx.checkpoint_with_messages("discard", &[collision]).await
        })
    })?;
    assert!(matches!(
        worker.run_once().await,
        Err(ClientError::ServerError { code: 409, message }) if message == "message_conflict"
    ));
    let entry = &actor.inspect(0, 1).await?.entries[0];
    assert_eq!((entry.checkpoint_index, entry.pending_instructions), (0, 1));
    Ok(())
}

#[tokio::test]
async fn racing_completion_discards_the_draft_and_replays_the_whole_prefix() -> Result<()> {
    let client = Client::local();
    let actor = client.actor("counter", "alice")?;
    actor
        .submit_with_max_attempts("add", "first", (), 1)
        .await?;
    actor.enqueue_instruction("first", "a", 2).await?;
    let counter = ObjectDefinition::new("counter", 0_i64)?;
    let mut worker = client.actor_worker(&counter)?;
    worker.register("add", |ctx, (): ()| {
        Box::pin(async move {
            let instructions = ctx.read_steering().await?;
            for item in &instructions {
                ctx.state += item.instruction.as_i64().unwrap();
            }
            if instructions.len() == 1 {
                ctx.enqueue_instruction("b", 3).await?;
            }
            Ok(ctx.state)
        })
    })?;
    let raced = worker.run_once().await?.unwrap();
    assert_eq!(raced.status, ActorStatus::Queued);
    assert_eq!(raced.result, None);
    let view = client.object(&counter, "alice")?;
    assert_eq!(view.view(|ctx| *ctx.state).await?, 0);
    assert_eq!(
        actor.inspect(0, 1).await?.entries[0].pending_instructions,
        2
    );
    let result = worker.run_once().await?.unwrap();
    assert_eq!((result.attempt, result.result), (1, Some(json!(5))));
    assert_eq!(view.view(|ctx| *ctx.state).await?, 5);
    Ok(())
}

#[tokio::test]
async fn a_handler_that_never_read_instructions_cannot_complete_over_them() -> Result<()> {
    let client = Client::local();
    let actor = client.actor("counter", "alice")?;
    actor.submit("chat", "first", ()).await?;
    actor.enqueue_instruction("first", "a", 2).await?;
    let mut worker = client.actor_worker(&ObjectDefinition::new("counter", 0_i64)?)?;
    worker.register("chat", |_, (): ()| Box::pin(async { Ok(()) }))?;
    assert!(matches!(
        worker.run_once().await,
        Err(ClientError::ServerError { code: 409, message }) if message == "steering_pending"
    ));
    let entry = &actor.inspect(0, 1).await?.entries[0];
    assert_eq!(entry.status, ActorStatus::Running);
    assert_eq!(entry.pending_instructions, 1);
    Ok(())
}

#[tokio::test]
async fn invalid_requests_and_overflow_preserve_the_instruction_prefix() -> Result<()> {
    let actor = Client::local().actor("agent", "alice")?;
    for limit in [0, 101] {
        assert!(matches!(
            actor.inspect(0, limit).await,
            Err(ClientError::InvalidRequest { .. })
        ));
    }
    actor.submit("chat", "first", ()).await?;
    assert!(matches!(
        actor.enqueue_instruction("first", "", ()).await,
        Err(ClientError::InvalidRequest { .. })
    ));
    for n in 0..100 {
        actor
            .enqueue_instruction("first", &n.to_string(), n)
            .await?;
    }
    assert!(
        matches!(actor.enqueue_instruction("first","full",()).await,Err(ClientError::ServerError{code:409,message}) if message=="instruction_limit")
    );
    let entry = &actor.inspect(0, 1).await?.entries[0];
    assert_eq!(entry.pending_instructions, 100);
    assert_eq!(entry.attempt, 0);
    Ok(())
}
