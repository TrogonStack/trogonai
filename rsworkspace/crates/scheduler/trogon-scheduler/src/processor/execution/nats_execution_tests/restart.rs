use super::*;
use crate::commands::domain::CatchupWindow;
use crate::processor::execution::reconciliation::RRuleWakeupPayload;
use trogon_nats::test_support::RestartableTestServer;

#[tokio::test]
async fn interval_slots_missed_during_broker_restart_arrive_in_order() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let id = test_schedule_id();
    let period = Duration::from_secs(2);
    let first_due = {
        let client = async_nats::connect(server.address()).await.unwrap();
        let context = jetstream::new(client.clone());
        let store = crate::connect_store(client).await.unwrap().event_store;
        let stream = execution_stream(&context).await;
        let processor = ScheduleProcessor::from_jetstream(
            context.clone(),
            stream.clone(),
            key_value(&context, STATE_BUCKET).await,
            store.clone(),
            Arc::default(),
        );
        let command = CreateSchedule {
            schedule: Schedule::every(period).unwrap(),
            catchup_window: Some(CatchupWindow::new(Duration::ZERO).unwrap()),
            ..create_schedule(id.clone())
        };
        CommandExecution::new(&store, &command).execute().await.unwrap();
        for index in 0..2 {
            let history = store
                .read_stream(ReadStreamRequest {
                    stream_id: &id,
                    from: ReadFrom::Beginning,
                })
                .await
                .unwrap();
            processor.process(&history.events[index], Utc::now()).await.unwrap();
        }
        let armed = stream
            .get_last_raw_message_by_subject(ScheduleSubject::execution(&id).as_str())
            .await
            .unwrap();
        RRuleWakeupPayload::decode(&armed.payload).unwrap().occurrence_at()
    };

    server.stop().await;
    let stopped = Utc::now();
    assert!(stopped < first_due, "broker must stop before the first slot");
    tokio::time::sleep((first_due - stopped).to_std().unwrap() + period + Duration::from_millis(100)).await;
    server.restart().await;

    let client = async_nats::connect(server.address()).await.unwrap();
    let mut deliveries = client.subscribe(EXECUTION_TARGET_SUBJECT).await.unwrap();
    let context = jetstream::new(client.clone());
    let store = crate::connect_store(client).await.unwrap().event_store;
    let stream = context.get_stream(EXECUTION_STREAM).await.unwrap();
    let wakeups = stream.create_consumer(rrule_wakeup_consumer_config()).await.unwrap();
    let recorder = RRuleWakeupProcessor::new(store.clone());
    let processor = ScheduleProcessor::from_jetstream(
        context.clone(),
        stream,
        context.get_key_value(STATE_BUCKET).await.unwrap(),
        store.clone(),
        Arc::default(),
    );
    for sequence in 1..=2 {
        let wakeup = fetch_wakeup(&wakeups, "recovered interval").await;
        let intended = first_due + period * (sequence - 1);
        assert_eq!(
            RRuleWakeupPayload::decode(&wakeup.payload).unwrap().occurrence_at(),
            intended
        );
        assert!(matches!(
            recorder
                .process(wakeup.subject.as_str(), &wakeup.payload)
                .await
                .unwrap(),
            RRuleWakeupOutcome::Recorded { .. }
        ));
        wakeup.ack().await.unwrap();
        let history = store
            .read_stream(ReadStreamRequest {
                stream_id: &id,
                from: ReadFrom::Beginning,
            })
            .await
            .unwrap();
        assert_eq!(history.events.len(), 2 + 2 * sequence as usize);
        for event in history.events.iter().rev().take(2).rev() {
            processor.process(event, Utc::now()).await.unwrap();
        }
        let delivery = tokio::time::timeout(Duration::from_secs(5), deliveries.next())
            .await
            .unwrap()
            .unwrap();
        let headers = delivery.headers.unwrap();
        assert_eq!(
            headers.get("Trogon-Schedule-Occurrence-Sequence").unwrap().as_str(),
            sequence.to_string()
        );
        assert_eq!(
            headers.get("Trogon-Schedule-Occurrence-At").unwrap().as_str(),
            intended.to_rfc3339_opts(SecondsFormat::AutoSi, true)
        );
        assert_eq!(
            headers.get("Trogon-Schedule-Occurrence-Expired").unwrap().as_str(),
            "true"
        );
    }
}
