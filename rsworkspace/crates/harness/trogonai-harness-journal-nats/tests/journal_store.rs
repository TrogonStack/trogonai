//! The JetStream store holds to the journal store contract, and refuses
//! writers from an incarnation that has been retired.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Arc;

use async_nats::jetstream;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::test_support::journal_store::{Fixture, append_all};
use trogonai_harness_journal_nats::{
    JetStreamJournalStore, JournalStreamConfig, JournalStreamName, JournalSubjectPrefix,
};

fn block_on(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future);
}

fn config(stream: &str, prefix: &str) -> JournalStreamConfig {
    JournalStreamConfig::new(
        JournalStreamName::new(stream).unwrap(),
        JournalSubjectPrefix::new(prefix).unwrap(),
    )
}

/// The incarnation every fixture starts on.
fn incarnation() -> JournalStreamConfig {
    config("JOURNALS_I1", "journals.i1")
}

fn id() -> JournalId {
    JournalId::new("session.with.dots and spaces").unwrap()
}

struct NatsFixture {
    server: JetStreamTestServer,
    store: JetStreamJournalStore,
}

impl NatsFixture {
    async fn start() -> Self {
        let server = JetStreamTestServer::start().await;
        let store = JetStreamJournalStore::create(server.jetstream().await, incarnation(), 1)
            .await
            .unwrap();
        Self { server, store }
    }
}

impl Fixture for NatsFixture {
    fn store(&self) -> &dyn JournalStore {
        &self.store
    }

    fn takeover(&self, id: &JournalId) -> impl Future<Output = Result<JournalCursor, JournalStoreError>> + Send {
        self.store.takeover(id)
    }
}

trogonai_harness_host::journal_store_cases!(block_on, NatsFixture::start());

#[test]
fn concurrent_writers_from_one_cursor_land_exactly_one_event() {
    block_on(async {
        let fixture = NatsFixture::start().await;
        let store = Arc::new(fixture.store.clone());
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
    block_on(async {
        let fixture = NatsFixture::start().await;
        let context = fixture.server.jetstream().await;
        let cursor = append_all(&fixture.store, &id(), &[b"before the rebuild"]).await;
        let mut sealed = incarnation().stream_config(1);
        sealed.sealed = true;
        context.update_stream(sealed).await.unwrap();

        assert_eq!(
            fixture.store.append(&id(), cursor, b"after").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(fixture.store.takeover(&id()).await, Err(JournalStoreError::Fenced));
        assert_eq!(
            JetStreamJournalStore::open(context, incarnation()).await.unwrap_err(),
            JournalStoreError::Fenced
        );
        let load = fixture.store.load(&id(), LoadBounds::default()).await.unwrap();
        assert_eq!(load.events, [b"before the rebuild".to_vec()]);
    });
}

/// A restore brings back the backup's stream sequences, so a guard read
/// before it can match again afterwards. A writer that reads its head after
/// the swap finds its stream gone; one that read it before is refused by
/// `Nats-Expected-Stream` (see the unit tests of the refusal mapping).
#[test]
fn a_writer_is_refused_by_a_replacement_stream_on_its_subjects() {
    block_on(async {
        let fixture = NatsFixture::start().await;
        let context = fixture.server.jetstream().await;
        let cursor = append_all(&fixture.store, &id(), &[b"one"]).await;
        context.delete_stream("JOURNALS_I1").await.unwrap();
        let replacement = JetStreamJournalStore::create(context, config("JOURNALS_I2", "journals.i1"), 1)
            .await
            .unwrap();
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
    block_on(async {
        let fixture = NatsFixture::start().await;
        let store = &fixture.store;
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
    block_on(async {
        let server = JetStreamTestServer::start().await;
        let context: jetstream::Context = server.jetstream().await;
        assert_eq!(
            JetStreamJournalStore::open(context.clone(), config("MISSING", "journals.i1"))
                .await
                .unwrap_err(),
            JournalStoreError::Unavailable
        );
        JetStreamJournalStore::create(context.clone(), incarnation(), 1)
            .await
            .unwrap();
        assert_eq!(
            JetStreamJournalStore::open(context, config("JOURNALS_I1", "journals.other"))
                .await
                .unwrap_err(),
            JournalStoreError::Invalid
        );
    });
}
