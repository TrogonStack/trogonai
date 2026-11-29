//! The native durable store holds to the worker claim contract, through
//! independently opened handles.

#![cfg(unix)]

use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::test_support::claims as cases;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct NativeFixture {
    path: PathBuf,
    clock: Arc<FixedClock>,
}

impl NativeFixture {
    fn new() -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).expect("native temporary root");
        loop {
            let number = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("trogonai-claims-{}-{number}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    return Self {
                        path,
                        clock: Arc::new(FixedClock::new()),
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private fixture directory: {error}"),
            }
        }
    }
}

impl cases::Fixture for NativeFixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&self.path).expect("independent native handle")),
                self.clock.clone(),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .expect("bounded native configuration"),
        )
    }
    fn clock(&self) -> Arc<FixedClock> {
        self.clock.clone()
    }
}

impl Drop for NativeFixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            if std::thread::panicking() {
                eprintln!("native claims cleanup failed: {error}");
            } else {
                panic!("native claims cleanup failed: {error}");
            }
        }
    }
}

trogonai_harness_host::claim_cases!(NativeFixture::new());
