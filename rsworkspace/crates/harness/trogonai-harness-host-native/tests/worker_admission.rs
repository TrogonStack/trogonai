//! Atomic worker admission through independently opened native store handles.

#![cfg(unix)]

use cases::Fixture as _;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::handoff::{ClaimRequest, RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::{JournalId, JournalStoreError, LoadBounds};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::test_support::worker_admission as cases;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::{ContentHash, UnixMillis};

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
            let path = root.join(format!("trogonai-worker-admission-{}-{number}", std::process::id()));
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
                eprintln!("native admission cleanup failed: {error}");
            } else {
                panic!("native admission cleanup failed: {error}");
            }
        }
    }
}

trogonai_harness_host::admission_cases!(NativeFixture::new());
trogonai_harness_host::claim_cases!(NativeFixture::new());

#[test]
fn admission_format_versions_refuse_ambiguous_legacy_or_missing_authority_fields() {
    futures_executor::block_on(async {
        let fixture = NativeFixture::new();
        let id = JournalId::new("format-compatibility").expect("journal identity");
        fixture
            .store()
            .claim(ClaimRequest {
                journal_id: id.clone(),
                worker: WorkerId::new("source").expect("worker identity"),
                predecessor: None,
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            })
            .await
            .expect("legacy data without admissions remains readable");
        let path = fixture
            .path
            .join(format!("journal-{}.json", ContentHash::of(id.as_str().as_bytes())));
        let original = std::fs::read(&path).expect("actual native legacy state");
        let value: serde_json::Value = serde_json::from_slice(&original).expect("native state encoding");
        assert_eq!(value["version"], 1);
        assert!(value.get("admissions").is_none());
        for (version, admissions) in [
            (1, Some(serde_json::json!([]))),
            (1, Some(serde_json::Value::Null)),
            (2, None),
            (2, Some(serde_json::Value::Null)),
            (3, Some(serde_json::json!([]))),
        ] {
            let mut invalid = value.clone();
            invalid["version"] = serde_json::json!(version);
            if let Some(admissions) = admissions {
                invalid["admissions"] = admissions;
            }
            std::fs::write(
                &path,
                serde_json::to_vec(&invalid).expect("versioned native compatibility fixture"),
            )
            .expect("replace only disposable native fixture");
            assert_eq!(
                fixture.store().load(&id, LoadBounds::default()).await,
                Err(JournalStoreError::Invalid),
                "authority-bearing native format must refuse ambiguous version {version}"
            );
        }
        std::fs::write(&path, original).expect("restore exact legacy fixture bytes");
        fixture
            .store()
            .load(&id, LoadBounds::default())
            .await
            .expect("legacy compatibility control");
    });
}
