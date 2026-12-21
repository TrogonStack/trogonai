use super::*;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct NativeDirectory(PathBuf);

impl NativeDirectory {
    fn new() -> Self {
        let parent = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                "trogonai-subscription-restart-{}-{sequence}",
                std::process::id()
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private subscription fixture: {error}"),
            }
        }
    }

    fn store(&self) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&self.0).unwrap()),
                Arc::new(FixedClock::new()),
                Arc::new(BlockingTimer),
                trogonai_harness_host::CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .unwrap(),
        )
    }
}

impl Drop for NativeDirectory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn deferred_deliveries_generation_and_tombstone_survive_independent_native_store_handles() {
    block_on(async {
        let directory = NativeDirectory::new();
        let store = directory.store();
        let (claim, inbox) = active(store.clone()).await;
        let first = inbox
            .accept(event(1, "native durable observation"), UnixMillis::new(1))
            .await
            .unwrap();
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal.snapshot().await.unwrap();
        drop(journal);
        drop(inbox);
        drop(store);

        let reopened = directory.store();
        let successor = reopened
            .claim(request("native-successor", Some(claim.epoch())))
            .await
            .unwrap();
        let inbox = SubscriptionInbox::new(reopened.clone(), id(), producer(), binding(1));
        assert_eq!(inbox.pending().await.unwrap(), vec![first.clone()]);
        assert_eq!(
            inbox.inspect(&subscription()).await.unwrap().registration.generation,
            generation(1)
        );
        assert_eq!(
            inbox
                .accept(event(1, "native durable observation"), UnixMillis::new(2))
                .await
                .unwrap(),
            first.clone()
        );
        assert_eq!(
            inbox
                .apply_ready(&successor, limit(1), UnixMillis::new(2))
                .await
                .unwrap()
                .applied,
            vec![first.clone()]
        );
        inbox.cancel(&successor, &subscription()).await.unwrap();
        drop(inbox);
        drop(reopened);

        let fresh = directory.store();
        let restored = SubscriptionInbox::new(fresh, id(), producer(), binding(1));
        assert_eq!(
            restored.inspect(&subscription()).await.unwrap().status,
            SubscriptionStatus::LocallyRevoked
        );
        assert!(restored.pending().await.unwrap().is_empty());
        assert_eq!(
            restored
                .accept(event(1, "native durable observation"), UnixMillis::new(3))
                .await
                .unwrap(),
            first
        );
        assert_eq!(
            restored
                .accept(event(2, "late after native restart"), UnixMillis::new(3))
                .await,
            Err(SubscriptionError::Closed)
        );
    });
}
