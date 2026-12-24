use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use futures_util::lock::Mutex;
use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::SessionId;

use crate::authority::AuthorityClaim;
use crate::lifecycle::Lifecycle;
use crate::store::options::Options;

use super::super::Session;
use super::*;

async fn open_store() -> ProfileStore {
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root("/home/p", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);
    ProfileStore::open(&roots, Path::new("/home/p"), Options::default())
        .await
        .expect("a fresh home opens cleanly")
}

struct CatalogAlwaysAdmits;

#[async_trait::async_trait(?Send)]
impl OwnerCatalogVerifier for CatalogAlwaysAdmits {
    async fn verify_owner_catalog_claim(
        &self,
        _claim: &crate::authority::OwnerCatalogAuthorityClaim,
    ) -> Result<(), StoreError> {
        Ok(())
    }
}

fn inspect_request(session_id: SessionId, authority: Option<AuthorityClaim>) -> InspectRequest {
    InspectRequest { session_id, authority }
}

#[test]
fn inspect_of_a_missing_session_is_not_found() {
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = SessionId::new("missing-session").expect("a session id");
        let request = inspect_request(session_id.clone(), None);
        let catalog = CatalogAlwaysAdmits;
        let processes = UnavailableProcesses;
        let now = UnixMillis::new(0);

        let outcome = inspect(&mut registry, &mut profile, &request, &catalog, &processes, now).await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Inspect);
                assert_eq!(failure.code, StructuredErrorCode::SessionNotFound);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

#[test]
fn inspect_of_a_resident_session_without_an_authority_claim_is_authority_denied() {
    // `Session::for_tests` blocks on its own executor internally, so it
    // is built before entering this test's own `block_on`, matching the
    // same note on `supported_registry`'s own `wait` tests.
    let session_id = SessionId::new("resident-session").expect("a session id");
    let session = Rc::new(Mutex::new(Session::for_tests(
        session_id.clone(),
        Lifecycle::Running,
        true,
    )));
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        registry.reserve(session).await.expect("an empty table always has room");
        let mut profile = open_store().await;
        let request = inspect_request(session_id.clone(), None);
        let catalog = CatalogAlwaysAdmits;
        let processes = UnavailableProcesses;
        let now = UnixMillis::new(0);

        let outcome = inspect(&mut registry, &mut profile, &request, &catalog, &processes, now).await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Inspect);
                assert_eq!(failure.code, StructuredErrorCode::AuthorityDenied);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}
