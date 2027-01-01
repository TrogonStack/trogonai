use super::*;
use crate::commands::domain::CatchupWindow;

#[tokio::test]
async fn late_at_wakes_and_delivers_its_original_instant_with_the_recorded_expiry() {
    let server = trogon_nats::test_support::JetStreamTestServer::start().await;
    let client = server.client().await;
    let mut deliveries = client.subscribe(EXECUTION_TARGET_SUBJECT).await.unwrap();
    let context = jetstream::new(client.clone());
    let store = crate::connect_store(client).await.unwrap().event_store;
    let stream = execution_stream(&context).await;
    let wakeups = stream.create_consumer(rrule_wakeup_consumer_config()).await.unwrap();
    let processor = ScheduleProcessor::from_jetstream(
        context.clone(),
        stream,
        key_value(&context, STATE_BUCKET).await,
        store.clone(),
        Arc::default(),
    );
    let recorder = RRuleWakeupProcessor::new(store.clone());

    for (minutes, expired) in [(7, None), (11, Some("true"))] {
        let id = test_schedule_id();
        let now = Utc::now().with_nanosecond(0).unwrap();
        let at = now - ChronoDuration::minutes(minutes);
        let command = CreateSchedule {
            schedule: Schedule::At { at },
            catchup_window: Some(CatchupWindow::new(Duration::from_secs(600)).unwrap()),
            ..create_schedule(id.clone())
        };
        DeciderRuntime::new(&store, Native).execute(&command).await.unwrap();
        let history = || {
            store.read_stream(ReadStreamRequest {
                stream_id: &id,
                from: ReadFrom::Beginning,
            })
        };
        for index in 0..2 {
            let events = history().await.unwrap().events;
            assert_eq!(
                processor.process(&events[index], now).await.unwrap().outcome,
                ProcessedOutcome::Published
            );
        }

        let wakeup = fetch_wakeup(&wakeups, "overdue one-shot").await;
        assert!(matches!(
            recorder
                .process(wakeup.subject.as_str(), &wakeup.payload)
                .await
                .unwrap(),
            RRuleWakeupOutcome::Recorded { .. }
        ));
        wakeup.ack().await.unwrap();

        let events = history().await.unwrap().events;
        assert_eq!(events.len(), 4);
        let tomorrow = now + ChronoDuration::days(1);
        assert_eq!(
            processor.process(&events[2], tomorrow).await.unwrap().outcome,
            ProcessedOutcome::Published
        );
        let delivery = tokio::time::timeout(Duration::from_secs(5), deliveries.next())
            .await
            .unwrap()
            .unwrap();
        let headers = delivery.headers.unwrap();
        assert_eq!(headers.get("Trogon-Schedule-Id").unwrap().as_str(), id.to_string());
        assert_eq!(
            headers.get("Trogon-Schedule-Occurrence-At").unwrap().as_str(),
            utc_seconds(at)
        );
        assert_eq!(
            headers
                .get("Trogon-Schedule-Occurrence-Expired")
                .map(|value| value.as_str()),
            expired
        );
        assert_eq!(
            processor.process(&events[3], tomorrow).await.unwrap().outcome,
            ProcessedOutcome::Expired
        );
    }
}
