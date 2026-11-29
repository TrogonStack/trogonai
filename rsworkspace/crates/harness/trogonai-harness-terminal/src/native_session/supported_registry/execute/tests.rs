use std::num::NonZeroU64;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use futures_executor::block_on;
use futures_util::lock::Mutex;
use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::NoProcessLineage;
use trogonai_harness_types::SessionId;

use crate::attention::ActorRole;
use crate::authority::{
    AuthorityClaim, AuthorityGeneration, HolderProof, OwnerCatalogAuthorityClaim, Principal, TerminalLifetime,
    TransportRole,
};
use crate::cursor::RawCursor;
use crate::input::{ClosePolicy, Signal};
use crate::lifecycle::Lifecycle;
use crate::render::Dimensions;
use crate::request::{
    CloseRequest, InspectRequest, ListFilters, ReadRequest, ResizeRequest, ScreenRequest, SignalRequest, StartRequest,
    WaitRequest, WriteIntent, WriteRequest,
};
use crate::store::durable_session::StoreError;
use crate::store::options::Options;
use crate::text::AuthorityText;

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
    async fn verify_owner_catalog_claim(&self, _claim: &OwnerCatalogAuthorityClaim) -> Result<(), StoreError> {
        Ok(())
    }
}

fn session_id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn a_cursor() -> RawCursor {
    RawCursor::new(NonZeroU64::new(1).expect("nonzero"), 0)
}

/// Any well-formed claim. The tests that need one (Write's cancellation
/// short-circuit) never reach an authorization check, so this need only
/// compile, not describe a real grant.
fn a_claim() -> AuthorityClaim {
    AuthorityClaim {
        principal: Principal {
            profile_user: AuthorityText::new("p").expect("well-formed text"),
            durable_session_id: session_id("resident-session"),
            workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
            cwd: AuthorityText::new("/workspace").expect("well-formed text"),
            transport_role: TransportRole::Interactive,
            backend: crate::shell::Backend::Native,
            lifetime: TerminalLifetime::Session,
        },
        actor: ActorRole::Human,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7u8; 32]).expect("nonzero"),
        process_owner: None,
    }
}

/// Runs `request` with every seam a fake.
async fn run(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    request: ActionRequest,
    cancel: &CancelToken,
) -> ActionOutcome {
    let seams = registry::test_seams();
    match begin_authorized(
        registry,
        profile,
        request,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &NoProcessLineage,
        seams.clock,
        seams.timer,
        cancel,
        seams.tmux,
        UnixMillis::new(0),
    )
    .await
    {
        Step::Done(outcome) => outcome,
        Step::Pending(_) => panic!("this dispatcher test only exercises single-step actions"),
    }
}

fn assert_not_found(outcome: ActionOutcome, action: Action, session_id: SessionId) {
    match outcome {
        ActionOutcome::Failure(failure) => {
            assert_eq!(failure.action, action);
            assert_eq!(failure.code, StructuredErrorCode::SessionNotFound);
            assert_eq!(failure.session_id, Some(session_id));
        }
        ActionOutcome::Success(_) => panic!("expected a failure"),
    }
}

fn assert_authority_denied(outcome: ActionOutcome, action: Action, session_id: SessionId) {
    match outcome {
        ActionOutcome::Failure(failure) => {
            assert_eq!(failure.action, action);
            assert_eq!(failure.code, StructuredErrorCode::AuthorityDenied);
            assert_eq!(failure.session_id, Some(session_id));
        }
        ActionOutcome::Success(_) => panic!("expected a failure"),
    }
}

#[test]
fn read_of_a_missing_session_is_not_found() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Read(ReadRequest {
            session_id: session_id.clone(),
            cursor: a_cursor(),
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_not_found(outcome, Action::Read, session_id);
    });
}

#[test]
fn screen_of_a_missing_session_is_not_found() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Screen(ScreenRequest {
            session_id: session_id.clone(),
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_not_found(outcome, Action::Screen, session_id);
    });
}

#[test]
fn close_of_a_missing_session_is_not_found() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Close(CloseRequest {
            session_id: session_id.clone(),
            policy: ClosePolicy::Graceful,
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_not_found(outcome, Action::Close, session_id);
    });
}

#[test]
fn inspect_of_a_missing_session_is_not_found() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Inspect(InspectRequest {
            session_id: session_id.clone(),
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_not_found(outcome, Action::Inspect, session_id);
    });
}

#[test]
fn wait_for_a_missing_session_is_not_found() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Wait(WaitRequest {
            session_id: session_id.clone(),
            return_when: crate::ReturnCondition::Started,
            safety_ceiling_ms: NonZeroU64::new(1).expect("nonzero"),
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_not_found(outcome, Action::Wait, session_id);
    });
}

#[test]
fn list_without_an_owner_authority_is_authority_denied() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let request = ActionRequest::List(ListFilters {
            task_id: None,
            workspace_root: None,
            lifecycle: None,
            backend: None,
            owner_authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::List);
                assert_eq!(failure.code, StructuredErrorCode::AuthorityDenied);
                assert_eq!(failure.session_id, None);
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

#[test]
fn write_without_an_authority_claim_is_authority_denied() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Write(WriteRequest {
            session_id: session_id.clone(),
            intent: WriteIntent::Acquire,
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_authority_denied(outcome, Action::Write, session_id);
    });
}

#[test]
fn signal_without_an_authority_claim_is_authority_denied() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Signal(SignalRequest {
            session_id: session_id.clone(),
            signal: Signal::Interrupt,
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_authority_denied(outcome, Action::Signal, session_id);
    });
}

#[test]
fn resize_without_an_authority_claim_is_authority_denied() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let session_id = session_id("missing-session");
        let request = ActionRequest::Resize(ResizeRequest {
            session_id: session_id.clone(),
            dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
            authority: None,
        });

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        assert_authority_denied(outcome, Action::Resize, session_id);
    });
}

#[test]
fn write_short_circuits_on_a_cancelled_token_before_touching_the_resident_session() {
    let session_id = session_id("resident-session");
    let session = Rc::new(Mutex::new(Session::for_tests(
        session_id.clone(),
        Lifecycle::Running,
        true,
    )));
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        registry.reserve(session).await.expect("an empty table always has room");
        let mut profile = open_store().await;
        let request = ActionRequest::Write(WriteRequest {
            session_id: session_id.clone(),
            intent: WriteIntent::Acquire,
            authority: Some(a_claim()),
        });
        let cancel = CancelToken::new();
        cancel.cancel();

        let outcome = run(&mut registry, &mut profile, request, &cancel).await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Write);
                assert_eq!(failure.code, StructuredErrorCode::Cancelled);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

fn a_start_request() -> StartRequest {
    StartRequest::new(
        crate::text::AbsolutePath::new("/workspace").expect("well-formed path"),
        crate::request::StartTarget::Shell { wait: None },
        crate::shell::ShellSpec::UserLogin,
        crate::shell::Backend::Native,
        None,
        None,
        None,
    )
    .expect("no persistence means no mismatch is possible")
}

#[test]
fn start_without_persistence_is_authority_denied() {
    block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let request = ActionRequest::Start(Box::new(a_start_request()));

        let outcome = run(&mut registry, &mut profile, request, &CancelToken::new()).await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Start);
                assert_eq!(failure.code, StructuredErrorCode::AuthorityDenied);
                assert_eq!(failure.session_id, None);
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}
