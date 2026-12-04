use std::path::Path;
use std::sync::Arc;

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::memory::FixedEntropy;
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::NoProcessLineage;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};

use crate::attention::ActorRole;
use crate::authority::{AllowedControls, AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::render::Dimensions;
use crate::request::StartPersistence;
use crate::shell::Backend;
use crate::store::durable_session::{CreateInput, ProfileCapacity, StoreError};
use crate::store::options::Options;
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use trogonai_harness_host::memory::FixedExecutable;

use crate::native_session::session_driver::tests::RecordingDriver;
use crate::tmux_session::BackendSeams as TmuxBackendSeams;

use super::super::registry::{self, RegistrySeams};
use super::super::tmux_launch_fixture::TmuxLaunchFixture;
use super::*;

/// `record.backend != principal.backend` is one of
/// [`crate::store::proof::validate_recovery_principal`]'s own checks, so
/// the grant's `backend` must agree with whatever [`Backend`]
/// [`create_input`] gives the durable record, not just `Backend::Native`.
fn a_grant(session_id: SessionId, backend: Backend) -> AuthorityGrant {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: session_id,
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend,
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

fn create_input(session_id: SessionId, backend: Backend) -> CreateInput {
    CreateInput {
        session_id: session_id.clone(),
        host_identity: "host-1".to_string(),
        shell: "/bin/sh".to_string(),
        cwd: "/workspace".to_string(),
        command: None,
        timeout_ms: None,
        backend,
        dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: StartPersistence::new(
            a_grant(session_id, backend),
            HolderProof::new([7u8; 32]).expect("nonzero"),
        ),
        now_ms: 0,
    }
}

async fn writable_capability(session_id: &SessionId) -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        format!("/home/p/.trogonai-agent/sessions/{session_id}").as_str(),
        Mode::Writable,
    )
    .await
    .expect("a private directory is one trogonai will keep state in")
}

struct AlwaysAdmitsCapacity;

impl ProfileCapacity for AlwaysAdmitsCapacity {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

async fn a_durable_session(session_id: SessionId, backend: Backend) -> DurableSession {
    DurableSession::create(
        writable_capability(&session_id).await,
        create_input(session_id, backend),
        Options::default(),
        &FixedEntropy::zeroed(),
        &AlwaysAdmitsCapacity,
    )
    .await
    .expect("a well-formed session starts")
}

async fn open_store() -> ProfileStore {
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root("/home/p", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);
    ProfileStore::open(&roots, Path::new("/home/p"), Options::default())
        .await
        .expect("a fresh home opens cleanly")
}

/// Pins the "resident registration is never orphaned" divergence this
/// module's own doc comment describes: if [`discard_recovery_attempt`]
/// (via [`abandon_unreserved_attempt`]) ever stopped calling
/// `profile.unregister_resident` before the reservation-failure arm's
/// `Rc::try_unwrap`, that unwrap would panic here, since `profile`'s own
/// registration would still hold a second strong reference.
#[test]
fn capacity_exceeded_recovery_unregisters_the_resident_before_discarding_it() {
    futures_executor::block_on(async {
        let mut registry = SupportedRegistry::for_seams(registry::test_seams());
        let mut profile = open_store().await;
        let now = UnixMillis::new(0);

        for offset in 0..16 {
            let session_id = SessionId::new(format!("filler-{offset}")).expect("a session id");
            let durable = a_durable_session(session_id, Backend::Native).await;
            let (session, _scope) = Session::init_recovered(
                Box::new(SharedWorkTracker(registry.seams.tracker.clone())),
                durable,
                now,
            )
            .await
            .expect("a well-formed durable session recovers");
            let handle: SessionHandle = Rc::new(Mutex::new(session));
            registry
                .reserve(handle)
                .await
                .expect("the table has room for the first 16 sessions");
        }

        let session_id = SessionId::new("seventeenth").expect("a session id");
        let durable = a_durable_session(session_id, Backend::Native).await;

        let error = recover_tmux(&mut registry, &mut profile, durable, &NoProcessLineage, now)
            .await
            .expect_err("the table has no room left for a seventeenth session");

        assert!(matches!(error, RecoverTmuxAttemptError::CapacityExceeded));
    });
}

/// A recovered tmux session whose recovery reaches `remains_live ==
/// true` queues exactly one [`Session::drive`] future on the host's
/// [`super::super::session_driver::SessionDriver`], and never polls it
/// itself.
#[test]
fn a_recovered_tmux_session_that_remains_live_queues_exactly_one_drive_future_without_polling_it() {
    futures_executor::block_on(async {
        // `RegistrySeams<'host>` carries one lifetime for every borrowed
        // field, and `..registry::test_seams()` fixes the unspecified ones
        // at `'static`, so `tmux` and `session_driver` must be `'static`
        // too: a stack-local `fixture`/`driver` can't satisfy that (for
        // `driver`, dropck also refuses it outright, since its own queued
        // futures share its lifetime parameter). `test_seams()` leaks its
        // own `RecordingDriver` for the same reason; this test leaks both.
        let fixture: &'static TmuxLaunchFixture = Box::leak(Box::new(TmuxLaunchFixture::successful_recovery()));
        let tmux_seams: &'static TmuxBackendSeams<'static> = Box::leak(Box::new(fixture.seams()));
        let driver: &'static RecordingDriver<'static> = Box::leak(Box::new(RecordingDriver::default()));
        // `registry::test_seams()`'s own `running_executable` is
        // `FixedExecutable::unknown()`, which fails recovery outright
        // (`Session::recover_tmux` resolves it before anything else);
        // this path needs one that actually resolves.
        let running_executable: &'static FixedExecutable = Box::leak(Box::new(FixedExecutable::at("/usr/bin/tmux")));
        let seams = RegistrySeams {
            tmux: tmux_seams,
            session_driver: driver,
            running_executable,
            ..registry::test_seams()
        };
        let mut registry = SupportedRegistry::for_seams(seams);
        let mut profile = open_store().await;
        let session_id = SessionId::new("tmux-recovering").expect("a session id");
        let durable = a_durable_session(session_id.clone(), Backend::Tmux).await;
        let now = UnixMillis::new(0);

        recover_tmux(&mut registry, &mut profile, durable, &NoProcessLineage, now)
            .await
            .expect("the scripted tmux recovery reaches remains_live == true");

        assert_eq!(1, driver.queued.borrow().len(), "exactly one drive future is queued");
        assert!(
            registry.find(&session_id).await.is_some(),
            "the session stays resident on the remains_live == true path"
        );
    });
}
