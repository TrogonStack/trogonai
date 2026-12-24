use super::*;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;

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
                "trogonai-session-subscription-{}-{sequence}",
                std::process::id()
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private subscription fixture: {error}"),
            }
        }
    }

    fn store(&self) -> Arc<dyn HandoffStore> {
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
fn reopening_native_storage_reconstructs_one_subscription_continuation_without_its_old_host() {
    block_on(async {
        let directory = NativeDirectory::new();
        let fixture = Fixture::seed(directory.store(), 37).await;
        recover_once(fixture, || directory.store()).await;
    });
}
