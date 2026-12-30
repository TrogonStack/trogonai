use super::*;
use crate::constants::{SCHEDULE_EXECUTION_STREAM, SCHEDULE_STATE_BUCKET};
use crate::processor::execution::ExecutionRuntime;
use trogon_nats::test_support::JetStreamTestServer;

#[tokio::test]
async fn runtime_recovers_a_stored_command_and_delivers_after_reopening() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let context = jetstream::new(client.clone());
    let store = crate::connect_store(client.clone()).await.unwrap();
    let mut deliveries = client.subscribe(EXECUTION_TARGET_SUBJECT).await.unwrap();
    context
        .create_stream(stream::Config {
            name: "DELIVERIES".into(),
            subjects: vec![EXECUTION_TARGET_SUBJECT.into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let id = test_schedule_id();
    let at = Utc::now().with_nanosecond(0).unwrap();
    let command = CreateSchedule {
        schedule: Schedule::At { at },
        ..create_schedule(id.clone())
    };
    CommandExecution::new(&store.event_store, &command)
        .execute()
        .await
        .unwrap();

    drop(ExecutionRuntime::provision(client.clone(), &store).await.unwrap());
    let runtime = ExecutionRuntime::provision(client, &store).await.unwrap();
    let delivery = tokio::select! {
        outcome = runtime.run() => panic!("execution stopped before delivery: {outcome:?}"),
        message = tokio::time::timeout(Duration::from_secs(10), deliveries.next()) => message.unwrap().unwrap(),
    };
    let headers = delivery.headers.unwrap();
    assert_eq!(headers.get("Trogon-Schedule-Id").unwrap().as_str(), id.to_string());
    assert_eq!(
        headers.get("Trogon-Schedule-Occurrence-Sequence").unwrap().as_str(),
        "1"
    );
    assert_eq!(
        headers.get("Trogon-Schedule-Occurrence-At").unwrap().as_str(),
        utc_seconds(at)
    );
    let config = context
        .get_stream(SCHEDULE_EXECUTION_STREAM)
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    assert!(config.allow_direct);
    assert!(config.allow_message_schedules);
    context.get_key_value(SCHEDULE_STATE_BUCKET).await.unwrap();
}

#[tokio::test]
async fn runtime_rejects_an_execution_stream_without_direct_reads() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let store = crate::connect_store(client.clone()).await.unwrap();
    jetstream::new(client.clone())
        .create_stream(stream::Config {
            name: SCHEDULE_EXECUTION_STREAM.into(),
            subjects: vec![EXECUTION_SUBJECT_WILDCARD.into()],
            allow_message_schedules: true,
            allow_direct: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(ExecutionRuntime::provision(client, &store).await.is_err());
}

#[tokio::test]
async fn runtime_keeps_completion_behind_a_pending_delivery_without_blocking_other_schedules() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let context = jetstream::new(client.clone());
    let store = crate::connect_store(client.clone()).await.unwrap();
    let mut deliveries = client.subscribe(EXECUTION_TARGET_SUBJECT).await.unwrap();
    context
        .create_stream(stream::Config {
            name: "DELIVERIES".into(),
            subjects: vec![EXECUTION_TARGET_SUBJECT.into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let events = store.event_store.events_stream();
    let consumer = events
        .create_consumer(super::super::worker::scheduler_execution_consumer_config())
        .await
        .unwrap();
    let id = test_schedule_id();
    let at = Utc::now().with_nanosecond(0).unwrap();
    let create_at = |id| CreateSchedule {
        schedule: Schedule::At { at },
        ..create_schedule(id)
    };
    CommandExecution::new(&store.event_store, &create_at(id.clone()))
        .execute()
        .await
        .unwrap();
    CommandExecution::new(&store.event_store, &crate::ScheduleNextOccurrence::new(id.clone(), at))
        .execute()
        .await
        .unwrap();
    let completion = CommandExecution::new(
        &store.event_store,
        &crate::RecordScheduleOccurrence::new(id.clone(), at, at),
    )
    .execute()
    .await
    .unwrap();
    assert!(matches!(
        completion.events().as_slice().last().unwrap().event,
        Some(crate::ScheduleEventCase::ScheduleCompleted(_))
    ));
    let mut batch = consumer.fetch().max_messages(3).messages().await.unwrap();
    let first = batch.next().await.unwrap().unwrap();
    let second = batch.next().await.unwrap().unwrap();
    let pending = batch.next().await.unwrap().unwrap();
    let checkpoints = ScheduleCheckpointStore::new(key_value(&context, SCHEDULE_STATE_BUCKET).await);
    let create = create_at(id.clone());
    checkpoints
        .save(
            &ScheduleCheckpointRecord {
                schedule_id: id.clone(),
                status: ScheduleStatus::Scheduled,
                schedule: create.schedule,
                delivery: create.delivery,
                message: create.message,
                last_applied_stream_position: trogon_decider_runtime::StreamPosition::try_new(
                    second.info().unwrap().stream_sequence,
                )
                .unwrap(),
                last_applied_event_id: None,
                last_outcome: ReconcileOutcome::Published,
            },
            None,
        )
        .await
        .unwrap();
    first.double_ack().await.unwrap();
    second.double_ack().await.unwrap();
    let other = test_schedule_id();
    CommandExecution::new(&store.event_store, &create_at(other.clone()))
        .execute()
        .await
        .unwrap();

    // Interleave another subject before the independent schedule arms its first timer.
    let paused = CreateSchedule {
        status: ScheduleEventStatus::Paused,
        ..create_at(test_schedule_id())
    };
    CommandExecution::new(&store.event_store, &paused)
        .execute()
        .await
        .unwrap();

    // Simulate a crash after pulling OccurrenceRecorded, leaving Completed ready for the new worker.
    let runtime = ExecutionRuntime::provision(client, &store).await.unwrap();
    let verify = async {
        let independent = deliveries.next().await.unwrap();
        assert_eq!(
            independent.headers.unwrap().get("Trogon-Schedule-Id").unwrap().as_str(),
            other.to_string()
        );
        pending.ack_with(jetstream::AckKind::Nak(None)).await.unwrap();
        let recovered = deliveries.next().await.unwrap();
        assert_eq!(
            recovered.headers.unwrap().get("Trogon-Schedule-Id").unwrap().as_str(),
            id.to_string()
        );
        loop {
            let checkpoint = checkpoints.load(&id).await.unwrap().unwrap().record;
            if checkpoint.last_applied_stream_position == completion.stream_position() {
                assert_eq!(checkpoint.status, ScheduleStatus::Expired);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::select! {
        outcome = runtime.run() => panic!("execution stopped before replay: {outcome:?}"),
        result = tokio::time::timeout(Duration::from_secs(12), verify) => {
            result.expect("both schedules deliver and the recovered schedule completes");
        }
    }
}

#[tokio::test]
async fn runtime_settles_schedules_removed_before_it_processed_them() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let context = jetstream::new(client.clone());
    let store = crate::connect_store(client.clone()).await.unwrap();
    let id = test_schedule_id();
    CommandExecution::new(&store.event_store, &create_schedule(id.clone()))
        .execute()
        .await
        .unwrap();
    let removed = CommandExecution::new(&store.event_store, &crate::RemoveSchedule::new(id.clone()))
        .execute()
        .await
        .unwrap();

    let runtime = ExecutionRuntime::provision(client, &store).await.unwrap();
    let checkpoints = ScheduleCheckpointStore::new(key_value(&context, SCHEDULE_STATE_BUCKET).await);
    let mut events = store
        .event_store
        .events_stream()
        .get_consumer::<consumer::pull::Config>(crate::constants::SCHEDULE_EVENT_CONSUMER)
        .await
        .unwrap();
    let settled = async {
        loop {
            let info = events.info().await.unwrap();
            if info.num_pending == 0 && info.num_ack_pending == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::select! {
        outcome = runtime.run() => panic!("execution stopped before settling: {outcome:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), settled) => {
            result.expect("no event of a removed schedule stays unacknowledged");
        }
    }
    let checkpoint = checkpoints.load(&id).await.unwrap().unwrap().record;
    assert_eq!(checkpoint.status, ScheduleStatus::Removed);
    assert_eq!(checkpoint.last_applied_stream_position, removed.stream_position());
}
