//! Scope policy survives independently admitted native store handles.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::scope_lifecycle::ScopeAdminStore;
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdmin, ScopeChange, ScopeChangeId, ScopeDisposition, ScopeGeneration,
};
use trogonai_harness_host::test_support::scope_lifecycle as cases;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::ContentHash;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct NativeFixture(PathBuf, Arc<FixedClock>);

impl NativeFixture {
    fn new() -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let index = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("trogonai-scope-lifecycle-{}-{index}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path, Arc::new(FixedClock::new())),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private scope fixture: {error}"),
            }
        }
    }

    fn concrete(&self) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&self.0).unwrap()),
                self.1.clone(),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .unwrap(),
        )
    }
}

impl cases::Fixture for NativeFixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        self.concrete()
    }
    fn admin_store(&self) -> Arc<dyn ScopeAdminStore> {
        self.concrete()
    }
}

impl Drop for NativeFixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

trogonai_harness_host::scope_cases!(NativeFixture::new());

#[test]
fn native_state_refuses_an_authority_without_its_policy_records() {
    futures_executor::block_on(async {
        let fixture = NativeFixture::new();
        let id = JournalId::new("native-scope-format").unwrap();
        ScopeAdmin::new(fixture.concrete(), id.clone())
            .change(ScopeChange {
                id: ScopeChangeId::new("host-stop").unwrap(),
                expected: ScopeGeneration::initial(),
                disposition: ScopeDisposition::Stopped,
            })
            .await
            .expect("actual durable host scope mutation");
        let path = fixture
            .0
            .join(format!("journal-{}.json", ContentHash::of(id.as_str().as_bytes())));
        let bytes = std::fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            value["authority"].get("scope").is_some(),
            "the policy lives in the authority"
        );
        for strip in ["scope", "authority"] {
            let mut invalid = value.clone();
            match strip {
                "scope" => invalid["authority"].as_object_mut().unwrap().remove("scope"),
                _ => invalid.as_object_mut().unwrap().remove("authority"),
            };
            std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
            assert!(
                fixture.concrete().load(&id, LoadBounds::default()).await.is_err(),
                "state without its {strip} is refused, not read as active"
            );
        }
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            fixture.concrete().scope_status(&id).await.unwrap().disposition,
            ScopeDisposition::Stopped
        );
    });
}
