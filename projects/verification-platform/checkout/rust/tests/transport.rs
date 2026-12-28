//! One isolated retained payment stream and a rebuildable SQLite projection.

mod support;

use std::{env, io, sync::Arc, time::Duration};

use async_nats::jetstream::{
    self, AckKind, Message,
    consumer::{AckPolicy, PullConsumer, pull},
    message::StreamMessage,
};
use checkout_verification::{Command, Event, Payment, State};
use futures_util::StreamExt;
use support::{Outcome, apply, open, trace, view};
use tokio::{sync::Barrier, time::timeout};
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::{
    JetStreamStore, JetStreamStoreError, StreamSubject, StreamSubjectResolver, SubjectState,
    record_stream_message, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ReadFrom, ReadStreamRequest, StreamEvent, StreamPosition,
    StreamRead,
};
use trogon_nats::test_support::JetStreamTestServer;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const ORDER: &str = "order-1";
const SUBJECT: &str = "checkout.payment.order-1";
const CONSUMER: &str = "checkout_projection";

#[derive(Clone)]
struct OrderSubject(Option<Arc<Barrier>>);

impl StreamSubjectResolver<str> for OrderSubject {
    type Error = io::Error;

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        order: &str,
    ) -> io::Result<SubjectState> {
        assert_eq!(order, ORDER);
        let subject = StreamSubject::new(SUBJECT).map_err(io::Error::other)?;
        let current_position = subject_current_position(stream, &subject)
            .await
            .map_err(io::Error::other)?;
        if let Some(barrier) = &self.0 {
            // Both captures read the same prefix and compete with the same broker guard.
            barrier.wait().await;
        }
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

fn payment(accepted: Event) -> Payment {
    Payment {
        order: ORDER.to_owned(),
        command: match accepted {
            Event::Requested => Command::Request,
            Event::TimedOut => Command::Timeout,
            Event::Authorized => Command::Authorize,
            Event::Declined => Command::Decline,
            Event::Captured => Command::Capture,
        },
    }
}

async fn write(store: &JetStreamStore<OrderSubject>) -> Result<Vec<StreamEvent>> {
    #[cfg(feature = "provider")]
    let [requested, timed_out, authorized, captured] = support::signed_attempt()?;
    #[cfg(not(feature = "provider"))]
    let [requested, timed_out, authorized, captured] = [
        Event::Requested,
        Event::TimedOut,
        Event::Authorized,
        Event::Captured,
    ];
    for (event, expected) in [
        (requested, State::Pending),
        (timed_out, State::Uncertain),
        (authorized, State::Authorized),
    ] {
        let accepted = CommandExecution::new(store, &payment(event))
            .execute()
            .await?;
        assert_eq!(accepted.state, expected);
        assert_eq!(accepted.events.as_slice(), [event]);
    }
    let racing = JetStreamStore::builder(
        store.as_jetstream().clone(),
        store.events_stream().clone(),
        store.snapshot_bucket().clone(),
    )
    .with_subject_resolver(OrderSubject(Some(Arc::new(Barrier::new(2)))));
    let capture = payment(captured);
    let attempt = || CommandExecution::new(&racing, &capture).execute();
    let (first, second) = timeout(Duration::from_secs(15), async {
        tokio::join!(attempt(), attempt())
    })
    .await?;
    let (winner, loser) = if first.is_ok() {
        (first, second)
    } else {
        (second, first)
    };
    let winner = winner?;
    assert_eq!(winner.state, State::Captured);
    assert_eq!(winner.events.as_slice(), [captured]);
    assert!(matches!(
        loser,
        Err(CommandError::Append(
            JetStreamStoreError::OptimisticConcurrencyConflict(_)
        ))
    ));
    let retry = CommandExecution::new(store, &capture)
        .execute_observed()
        .await;
    assert!(matches!(retry.result, Err(CommandError::Decide(_))));
    let history = store
        .read_stream(ReadStreamRequest {
            stream_id: ORDER,
            from: ReadFrom::Beginning,
        })
        .await?;
    assert_eq!(history.current_position, Some(winner.stream_position));
    assert_eq!(history.events.len(), 4);
    Ok(history.events)
}

fn assert_marshalled(history: &[StreamEvent]) -> Result<()> {
    let expected = [
        Event::Requested,
        Event::TimedOut,
        Event::Authorized,
        Event::Captured,
    ];
    for (entry, event) in history.iter().zip(expected) {
        assert_eq!(entry.event.r#type, event.event_type()?);
        assert_eq!(entry.event.content, event.encode()?);
    }
    Ok(())
}

async fn receive(consumer: &PullConsumer, redelivery: bool) -> Result<(Message, StreamEvent)> {
    let mut batch = consumer
        .batch()
        .max_messages(1)
        .expires(Duration::from_secs(10))
        .messages()
        .await?;
    let message = batch.next().await.ok_or("missing delivery")??;
    let metadata = message.info()?;
    assert_eq!(metadata.delivered > 1, redelivery);
    assert_eq!(message.subject.as_str(), SUBJECT);
    let event = record_stream_message(
        StreamMessage {
            subject: message.subject.clone(),
            sequence: metadata.stream_sequence,
            headers: message.headers.clone().ok_or("missing headers")?,
            payload: message.payload.clone(),
            time: metadata.published,
        },
        ORDER,
    )?;
    Ok((message, event))
}

async fn projection_controls(history: &[StreamEvent]) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = open(&dir.path().join("controls.db"))?;
    let mut corrupt = history[0].clone();
    corrupt.event.content.clear();
    let failure = apply(&mut db, &corrupt, std::slice::from_ref(&corrupt)).unwrap_err();
    assert!(failure.is::<checkout_verification::InvalidEnvelope>());
    assert_eq!(view(&db)?, (State::New, None));
    assert!(trace(&db)?.is_empty());

    let mut sparse = history.to_vec();
    for (entry, position) in sparse.iter_mut().zip([1, 17, 1 << 63, u64::MAX]) {
        entry.stream_position = StreamPosition::try_new(position)?;
    }
    for entry in &sparse {
        assert_eq!(apply(&mut db, entry, &sparse)?, Outcome::Applied);
    }
    assert_eq!(
        apply(&mut db, &sparse[0], &sparse)?,
        Outcome::AlreadyApplied
    );
    assert_eq!(view(&db)?, (State::Captured, Some(u64::MAX)));
    assert_eq!(
        trace(&db)?,
        [
            Event::Requested,
            Event::TimedOut,
            Event::Authorized,
            Event::Captured
        ]
    );
    #[cfg(feature = "postgres")]
    if let Ok(url) = env::var("CHECKOUT_POSTGRES_URL") {
        support::postgres::project(&history, &url).await?;
    }
    Ok(())
}

#[tokio::test]
async fn checkout_survives_conflict_rollback_and_lost_ack() -> Result<()> {
    // CHECKOUT_NATS_URL must point to a fresh, isolated JetStream account.
    // Without it, the embedded server keeps this test self-contained.
    let (js, _embedded_server) = match env::var("CHECKOUT_NATS_URL") {
        Ok(url) => {
            let client = async_nats::connect(url).await?;
            (jetstream::new(client), None)
        }
        Err(env::VarError::NotPresent) => {
            let server = JetStreamTestServer::start_with_atomic_batches().await;
            (server.jetstream().await, Some(server))
        }
        Err(error) => return Err(error.into()),
    };
    let stream = js
        .create_stream(jetstream::stream::Config {
            name: "CHECKOUT".into(),
            subjects: vec![SUBJECT.into()],
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await?;
    let snapshots = js
        .create_key_value(jetstream::kv::Config {
            bucket: "CHECKOUT_SNAPSHOTS".into(),
            ..Default::default()
        })
        .await?;
    let store = JetStreamStore::builder(js, stream.clone(), snapshots)
        .with_subject_resolver(OrderSubject(None));
    let history = write(&store).await?;
    assert_marshalled(&history)?;
    let consumer = stream
        .create_consumer(pull::Config {
            durable_name: Some(CONSUMER.into()),
            filter_subject: SUBJECT.into(),
            ack_policy: AckPolicy::Explicit,
            ack_wait: Duration::from_secs(2),
            max_ack_pending: 1,
            ..Default::default()
        })
        .await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("payments.db");
    let mut db = open(&path)?;
    assert_eq!(
        apply(&mut db, &history[1], &history)
            .unwrap_err()
            .to_string(),
        "delivery differs from next retained envelope"
    );
    let (delivery, first) = receive(&consumer, false).await?;
    assert_eq!(apply(&mut db, &first, &history)?, Outcome::Applied);
    drop((delivery, consumer, db));

    let mut db = open(&path)?;
    let consumer: PullConsumer = stream.get_consumer(CONSUMER).await?;
    let (delivery, repeated) = receive(&consumer, true).await?;
    assert_eq!(repeated, first);
    assert_eq!(
        apply(&mut db, &repeated, &history)?,
        Outcome::AlreadyApplied
    );
    let mut changed = repeated;
    changed.event.content.clear();
    assert_eq!(
        apply(&mut db, &changed, &history).unwrap_err().to_string(),
        "conflicting redelivery"
    );
    delivery.double_ack().await?;

    let (delivery, second) = receive(&consumer, false).await?;
    db.execute_batch(
        "CREATE TEMP TRIGGER fail_checkpoint BEFORE UPDATE ON payments
                      BEGIN SELECT RAISE(ABORT, 'checkpoint unavailable'); END;",
    )?;
    assert_eq!(
        apply(&mut db, &second, &history).unwrap_err().to_string(),
        "checkpoint unavailable"
    );
    assert_eq!(
        view(&db)?,
        (State::Pending, Some(first.stream_position.as_u64()))
    );
    assert_eq!(trace(&db)?, [Event::Requested]);
    drop(db);
    delivery.ack_with(AckKind::Nak(None)).await?;

    let mut db = open(&path)?;
    assert_eq!(trace(&db)?, [Event::Requested]);
    for (entry, redelivered) in history[1..].iter().zip([true, false, false]) {
        let (delivery, actual) = receive(&consumer, redelivered).await?;
        assert_eq!(actual.event, entry.event);
        assert_eq!(apply(&mut db, &actual, &history)?, Outcome::Applied);
        delivery.double_ack().await?;
    }
    let info = stream.consumer_info(CONSUMER).await?;
    assert_eq!(info.num_ack_pending, 0);
    assert_eq!(info.num_pending, 0);
    assert_eq!(
        view(&db)?,
        (State::Captured, Some(info.ack_floor.stream_sequence))
    );
    let events = trace(&db)?;
    assert_eq!(
        events,
        [
            Event::Requested,
            Event::TimedOut,
            Event::Authorized,
            Event::Captured
        ]
    );

    let mut rebuilt = open(&dir.path().join("rebuilt.db"))?;
    let replay = store
        .read_stream(ReadStreamRequest {
            stream_id: ORDER,
            from: ReadFrom::Beginning,
        })
        .await?;
    assert_eq!(replay.events, history);
    for entry in &replay.events {
        assert_eq!(
            apply(&mut rebuilt, entry, &replay.events)?,
            Outcome::Applied
        );
    }
    assert_eq!(view(&db)?, view(&rebuilt)?);
    assert_eq!(events, trace(&rebuilt)?);
    projection_controls(&history).await?;
    println!("CHECKOUT_TRACE {}", serde_json::to_string(&events)?);
    Ok(())
}
