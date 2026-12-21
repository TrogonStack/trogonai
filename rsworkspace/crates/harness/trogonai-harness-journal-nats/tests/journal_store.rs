//! The JetStream store holds to the journal store contract, and refuses
//! writers from an incarnation that has been retired.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/nats.rs"]
mod nats;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use trogonai_harness_host::handoff::{ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::test_support::block_on;
use trogonai_harness_host::test_support::journal_store::{Fixture, append_all};
use trogonai_harness_journal_nats::JetStreamJournalStore;
use trogonai_harness_types::UnixMillis;

fn id() -> JournalId {
    JournalId::new("session.with.dots and spaces").unwrap()
}

/// A store whose takeovers are host claims, each superseding the last.
struct NatsFixture {
    nats: nats::Nats,
    store: JetStreamJournalStore,
    claims: Arc<Mutex<HashMap<JournalId, JournalEpoch>>>,
}

impl NatsFixture {
    fn new() -> Self {
        let nats = nats::Nats::start();
        Self {
            store: nats.store(),
            nats,
            claims: Arc::default(),
        }
    }
}

impl Fixture for NatsFixture {
    fn store(&self) -> &dyn JournalStore {
        &self.store
    }

    fn takeover(&self, id: &JournalId) -> impl Future<Output = Result<JournalCursor, JournalStoreError>> + Send {
        let (store, claims, id) = (self.store.clone(), self.claims.clone(), id.clone());
        async move {
            let predecessor = claims.lock().unwrap().get(&id).copied();
            let worker = format!("takeover-{}", predecessor.map_or(0, JournalEpoch::get));
            let claim = store
                .claim(ClaimRequest {
                    journal_id: id.clone(),
                    worker: WorkerId::new(worker).unwrap(),
                    predecessor,
                    deadline: UnixMillis::new(60_000),
                    recovery_limit: RecoveryLimit::default(),
                })
                .await
                .map_err(|error| match error {
                    HandoffError::Storage(error) => error,
                    _ => JournalStoreError::Fenced,
                })?;
            claims.lock().unwrap().insert(id.clone(), claim.epoch());
            Ok(store.load(&id, LoadBounds::default()).await?.cursor)
        }
    }
}

trogonai_harness_host::journal_store_cases!(block_on, async { NatsFixture::new() });

#[test]
fn concurrent_writers_from_one_cursor_land_exactly_one_event() {
    let fixture = NatsFixture::new();
    let store = Arc::new(fixture.store.clone());
    fixture.nats.block_on(async {
        let cursor = append_all(store.as_ref(), &id(), &[b"first"]).await;
        let writers = (0..8).map(|writer| {
            let store = store.clone();
            tokio::spawn(async move { store.append(&id(), cursor, format!("writer-{writer}").as_bytes()).await })
        });
        let mut landed = 0;
        for writer in writers {
            match writer.await.unwrap() {
                Ok(receipt) => {
                    landed += 1;
                    assert_eq!(receipt, cursor.successor().unwrap());
                }
                Err(error) => assert!(
                    matches!(error, JournalStoreError::Fenced | JournalStoreError::ConflictingAppend),
                    "{error:?}"
                ),
            }
        }
        assert_eq!(landed, 1);
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap().events.len(), 2);
    });
}

#[test]
fn a_sealed_incarnation_refuses_its_writers() {
    let fixture = NatsFixture::new();
    let store = &fixture.store;
    let context = fixture.nats.context();
    block_on(async {
        let cursor = append_all(store, &id(), &[b"before the rebuild"]).await;
        let mut sealed = nats::incarnation().stream_config(1);
        sealed.sealed = true;
        fixture.nats.block_on(context.update_stream(sealed)).unwrap();

        assert_eq!(
            store.append(&id(), cursor, b"after").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            fixture.takeover(&id()).await,
            Err(JournalStoreError::Fenced),
            "a sealed stream takes no claim either"
        );
        let reopened = fixture.nats.block_on(JetStreamJournalStore::open(
            context,
            nats::incarnation(),
            fixture.nats.clock(),
        ));
        assert_eq!(reopened.unwrap_err(), JournalStoreError::Fenced);
        let load = store.load(&id(), LoadBounds::default()).await.unwrap();
        assert_eq!(load.events, [b"before the rebuild".to_vec()]);
    });
}

/// A restore brings back the backup's stream sequences, so a guard read
/// before it can match again afterwards. A writer that reads its head after
/// the swap finds its stream gone; one that read it before is refused by
/// `Nats-Expected-Stream` (see the unit tests of the refusal mapping).
#[test]
fn a_writer_is_refused_by_a_replacement_stream_on_its_subjects() {
    let fixture = NatsFixture::new();
    let context = fixture.nats.context();
    block_on(async {
        let cursor = append_all(&fixture.store, &id(), &[b"one"]).await;
        let replacement = fixture.nats.block_on(async {
            context.delete_stream("JOURNALS_I1").await.unwrap();
            JetStreamJournalStore::create(
                context,
                nats::config("JOURNALS_I2", "journals.i1"),
                1,
                fixture.nats.clock(),
            )
            .await
            .unwrap()
        });
        append_all(&replacement, &id(), &[b"one"]).await;

        let stale = fixture.store.append(&id(), cursor, b"stale").await;
        assert!(
            matches!(stale, Err(JournalStoreError::Fenced | JournalStoreError::Unavailable)),
            "{stale:?}"
        );
        assert_eq!(
            replacement.load(&id(), LoadBounds::default()).await.unwrap().events,
            [b"one".to_vec()]
        );
    });
}

#[test]
fn records_past_the_server_payload_are_refused_before_sending() {
    let fixture = NatsFixture::new();
    let store = &fixture.store;
    block_on(async {
        let limit = store.max_record_bytes();
        assert!(limit > 0 && limit < 1024 * 1024, "{limit}");
        let cursor = append_all(store, &id(), &[]).await;
        assert_eq!(
            store.append(&id(), cursor, &vec![0; limit + 1]).await,
            Err(JournalStoreError::Invalid)
        );
        let receipt = store.append(&id(), cursor, &vec![0; limit]).await.unwrap();
        assert_eq!(
            store.checkpoint(&id(), receipt, &vec![0; limit + 1]).await,
            Err(JournalStoreError::Invalid)
        );
    });
}

#[test]
fn a_store_needs_a_stream_binding_its_subjects() {
    let nats = nats::Nats::start();
    let open = |config| nats.block_on(JetStreamJournalStore::open(nats.context(), config, nats.clock()));
    assert_eq!(
        open(nats::config("MISSING", "journals.i1")).unwrap_err(),
        JournalStoreError::Unavailable
    );
    assert_eq!(
        open(nats::config("JOURNALS_I1", "journals.other")).unwrap_err(),
        JournalStoreError::Invalid
    );
}

/// A stored authority record never changes, so one that does not decode is
/// refused for good, not answered as an outage the holder retries until its
/// deadline.
#[test]
fn an_authority_record_that_does_not_decode_is_refused_not_retried() {
    let fixture = NatsFixture::new();
    let store = &fixture.store;
    block_on(async {
        let claim = store
            .claim(ClaimRequest {
                journal_id: id(),
                worker: WorkerId::new("holder").unwrap(),
                predecessor: None,
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            })
            .await
            .unwrap();
        fixture.nats.block_on(async {
            let context = fixture.nats.context();
            let stream = context.get_stream("JOURNALS_I1").await.unwrap();
            let record = stream.get_last_raw_message_by_subject("journals.i1.>").await.unwrap();
            // The same record on the same head, in a shape the store does not know.
            let mut headers = async_nats::HeaderMap::new();
            for (name, values) in record.headers.iter() {
                let name: &str = name.as_ref();
                if !name.starts_with("Nats-") {
                    headers.insert(name, values[0].as_str());
                }
            }
            context
                .publish_with_headers(record.subject, headers, r#"{"recoveries":0}"#.into())
                .await
                .unwrap()
                .await
                .unwrap();
        });

        let refused = HandoffError::Storage(JournalStoreError::Invalid);
        assert_eq!(store.check(&claim), Err(refused));
        assert_eq!(store.confirm_claim(&claim, ClaimAccess::Execution).await, Err(refused));
        assert_eq!(
            fixture.nats.store().scope_status(&id()).await,
            Err(refused),
            "a fresh handle refuses it too"
        );
    });
}

/// A claim's revocation reaches a waiter on another handle without waiting
/// for the claim's deadline.
#[test]
fn a_successor_claim_wakes_a_waiter_on_another_handle() {
    let fixture = NatsFixture::new();
    let (holder, successor) = (fixture.nats.store(), fixture.nats.store());
    block_on(async {
        let request = |worker: &str, predecessor| ClaimRequest {
            journal_id: id(),
            worker: WorkerId::new(worker).unwrap(),
            predecessor,
            deadline: UnixMillis::new(60_000),
            recovery_limit: RecoveryLimit::default(),
        };
        let first = holder.claim(request("first", None)).await.unwrap();
        let waiting = {
            let (holder, first) = (holder.clone(), first.clone());
            fixture.nats.spawn(async move { holder.revoked(&first).await })
        };
        successor.claim(request("second", Some(first.epoch()))).await.unwrap();
        fixture
            .nats
            .block_on(async { tokio::time::timeout(std::time::Duration::from_millis(500), waiting).await })
            .expect("the waiter wakes on the successor's record, not on its poll")
            .unwrap();
    });
}

/// A waiter its caller stops polling stops waiting too: dropping the future
/// ends the work on the store's runtime instead of leaving it to pull until
/// the claim is revoked.
#[test]
fn a_dropped_waiter_stops_waiting() {
    let fixture = NatsFixture::new();
    let store = fixture.nats.store();
    let consumers = || {
        fixture.nats.block_on(async {
            let mut stream = fixture.nats.context().get_stream("JOURNALS_I1").await.unwrap();
            stream.info().await.unwrap().state.consumer_count
        })
    };
    block_on(async {
        let claim = store
            .claim(ClaimRequest {
                journal_id: id(),
                worker: WorkerId::new("waiting").unwrap(),
                predecessor: None,
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            })
            .await
            .unwrap();
        let waiting = fixture.nats.spawn({
            let store = store.clone();
            async move { store.revoked(&claim).await }
        });
        let mut waited = 0;
        while consumers() == 0 && waited < 50 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            waited += 1;
        }
        assert_eq!(consumers(), 1, "the waiter waits on one consumer");
        waiting.abort();
        // A consumer nobody pulls from expires after async-nats' fixed 30s
        // ordered-consumer inactivity threshold; one a leaked task still
        // pulls from would stay until the claim is revoked.
        let mut waited = 0;
        while consumers() != 0 && waited < 45 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            waited += 1;
        }
        assert_eq!(consumers(), 0, "dropping the waiter ends its wait");
    });
}
