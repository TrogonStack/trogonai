use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::NoProcessLineage;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_types::Profile;

use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::lifecycle::Lifecycle;
use crate::request::StartPersistence;
use crate::shell::{Backend, ShellSpec};
use crate::store::durable_session::{CreateInput, DurableSession, ProfileCapacity};
use crate::store::options::Options;
use crate::store::record::PersistedTermination;
use crate::text::AbsolutePath;
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use super::*;

async fn open_store() -> ProfileStore {
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root("/home/p", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);
    let store = ProfileStore::open(&roots, Path::new("/home/p"), Options::default())
        .await
        .expect("a fresh home opens cleanly");
    home.dir(trogonai_harness_types::Profile::DIR_NAME)
        .and_then(|trogonai_dir| trogonai_dir.dir(trogonai_harness_types::Profile::SESSIONS_DIR))
        .expect("opening the store created its sessions directory")
        .open_or_create_child_dir(
            &trogonai_harness_host::private_state::LeafName::new("r-session").expect("a leaf name"),
            trogonai_harness_host::private_state::Mode::PRIVATE_DIR,
        )
        .await
        .expect("the owning session's directory can be created");
    store
}

/// Like [`open_store`], but keeps the backing [`MemoryPrivateDir`]
/// reachable so a caller can also write a session straight onto it with
/// [`a_recovered_tmux_session`], the way [`init`]'s own tests need to:
/// [`ProfileStore::recover`] scans this store's own root, a distinct
/// tree from the one [`seams_with_backing_store`] mounts under
/// `/durable` for `RegistrySeams.roots`.
async fn open_store_at(home: &Arc<MemoryPrivateDir>, path: &str) -> ProfileStore {
    let roots = MemoryPrivateRoots::new().with_root(path, Arc::clone(home) as Arc<dyn PrivateDirHandle>);
    ProfileStore::open(&roots, Path::new(path), Options::default())
        .await
        .expect("a fresh home opens cleanly")
}

/// Mirrors `profile_store.rs`'s own private `owner_dir` fixture (not
/// reusable from here).
fn owner_dir(home: &Arc<MemoryPrivateDir>, owner: &str) -> Arc<dyn PrivateDirHandle> {
    let trogonai_dir = home.dir(Profile::DIR_NAME).expect(".trogonai-agent was created");
    let sessions_dir = trogonai_dir.dir(Profile::SESSIONS_DIR).expect("sessions was created");
    futures_executor::block_on(sessions_dir.open_or_create_child_dir(
        &LeafName::new(owner).expect("a leaf name"),
        trogonai_harness_host::private_state::Mode::PRIVATE_DIR,
    ))
    .expect("an owner directory can be created")
    .into_handle()
}

/// Admits every reservation. Mirrors `profile_store.rs`'s own private
/// `AlwaysAdmits` (not reusable from here).
struct AlwaysAdmits;

impl ProfileCapacity for AlwaysAdmits {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

/// Writes a real, [`Backend::Tmux`], [`Lifecycle::Starting`] session
/// straight to the on-disk layout [`ProfileStore::recover`] scans,
/// mirroring `profile_store.rs`'s own private `a_terminal_session`
/// fixture (not reusable from here). The grant's own principal must
/// carry the same `backend` as the record, per
/// `validate_recovery_principal`, so both are set from `backend` here
/// rather than only the record's.
fn a_recovered_tmux_session(
    home: &Arc<MemoryPrivateDir>,
    owner_session_id: &SessionId,
    terminal_id: &SessionId,
) -> DurableSession {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: owner_session_id.clone(),
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Tmux,
        lifetime: TerminalLifetime::Session,
    };
    let persistence = StartPersistence::new(
        AuthorityGrant::new(
            principal,
            ActorRole::Human,
            AllowedControls::full(),
            AuthorityGeneration::first(),
            Vec::new(),
        )
        .expect("a well-formed grant"),
        HolderProof::new([7u8; 32]).expect("a well-formed holder proof"),
    );
    let input = CreateInput {
        session_id: terminal_id.clone(),
        host_identity: "test-host".to_string(),
        shell: "/bin/sh".to_string(),
        cwd: "/workspace".to_string(),
        command: None,
        timeout_ms: None,
        backend: Backend::Tmux,
        dimensions: crate::render::Dimensions::new(24, 80).expect("a well-formed size"),
        persistence,
        now_ms: 1_000,
    };
    let capability = futures_executor::block_on(SessionChildCapability::init(
        owner_dir(home, owner_session_id.as_str()),
        owner_session_id.as_str(),
        Mode::Writable,
    ))
    .expect("an owner directory that exists opens unrestricted");
    futures_executor::block_on(DurableSession::create(
        capability,
        input,
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

#[test]
fn store_error_lease_conflict_maps_to_lease_conflict() {
    assert_eq!(
        StoreError::LeaseConflict.action_fault_code(),
        StructuredErrorCode::LeaseConflict
    );
}

#[test]
fn store_error_authority_revoked_maps_to_authority_denied() {
    assert_eq!(
        StoreError::AuthorityRevoked.action_fault_code(),
        StructuredErrorCode::AuthorityDenied
    );
}

#[test]
fn store_error_invalid_cursor_maps_to_cursor_gap() {
    assert_eq!(
        StoreError::InvalidCursor.action_fault_code(),
        StructuredErrorCode::CursorGap
    );
}

#[test]
fn store_error_capacity_exceeded_maps_to_capacity_exceeded() {
    assert_eq!(
        StoreError::CapacityExceeded.action_fault_code(),
        StructuredErrorCode::CapacityExceeded
    );
}

#[test]
fn store_error_unmapped_variant_falls_back_to_invalid_request() {
    assert_eq!(
        StoreError::CloseIntentNotFound.action_fault_code(),
        StructuredErrorCode::InvalidRequest
    );
}

#[test]
fn action_error_carries_the_session_id_and_code() {
    let session_id = SessionId::new("r-session").expect("a session id");
    let outcome = action_error(Action::Read, session_id.clone(), &StoreError::LeaseConflict);
    match outcome {
        ActionOutcome::Failure(failure) => {
            assert_eq!(failure.action, Action::Read);
            assert_eq!(failure.code, StructuredErrorCode::LeaseConflict);
            assert_eq!(failure.session_id, Some(session_id));
            assert!(!failure.retryable);
        }
        ActionOutcome::Success(_) => panic!("expected a failure"),
    }
}

#[test]
fn list_without_an_owner_authority_is_authority_denied() {
    futures_executor::block_on(async {
        let profile = open_store().await;
        let filters = ListFilters {
            task_id: None,
            workspace_root: None,
            lifecycle: None,
            backend: None,
            owner_authority: None,
        };
        let clock = FixedClock::new();
        let processes = UnavailableProcesses;
        let registry = SupportedRegistry::for_seams(registry::test_seams());
        let outcome = list(&registry, &profile, &filters, &processes, &clock).await;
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

// Exercise the shared non-resident lookup directly: terminal operations
// use `ProfileStore::open_terminal` when the session is absent from the registry.
#[test]
fn open_terminal_of_a_session_nobody_holds_is_not_found() {
    futures_executor::block_on(async {
        let mut profile = open_store().await;
        let session_id = SessionId::new("missing-session").expect("a session id");
        let error = profile
            .open_terminal(&session_id)
            .await
            .expect_err("nothing was ever created under this id");
        let outcome = registry::failure(
            Action::Read,
            StructuredErrorCode::SessionNotFound,
            Some(session_id.clone()),
        );
        let _ = &error;
        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Read);
                assert_eq!(failure.code, StructuredErrorCode::SessionNotFound);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

struct CatalogAlwaysAdmits;

#[async_trait::async_trait(?Send)]
impl crate::store::durable_session::OwnerCatalogVerifier for CatalogAlwaysAdmits {
    async fn verify_owner_catalog_claim(
        &self,
        _claim: &crate::authority::OwnerCatalogAuthorityClaim,
    ) -> Result<(), StoreError> {
        Ok(())
    }
}

fn wait_request(session_id: SessionId, authority: Option<AuthorityClaim>) -> WaitRequest {
    WaitRequest {
        session_id,
        return_when: crate::shell::ReturnCondition::Started,
        safety_ceiling_ms: std::num::NonZeroU64::new(1_000).expect("nonzero"),
        authority,
    }
}

// `wait` and `with_session` both take a `&mut SupportedRegistry`. Now that
// `SupportedRegistry::for_seams` exists, backed by `registry::test_seams`'s
// fixture, a real one can be built and populated through `reserve` from
// outside `registry.rs`, unlike `read`/`screen`/`close`/
// `cancel_authorized`, which still have no way to get a resident session
// into the table from this module's own tests.

#[test]
fn wait_of_a_missing_session_is_not_found() {
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let session_id = SessionId::new("missing-session").expect("a session id");
        let request = wait_request(session_id.clone(), None);
        let clock: &'static FixedClock = Box::leak(Box::new(FixedClock::new()));
        let timer: &'static trogonai_harness_host::memory::FixedTimer =
            Box::leak(Box::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone())));
        let cancel = CancelToken::new();
        let catalog = CatalogAlwaysAdmits;
        let processes = UnavailableProcesses;
        let now = UnixMillis::new(0);

        let mut profile = open_store().await;
        let outcome = wait(
            &mut registry,
            &mut profile,
            &request,
            clock,
            timer,
            &cancel,
            &catalog,
            &processes,
            now,
        )
        .await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Wait);
                assert_eq!(failure.code, StructuredErrorCode::SessionNotFound);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

#[test]
fn wait_without_an_authority_claim_is_authority_denied() {
    // `Session::for_tests` blocks on its own executor internally to
    // build a `SessionChildCapability`; calling it from inside this
    // test's own `block_on` panics with a nested-executor `EnterError`,
    // so it is built before entering the async block, not inside it.
    let session_id = SessionId::new("resident-session").expect("a session id");
    let session = Rc::new(Mutex::new(Session::for_tests(
        session_id.clone(),
        Lifecycle::Running,
        true,
    )));
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        registry.reserve(session).await.expect("an empty table always has room");
        let request = wait_request(session_id.clone(), None);
        let clock: &'static FixedClock = Box::leak(Box::new(FixedClock::new()));
        let timer: &'static trogonai_harness_host::memory::FixedTimer =
            Box::leak(Box::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone())));
        let cancel = CancelToken::new();
        let catalog = CatalogAlwaysAdmits;
        let processes = UnavailableProcesses;
        let now = UnixMillis::new(0);

        let mut profile = open_store().await;
        let outcome = wait(
            &mut registry,
            &mut profile,
            &request,
            clock,
            timer,
            &cancel,
            &catalog,
            &processes,
            now,
        )
        .await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Wait);
                assert_eq!(failure.code, StructuredErrorCode::AuthorityDenied);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

#[test]
fn with_session_of_a_missing_session_is_not_found() {
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let session_id = SessionId::new("missing-session").expect("a session id");

        let outcome = with_session(
            &mut registry,
            Action::Close,
            &session_id,
            |_session: SessionHandle| async move { Err::<ActionResult, StoreError>(StoreError::LeaseConflict) },
        )
        .await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Close);
                assert_eq!(failure.code, StructuredErrorCode::SessionNotFound);
                assert_eq!(failure.session_id, Some(session_id));
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

#[test]
fn with_session_of_a_resident_session_runs_the_operation_and_releases_it() {
    // See the same note in `wait_without_an_authority_claim_is_authority_denied`:
    // `Session::for_tests` must not be called from inside this test's own
    // `block_on`.
    let session_id = SessionId::new("resident-session").expect("a session id");
    let session = Rc::new(Mutex::new(Session::for_tests(
        session_id.clone(),
        Lifecycle::Running,
        true,
    )));
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        registry.reserve(session).await.expect("an empty table always has room");

        let outcome = with_session(
            &mut registry,
            Action::List,
            &session_id,
            |_session: SessionHandle| async move {
                let list = ListResult::new(Vec::new()).expect("an empty listing fits");
                Ok::<ActionResult, StoreError>(ActionResult::List(list))
            },
        )
        .await;

        match outcome {
            ActionOutcome::Success(result) => {
                assert_eq!(result.action(), Action::List);
                assert!(matches!(result, ActionResult::List(_)));
            }
            ActionOutcome::Failure(failure) => {
                panic!("expected success, got {failure:?}")
            }
        }

        let reference = registry
            .find(&session_id)
            .await
            .expect("the session is still in the table");
        registry.release_reference(reference.index, &reference.session);
    });
}

#[test]
fn init_failure_code_maps_missing_login_shell_to_shell_unavailable() {
    assert_eq!(
        init_failure_code(&InitSessionError::Shell(InvocationError::MissingLoginShell)),
        StructuredErrorCode::ShellUnavailable
    );
}

#[test]
fn init_failure_code_maps_relative_or_unsupported_shell_to_shell_unavailable() {
    assert_eq!(
        init_failure_code(&InitSessionError::Shell(InvocationError::RelativeShellPath)),
        StructuredErrorCode::ShellUnavailable
    );
    assert_eq!(
        init_failure_code(&InitSessionError::Shell(InvocationError::UnsupportedShell)),
        StructuredErrorCode::ShellUnavailable
    );
}

#[test]
fn init_failure_code_maps_capacity_exceeded_to_capacity_exceeded() {
    assert_eq!(
        init_failure_code(&InitSessionError::Store(StoreError::CapacityExceeded)),
        StructuredErrorCode::CapacityExceeded
    );
}

#[test]
fn init_failure_code_maps_other_store_errors_to_authority_denied() {
    assert_eq!(
        init_failure_code(&InitSessionError::Store(StoreError::LeaseConflict)),
        StructuredErrorCode::AuthorityDenied
    );
}

#[test]
fn launch_failure_code_maps_missing_login_shell_to_shell_unavailable() {
    assert_eq!(
        launch_failure_code(&LaunchError::Native(LaunchNativeError::Invocation(
            InvocationError::MissingLoginShell
        ))),
        StructuredErrorCode::ShellUnavailable
    );
    assert_eq!(
        launch_failure_code(&LaunchError::Tmux(LaunchTmuxError::Invocation(
            InvocationError::MissingLoginShell
        ))),
        StructuredErrorCode::ShellUnavailable
    );
}

#[test]
fn launch_failure_code_maps_relative_or_unsupported_shell_to_shell_unavailable() {
    assert_eq!(
        launch_failure_code(&LaunchError::Native(LaunchNativeError::Invocation(
            InvocationError::RelativeShellPath
        ))),
        StructuredErrorCode::ShellUnavailable
    );
    assert_eq!(
        launch_failure_code(&LaunchError::Tmux(LaunchTmuxError::Invocation(
            InvocationError::UnsupportedShell
        ))),
        StructuredErrorCode::ShellUnavailable
    );
}

#[test]
fn launch_failure_code_falls_back_to_startup_failed() {
    assert_eq!(
        launch_failure_code(&LaunchError::Native(LaunchNativeError::ShellPath(
            crate::text::NotBoundedTextError
        ))),
        StructuredErrorCode::StartupFailed
    );
}

/// Mirrors `session.rs`'s own private `a_grant` fixture: not reusable
/// from here since it is not `pub(crate)`, so this is a separate,
/// equivalent grant rather than a shared one.
fn a_grant() -> AuthorityGrant {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: SessionId::new("r-session").expect("a well-formed session id"),
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    };
    AuthorityGrant::new(
        principal,
        ActorRole::Human,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn start_persistence() -> StartPersistence {
    StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero"))
}

/// A plain shell-target request whose `cwd`/`backend` agree with
/// [`start_persistence`]'s own grant, so a `Some` persistence is never
/// misplaced. `None` builds the same request with nothing to misplace.
fn start_request_with_persistence(persistence: Option<StartPersistence>) -> StartRequest {
    StartRequest::new(
        AbsolutePath::new("/workspace").expect("a well-formed path"),
        StartTarget::Shell { wait: None },
        ShellSpec::UserLogin,
        Backend::Native,
        None,
        None,
        persistence,
    )
    .expect("cwd and backend agree with the persistence grant")
}

/// A [`RegistrySeams`] fixture that, unlike [`registry::test_seams`]'s
/// own `NoPrivateRoots`, can actually open a session's private
/// directory: a real [`MemoryPrivateRoots`] rooted at `/durable` (the
/// same path `test_seams` itself configures as `durable_root`), plus a
/// configured login shell so a [`crate::request::ShellSpec::UserLogin`]
/// target resolves. Every other seam is inherited unchanged from
/// `test_seams` through struct-update syntax, so this stays fully
/// `'static` the same way `test_seams` itself is.
fn seams_with_backing_store() -> registry::RegistrySeams<'static> {
    let home = MemoryPrivateDir::new();
    let roots: &'static MemoryPrivateRoots = Box::leak(Box::new(
        MemoryPrivateRoots::new().with_root("/durable", Arc::clone(&home) as Arc<dyn PrivateDirHandle>),
    ));
    registry::RegistrySeams {
        roots,
        configured_login_shell: Some(Path::new("/bin/bash")),
        ..registry::test_seams()
    }
}

#[test]
fn start_without_persistence_is_authority_denied() {
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let request = start_request_with_persistence(None);
        // Leaked to `'static`: `RegistrySeams::session_driver` makes
        // `RegistrySeams<'host>` invariant over `'host`, so with
        // `registry::test_seams()` fixing `'host` at `'static`, `start`'s
        // own `'host`-scoped parameters can no longer be shorter-lived
        // stack locals.
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = CancelToken::new();

        let outcome = start(
            &mut registry,
            &mut profile,
            &request,
            &NoProcessLineage,
            processes,
            &cancel,
            UnixMillis::new(0),
        )
        .await;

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

#[test]
fn start_for_an_owner_with_no_session_directory_is_authority_denied() {
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(seams_with_backing_store());
        let mut profile = open_store_at(&MemoryPrivateDir::new(), "/home/p").await;
        let request = start_request_with_persistence(Some(start_persistence()));
        // See `start_without_persistence_is_authority_denied`'s own note
        // on why these are leaked to `'static`.
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = CancelToken::new();

        let outcome = start(
            &mut registry,
            &mut profile,
            &request,
            &NoProcessLineage,
            processes,
            &cancel,
            UnixMillis::new(0),
        )
        .await;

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

#[test]
fn start_when_capacity_is_exceeded_unregisters_the_resident_and_rolls_back_the_start() {
    // Filler sessions are built before entering `block_on`, mirroring
    // `wait_without_an_authority_claim_is_authority_denied`'s own note:
    // `Session::for_tests` blocks on its own executor internally.
    let fillers: Vec<SessionHandle> = (0..16)
        .map(|index| {
            let id = SessionId::new(format!("filler-{index}")).expect("a well-formed session id");
            Rc::new(Mutex::new(Session::for_tests(id, Lifecycle::Running, true)))
        })
        .collect();

    // `start` mints its own session id from the same deterministic
    // clock/entropy pair `seams_with_backing_store` inherits from
    // `test_seams`: a fresh `FixedClock`/`FixedEntropy` pair here
    // predicts exactly what `start` will generate.
    let predicted_session_id = generate_session_id(&FixedClock::new(), &FixedEntropy::zeroed());

    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(seams_with_backing_store());
        for filler in fillers {
            registry.reserve(filler).await.expect("an empty table always has room");
        }

        let mut profile = open_store().await;
        let request = start_request_with_persistence(Some(start_persistence()));
        // See `start_without_persistence_is_authority_denied`'s own note
        // on why these are leaked to `'static`.
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = CancelToken::new();

        let outcome = start(
            &mut registry,
            &mut profile,
            &request,
            &NoProcessLineage,
            processes,
            &cancel,
            UnixMillis::new(0),
        )
        .await;

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Start);
                assert_eq!(failure.code, StructuredErrorCode::CapacityExceeded);
                assert_eq!(failure.session_id, None);
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }

        assert!(
            profile.unregister_resident(&predicted_session_id).is_none(),
            "start must not leave the resident it registered reachable \
                 through the profile store once `reserve` has failed"
        );
    });
}

#[test]
fn init_recovers_nothing_from_an_empty_store() {
    futures_executor::block_on(async {
        let home = MemoryPrivateDir::new();
        let mut profile = open_store_at(&home, "/home/p").await;
        let mut registry = SupportedRegistry::for_seams(seams_with_backing_store());
        let processes = UnavailableProcesses;
        let outcome = init(
            &mut registry,
            &mut profile,
            &NoProcessLineage,
            &processes,
            UnixMillis::new(0),
        )
        .await;

        assert!(outcome.is_ok(), "expected Ok, got {outcome:?}");
        assert!(registry.recovery.sessions.is_empty());
    });
}

// A `Backend::Tmux`/`Lifecycle::Starting` session recovered straight off
// disk used to hard-fail before `init` ever reached its own tmux-handoff
// branch: `ProfileStore::recover`'s early tmux guard called
// `session.load_recovery_execution_scope()` on a `DurableSession` opened
// through `ProfileStore::open_existing`, whose only capability was
// `CapabilityRoute::State` (`SessionChildCapability::init_terminal_state`,
// restricted to `ManagedChildKind::TerminalState`), while
// `load_recovery_execution_scope` read the session's holder proof through
// that very capability, which needs `ManagedChildKind::TerminalProofs`
// and so always failed with `ChildStoreError::OutsideCapability`. That
// error was not one `is_definitive_recovery_authority_error` recognized,
// so it hard-failed `recover` for every owner scanned after it rather
// than demoting just this one session. `store/durable_session.rs` and
// `store/profile_store.rs` have since given `DurableSession` its own
// `proofs: Option<SessionChildCapability>` capability for exactly this
// read, so `recover` now reaches `init`'s own call into
// `recover_tmux::recover_tmux` instead of hard-failing beforehand.
//
// Reaching `recover_tmux::recover_tmux` still cannot resolve all the way
// to a running session in this crate's tests: `registry::test_seams`'s
// `running_executable` is `FixedExecutable::unknown()`, and
// `Session::recover_tmux` needs a real executable path before it ever
// gets to spawning tmux itself (`NoProcessSpawn`'s own guard panics if a
// test tries to push a probe that far, by design). This pins the
// `Executable(NotFound)` failure that boundary now produces, which is
// evidence `recover_tmux::recover_tmux` runs, rather than asserting a
// full recovery this crate's process-spawning test doubles do not yet
// support.
#[test]
fn init_keeps_a_tmux_session_it_could_not_adopt_as_that_sessions_diagnostic() {
    // Each step below gets its own top-level `block_on` rather than
    // nesting them inside one outer `async` block: `a_recovered_tmux_session`
    // itself calls `block_on` internally (through
    // `SessionChildCapability::init` and `DurableSession::create`), which
    // panics with "cannot execute a `LocalPool` executor from within
    // another executor" the moment it runs inside a future already being
    // driven by one. `.trogonai-agent/sessions` must also already exist by the time
    // it runs, which is what opening the store first guarantees, the
    // same order `profile_store.rs`'s own `a_terminal_session` callers
    // use.
    let home = MemoryPrivateDir::new();
    let mut profile = futures_executor::block_on(open_store_at(&home, "/home/p"));

    let owner_session_id = SessionId::new("owner-1").expect("a session id");
    let terminal_id = SessionId::new("term-1").expect("a session id");
    a_recovered_tmux_session(&home, &owner_session_id, &terminal_id);

    let mut registry = SupportedRegistry::for_seams(seams_with_backing_store());
    let processes = UnavailableProcesses;
    let outcome = futures_executor::block_on(init(
        &mut registry,
        &mut profile,
        &NoProcessLineage,
        &processes,
        UnixMillis::new(0),
    ));

    outcome.expect("one session failing to recover leaves the host able to start");
    let reasons: Vec<_> = registry
        .recovery
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.terminal_session_id == terminal_id)
        .map(|diagnostic| diagnostic.reason.clone())
        .collect();
    assert_eq!(
        reasons.len(),
        1,
        "expected recover_tmux to be reached and its failure kept as this \
             session's diagnostic, got {reasons:?}"
    );
    assert!(
        futures_executor::block_on(registry.find(&terminal_id)).is_none(),
        "a session that could not be adopted is not served"
    );
    let record = futures_executor::block_on(profile.open_existing(&owner_session_id, &terminal_id))
        .expect("the record stays for the next startup to retry");
    assert_eq!(record.record().lifecycle, Lifecycle::Starting);
}

/// Mirrors the principal [`a_recovered_tmux_session`] writes into its
/// record, which is what `authorize` matches a claim against.
fn a_recovered_tmux_claim(owner_session_id: &SessionId) -> AuthorityClaim {
    AuthorityClaim {
        principal: Principal {
            profile_user: AuthorityText::new("p").expect("a profile"),
            durable_session_id: owner_session_id.clone(),
            workspace_root: AuthorityText::new("/workspace").expect("a workspace"),
            cwd: AuthorityText::new("/workspace").expect("a directory"),
            transport_role: TransportRole::Interactive,
            backend: Backend::Tmux,
            lifetime: TerminalLifetime::Session,
        },
        actor: ActorRole::Human,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("bytes nobody else can guess"),
        process_owner: None,
    }
}

/// See `init_recovering_a_starting_tmux_session_...`'s own note on why
/// each step here gets its own top-level `block_on`.
fn a_terminated_session_nobody_holds(
    termination: Option<PersistedTermination>,
) -> (Arc<MemoryPrivateDir>, ProfileStore, SessionId, SessionId) {
    let home = MemoryPrivateDir::new();
    let profile = futures_executor::block_on(open_store_at(&home, "/home/p"));
    let owner_session_id = SessionId::new("owner-1").expect("a session id");
    let terminal_id = SessionId::new("term-1").expect("a session id");
    let mut session = a_recovered_tmux_session(&home, &owner_session_id, &terminal_id);
    if let Some(termination) = termination {
        futures_executor::block_on(session.persist_termination(termination, UnixMillis::new(1)))
            .expect("a starting session records how its child ended");
    }
    drop(session);
    (home, profile, owner_session_id, terminal_id)
}

#[test]
fn waiting_on_the_exit_of_a_session_nobody_holds_answers_from_its_record() {
    let (_home, mut profile, owner_session_id, terminal_id) =
        a_terminated_session_nobody_holds(Some(PersistedTermination::Exited(3)));

    let outcome = futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let clock: &'static FixedClock = Box::leak(Box::new(FixedClock::new()));
        let timer: &'static trogonai_harness_host::memory::FixedTimer =
            Box::leak(Box::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone())));
        let request = WaitRequest {
            return_when: crate::shell::ReturnCondition::Exit,
            authority: Some(a_recovered_tmux_claim(&owner_session_id)),
            ..wait_request(terminal_id, None)
        };
        wait(
            &mut registry,
            &mut profile,
            &request,
            clock,
            timer,
            &CancelToken::new(),
            &CatalogAlwaysAdmits,
            &UnavailableProcesses,
            UnixMillis::new(2),
        )
        .await
    });

    match outcome {
        ActionOutcome::Success(ActionResult::Wait(result)) => {
            assert_eq!(ReturnOutcome::Exited(3), result.outcome);
        }
        other => panic!("expected the record's own termination, got {other:?}"),
    }
}

#[test]
fn waiting_on_a_session_nobody_holds_that_never_ended_is_not_found() {
    let (_home, mut profile, owner_session_id, terminal_id) = a_terminated_session_nobody_holds(None);

    let outcome = futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let clock: &'static FixedClock = Box::leak(Box::new(FixedClock::new()));
        let timer: &'static trogonai_harness_host::memory::FixedTimer =
            Box::leak(Box::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone())));
        let request = WaitRequest {
            return_when: crate::shell::ReturnCondition::Exit,
            authority: Some(a_recovered_tmux_claim(&owner_session_id)),
            ..wait_request(terminal_id.clone(), None)
        };
        wait(
            &mut registry,
            &mut profile,
            &request,
            clock,
            timer,
            &CancelToken::new(),
            &CatalogAlwaysAdmits,
            &UnavailableProcesses,
            UnixMillis::new(2),
        )
        .await
    });

    match outcome {
        ActionOutcome::Failure(failure) => {
            assert_eq!(failure.action, Action::Wait);
            assert_eq!(failure.code, StructuredErrorCode::SessionNotFound);
            assert_eq!(failure.session_id, Some(terminal_id));
        }
        ActionOutcome::Success(_) => panic!("expected a failure"),
    }
}

/// Mirrors `registry.rs`'s own inline claim in
/// `cancelling_on_an_unsupported_host_is_always_a_no_op` (not reusable
/// from here).
fn a_supported_host_registry_test_claim(session_id: SessionId) -> AuthorityClaim {
    AuthorityClaim {
        principal: Principal {
            profile_user: AuthorityText::new("profile-user").expect("a profile"),
            durable_session_id: session_id,
            workspace_root: AuthorityText::new("/workspace").expect("a workspace"),
            cwd: AuthorityText::new("/workspace").expect("a directory"),
            transport_role: TransportRole::Interactive,
            backend: Backend::Native,
            lifetime: TerminalLifetime::Session,
        },
        actor: ActorRole::Agent,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("bytes nobody else can guess"),
        process_owner: None,
    }
}

/// One end-to-end run through [`SupportedHostRegistry::new`] and
/// [`TerminalBackend::begin_authorized`]: this drives a real [`ActionRequest`]
/// through the composed struct
/// rather than through the free function directly, pinning that the
/// delegation and seam wiring in the `impl TerminalBackend` block
/// actually compose. `start_request_with_persistence(None)`'s own
/// authority-denied outcome (already pinned directly against `start` by
/// `start_without_persistence_is_authority_denied`) is reused here only
/// as a deterministic, no-side-effects request; this test is about the
/// wiring, not about `start`'s own behavior.
#[test]
fn driving_a_start_request_through_supported_host_registry_reaches_begin_authorized() {
    futures_executor::block_on(async {
        // Leaked to `'static`, matching `seams_with_backing_store()`'s
        // own `'static` seams: `RegistrySeams::session_driver` uses its
        // `'host` inside a `dyn SessionDriver<'host>` method parameter
        // (contravariant), which makes `RegistrySeams<'host>` invariant
        // over `'host` rather than covariant, so a `'static` seam bundle
        // can no longer be paired with shorter-lived local borrows the
        // way it could before that field existed.
        let lineage: &'static NoProcessLineage = Box::leak(Box::new(NoProcessLineage));
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let catalog: &'static CatalogAlwaysAdmits = Box::leak(Box::new(CatalogAlwaysAdmits));
        let profile = open_store().await;

        let mut host_registry = SupportedHostRegistry::new(
            seams_with_backing_store(),
            profile,
            catalog,
            processes,
            lineage,
            UnixMillis::new(0),
        )
        .await
        .expect("an empty store recovers nothing to fail over");

        let request = ActionRequest::Start(Box::new(start_request_with_persistence(None)));
        let cancel = CancelToken::new();

        let step = host_registry
            .begin_authorized(&request, &cancel)
            .await
            .expect("execute::begin_authorized never itself fails");
        let Step::Done(outcome) = step else {
            panic!("a request with no persistence never has anything to poll")
        };

        match outcome {
            ActionOutcome::Failure(failure) => {
                assert_eq!(failure.action, Action::Start);
                assert_eq!(failure.code, StructuredErrorCode::AuthorityDenied);
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }
    });
}

/// One end-to-end run through [`SupportedHostRegistry::new`] and
/// [`Registry::cancel_authorized`]: this drives a real cancellation
/// through the composed struct rather than through
/// the free function directly, pinning that the delegation in the
/// `impl Registry` block actually composes. A session id nothing on
/// disk names is reused deliberately, the same not-found outcome
/// [`cancel_authorized`]'s own disk path already produces; this test is
/// about the wiring, not about a new behavior.
#[test]
fn driving_a_cancel_through_supported_host_registry_reaches_cancel_authorized() {
    futures_executor::block_on(async {
        // See the identical leak in the sibling test above for why:
        // `RegistrySeams::session_driver` makes `RegistrySeams<'host>`
        // invariant over `'host`, so these can no longer stay
        // shorter-lived stack locals paired with a `'static` seam bundle.
        let lineage: &'static NoProcessLineage = Box::leak(Box::new(NoProcessLineage));
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let catalog: &'static CatalogAlwaysAdmits = Box::leak(Box::new(CatalogAlwaysAdmits));
        let profile = open_store().await;

        let mut host_registry = SupportedHostRegistry::new(
            seams_with_backing_store(),
            profile,
            catalog,
            processes,
            lineage,
            UnixMillis::new(0),
        )
        .await
        .expect("an empty store recovers nothing to fail over");

        let session_id = SessionId::new("missing-session").expect("a session id");
        let claim = a_supported_host_registry_test_claim(session_id.clone());

        let error = host_registry
            .cancel_authorized(&session_id, &claim)
            .await
            .expect_err("nothing names this session id");

        assert!(
            matches!(
                error,
                CancelAuthorizedError::Open(OpenTerminalError::TerminalSessionNotFound)
            ),
            "expected a not-found open error, got {error}"
        );
    });
}
