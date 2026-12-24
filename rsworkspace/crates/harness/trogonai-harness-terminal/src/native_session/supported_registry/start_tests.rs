//! Every fixture below is a deliberate duplicate of the equivalent one in
//! `supported_registry.rs`'s own `mod tests` (itself a deliberate duplicate
//! of `session.rs`'s `a_grant`, per that module's own comment): a sibling
//! module cannot reach another module's private items, only its ancestors',
//! so this follows the file's own precedent rather than asking for anything
//! to be promoted to `pub(super)`.

use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, ScriptedTerminalHandle, ScriptedTerminalSessions, SequentialEntropy,
};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::NoProcessLineage;
use trogonai_harness_host::terminal_session::TerminalSessionError;
use trogonai_harness_session::layout::generate_session_id;
use trogonai_harness_types::time::UnixMillis;

use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::lifecycle::Action;
use crate::request::StartPersistence;
use crate::result::{ActionOutcome, ActionResult, ReturnOutcome};
use crate::shell::{Backend, ReturnCondition, ShellSpec};
use crate::store::options::Options;
use crate::store::profile_store::ProfileStore;
use crate::text::AbsolutePath;
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use super::registry;
use super::start;
use super::{StartRequest, StartTarget, StartWait, StructuredErrorCode};

fn a_grant() -> AuthorityGrant {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: trogonai_harness_types::SessionId::new("r-session").expect("a well-formed session id"),
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    };
    AuthorityGrant::new(
        principal,
        ActorRole::Human,
        crate::authority::AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn start_persistence() -> StartPersistence {
    StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero"))
}

fn start_request(wait: Option<StartWait>) -> StartRequest {
    StartRequest::new(
        AbsolutePath::new("/workspace").expect("a well-formed path"),
        StartTarget::Shell { wait },
        ShellSpec::UserLogin,
        Backend::Native,
        None,
        None,
        Some(start_persistence()),
    )
    .expect("cwd and backend agree with the persistence grant")
}

async fn open_store() -> ProfileStore {
    open_store_on(&MemoryPrivateDir::new()).await
}

async fn open_store_on(home: &Arc<MemoryPrivateDir>) -> ProfileStore {
    let roots = MemoryPrivateRoots::new().with_root("/home/p", Arc::clone(home) as Arc<dyn PrivateDirHandle>);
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

/// A [`registry::RegistrySeams`] fixture with a real backing store and a
/// configured login shell, so `start` gets far enough to reach `launch`.
/// Mirrors `supported_registry.rs`'s own `seams_with_backing_store`, with
/// `terminal_sessions` left as an override point: every test here needs a
/// different script on that seam, so it is threaded through as a parameter
/// rather than fixed once like `roots` is.
///
/// Pinned to `'static` on both sides, matching `test_seams()`'s own
/// `'static`-ness: `RegistrySeams` became invariant over its lifetime once
/// its new `session_driver: &'host dyn SessionDriver<'host>` field used
/// `'host` in a contravariant (fn-parameter) position on `drive`, so the
/// covariance this fixture relied on to let a `'static` bundle stand in
/// for a shorter lifetime no longer holds; every caller now leaks its
/// `ScriptedTerminalSessions` double to `'static` before passing it in.
fn seams_with_backing_store(
    terminal_sessions: &'static dyn trogonai_harness_host::TerminalSessions,
) -> registry::RegistrySeams<'static> {
    let home = MemoryPrivateDir::new();
    let roots: &'static MemoryPrivateRoots = Box::leak(Box::new(
        MemoryPrivateRoots::new().with_root("/durable", Arc::clone(&home) as Arc<dyn PrivateDirHandle>),
    ));
    registry::RegistrySeams {
        roots,
        configured_login_shell: Some(Path::new("/bin/bash")),
        terminal_sessions,
        ..registry::test_seams()
    }
}

fn predicted_session_id() -> trogonai_harness_types::SessionId {
    generate_session_id(&FixedClock::new(), &FixedEntropy::zeroed())
}

/// Reaching `Lifecycle::Running` (and so `ReturnOutcome::Started`) needs
/// something to actually drive that queued future to a terminal state
/// first; that is `host.rs`'s `accept_loop` in production
/// (`a_queued_session_future_is_polled_to_completion_by_the_accept_loop`
/// pins it there), not anything in `start` or this file. So a scripted
/// successful launch through `start`, with nothing here polling the queued
/// future, reaches `ActionOutcome::Success` with `ReturnOutcome::
/// SafetyCeiling` on the wait ceiling, the same outcome
/// `start_when_the_wait_ceiling_passes_before_the_condition_holds_reports_
/// the_ceiling_outcome` above already pins; what this test adds is the
/// direct assertion that exactly one future was queued onto the driver, and
/// none of it polled here.
#[test]
fn start_on_a_successful_native_launch_queues_exactly_one_drive_future_without_polling_it() {
    let scripted: &'static ScriptedTerminalSessions = Box::leak(Box::new(
        ScriptedTerminalSessions::new().answering(ScriptedTerminalHandle::new()),
    ));
    let session_driver: &'static crate::native_session::session_driver::tests::RecordingDriver<'static> = Box::leak(
        Box::new(crate::native_session::session_driver::tests::RecordingDriver::default()),
    );
    let predicted_session_id = predicted_session_id();

    futures_executor::block_on(async {
        let seams = registry::RegistrySeams {
            session_driver,
            ..seams_with_backing_store(scripted)
        };
        let mut registry = registry::SupportedRegistry::for_seams(seams);
        let mut profile = open_store().await;
        // `Exit` never holds while `term` stays `None`, and nothing here
        // drives the scripted handle's stream, so the ceiling is what ends
        // the wait, exactly as in the wait-ceiling scenario above.
        let request = start_request(Some(StartWait::Until {
            condition: ReturnCondition::Exit,
            ceiling_ms: NonZeroU64::new(1).expect("nonzero"),
        }));
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = trogonai_harness_host::CancelToken::new();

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
            ActionOutcome::Success(ActionResult::Start(result)) => {
                assert_eq!(ReturnOutcome::SafetyCeiling, result.outcome);
            }
            other => panic!("expected a successful start, got {other:?}"),
        }

        assert_eq!(
            1,
            session_driver.queued.borrow().len(),
            "a successful native launch through start hands session_driver \
             exactly one drive future (supported_registry.rs:1152-1176)"
        );

        assert!(
            profile.unregister_resident(&predicted_session_id).is_some(),
            "the safety ceiling is not a terminal outcome, so the session \
             stays resident for a caller to wait on again"
        );
    });
}

#[test]
fn start_when_launch_fails_before_release_unregisters_the_resident_and_rolls_back_the_start() {
    // The terminal seam refuses the open, so `Session::launch_native` never sets
    // `child_released`, and `start` takes the `into_durable` rollback branch on top of that
    // unregister.
    let scripted: &'static ScriptedTerminalSessions = Box::leak(Box::new(
        ScriptedTerminalSessions::new().then_refusing(TerminalSessionError::Refused("no ptys left".to_string())),
    ));
    let predicted_session_id = predicted_session_id();

    futures_executor::block_on(async {
        let mut registry = registry::SupportedRegistry::for_seams(seams_with_backing_store(scripted));
        let mut profile = open_store().await;
        let request = start_request(None);
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = trogonai_harness_host::CancelToken::new();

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
                assert_eq!(failure.code, StructuredErrorCode::StartupFailed);
                assert_eq!(failure.session_id, None);
            }
            ActionOutcome::Success(_) => panic!("expected a failure"),
        }

        assert!(
            profile.unregister_resident(&predicted_session_id).is_none(),
            "a launch failure before the child is released must not leave \
             the resident it registered reachable through the profile store"
        );
    });
}

/// `MAX_SESSIONS` (native_session/mod.rs, 16), proven at the `start` entry
/// point itself rather than only at the lower `SupportedRegistry::reserve`
/// it calls (already covered, fixture by fixture, in `registry.rs`'s own
/// `mod tests`). A table with sixteen non-recyclable residents refuses a
/// seventeenth with `StructuredErrorCode::CapacityExceeded`, the same
/// outcome `host_policy::QUEUE_CAPACITY` reports for an unrelated reason (a
/// queue of requests, not a table of resident sessions), and the divergence
/// documented above `start` holds here too: the refusal leaves no resident
/// registered and no unreleased-start artifact on disk, which this proves
/// directly rather than by reading the source.
///
/// Sixteen distinct session ids are needed to fill the table without
/// `register_resident` panicking on a duplicate id, so each successful call
/// draws from a shared [`SequentialEntropy`] rather than the fixed source
/// most fixtures in this file use. The refused call is given its own
/// [`FixedEntropy`] instead: unlike `SequentialEntropy`, a fixed source's
/// output does not depend on how many times `start` happens to draw from it
/// internally, so the id it will mint can be predicted by drawing from an
/// identical, separate instance beforehand, without needing to know that
/// count.
#[test]
fn start_refuses_a_seventeenth_session_once_the_table_is_full_and_rolls_back_its_start() {
    let mut scripted = ScriptedTerminalSessions::new();
    for _ in 0..crate::native_session::MAX_SESSIONS {
        scripted = scripted.answering(ScriptedTerminalHandle::new());
    }
    let scripted: &'static ScriptedTerminalSessions = Box::leak(Box::new(scripted));
    let filling_entropy: &'static SequentialEntropy = Box::leak(Box::new(SequentialEntropy::new()));
    let refusal_entropy: &'static FixedEntropy = Box::leak(Box::new(FixedEntropy::repeating([0xA7])));
    let refused_session_id = generate_session_id(&FixedClock::new(), refusal_entropy);

    futures_executor::block_on(async {
        let seams = registry::RegistrySeams {
            entropy: filling_entropy,
            ..seams_with_backing_store(scripted)
        };
        let mut registry = registry::SupportedRegistry::for_seams(seams);
        let mut profile = open_store().await;
        // A tiny ceiling keeps every one of the sixteen calls below from
        // waiting on a condition nothing here drives, the same reasoning the
        // wait-ceiling scenario below this one already relies on.
        let request = start_request(Some(StartWait::Until {
            condition: ReturnCondition::Exit,
            ceiling_ms: NonZeroU64::new(1).expect("nonzero"),
        }));
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = trogonai_harness_host::CancelToken::new();

        for attempt in 0..crate::native_session::MAX_SESSIONS {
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
                ActionOutcome::Success(ActionResult::Start(result)) => {
                    assert_eq!(ReturnOutcome::SafetyCeiling, result.outcome);
                }
                other => panic!(
                    "session {attempt} of {} must be admitted, got {other:?}",
                    crate::native_session::MAX_SESSIONS
                ),
            }
        }

        registry.seams.entropy = refusal_entropy;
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
            ActionOutcome::Success(_) => panic!("a full table must refuse a seventeenth session"),
        }

        assert!(
            profile.unregister_resident(&refused_session_id).is_none(),
            "a refusal for capacity must not leave the resident it briefly \
             registered reachable through the profile store"
        );
        assert!(
            registry.find(&refused_session_id).await.is_none(),
            "a refusal for capacity must not leave the refused session in \
             the table it could not find room in"
        );
    });
}

// A launch failure after child release is unreachable through the current seams:
// `Session::launch_native` and `Session::launch_tmux` set `child_released = true`
// immediately before returning `Ok`, with nothing fallible afterward. A test of
// that defensive branch needs a real fallible operation after release.

#[test]
fn start_when_the_wait_ceiling_passes_before_the_condition_holds_reports_the_ceiling_outcome() {
    let scripted: &'static ScriptedTerminalSessions = Box::leak(Box::new(
        ScriptedTerminalSessions::new().answering(ScriptedTerminalHandle::new()),
    ));
    let predicted_session_id = predicted_session_id();

    futures_executor::block_on(async {
        let mut registry = registry::SupportedRegistry::for_seams(seams_with_backing_store(scripted));
        let mut profile = open_store().await;
        // `Exit` never holds while `term` stays `None`, and nothing here
        // drives the scripted handle's stream, so the ceiling is what ends
        // the wait; `FixedTimer::sleep` advances the paired `FixedClock`
        // deterministically, so this needs no real waiting.
        let request = start_request(Some(StartWait::Until {
            condition: ReturnCondition::Exit,
            ceiling_ms: NonZeroU64::new(1).expect("nonzero"),
        }));
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
        let cancel = trogonai_harness_host::CancelToken::new();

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
            ActionOutcome::Success(ActionResult::Start(result)) => {
                assert_eq!(ReturnOutcome::SafetyCeiling, result.outcome);
            }
            other => panic!("expected a successful start reporting the ceiling, got {other:?}"),
        }

        assert!(
            profile.unregister_resident(&predicted_session_id).is_some(),
            "the safety ceiling is not a terminal outcome, so the session \
             stays resident for a caller to wait on again"
        );
    });
}

#[test]
fn a_started_terminal_is_filed_with_the_session_that_owns_it() {
    let scripted: &'static ScriptedTerminalSessions = Box::leak(Box::new(
        ScriptedTerminalSessions::new().answering(ScriptedTerminalHandle::new()),
    ));
    let session_driver: &'static crate::native_session::session_driver::tests::RecordingDriver<'static> = Box::leak(
        Box::new(crate::native_session::session_driver::tests::RecordingDriver::default()),
    );
    let terminal_id = predicted_session_id();
    let owner_id = a_grant().principal().durable_session_id.clone();

    futures_executor::block_on(async {
        let seams = registry::RegistrySeams {
            session_driver,
            ..seams_with_backing_store(scripted)
        };
        let mut registry = registry::SupportedRegistry::for_seams(seams);
        let mut profile = open_store().await;
        let request = start_request(Some(StartWait::Until {
            condition: ReturnCondition::Exit,
            ceiling_ms: NonZeroU64::new(1).expect("nonzero"),
        }));
        let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));

        let outcome = start(
            &mut registry,
            &mut profile,
            &request,
            &NoProcessLineage,
            processes,
            &trogonai_harness_host::CancelToken::new(),
            UnixMillis::new(0),
        )
        .await;
        assert!(
            matches!(outcome, ActionOutcome::Success(ActionResult::Start(_))),
            "expected a successful start, got {outcome:?}"
        );

        let filed = profile
            .open_existing(&owner_id, &terminal_id)
            .await
            .expect("the terminal is filed under the session that started it");
        assert_eq!(filed.record().owner_session_id, owner_id);
    });
}

#[test]
fn a_new_process_lists_and_recovers_a_terminal_an_earlier_one_started() {
    let scripted: &'static ScriptedTerminalSessions = Box::leak(Box::new(
        ScriptedTerminalSessions::new().answering(ScriptedTerminalHandle::new()),
    ));
    let session_driver: &'static crate::native_session::session_driver::tests::RecordingDriver<'static> = Box::leak(
        Box::new(crate::native_session::session_driver::tests::RecordingDriver::default()),
    );
    let terminal_id = predicted_session_id();
    let owner_id = a_grant().principal().durable_session_id.clone();
    let home = MemoryPrivateDir::new();
    let processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));

    futures_executor::block_on(async {
        let seams = registry::RegistrySeams {
            session_driver,
            ..seams_with_backing_store(scripted)
        };
        let mut registry = registry::SupportedRegistry::for_seams(seams);
        let mut earlier = open_store_on(&home).await;
        let request = start_request(Some(StartWait::Until {
            condition: ReturnCondition::Exit,
            ceiling_ms: NonZeroU64::new(1).expect("nonzero"),
        }));
        let outcome = start(
            &mut registry,
            &mut earlier,
            &request,
            &NoProcessLineage,
            processes,
            &trogonai_harness_host::CancelToken::new(),
            UnixMillis::new(0),
        )
        .await;
        assert!(
            matches!(outcome, ActionOutcome::Success(ActionResult::Start(_))),
            "expected a successful start, got {outcome:?}"
        );
    });

    futures_executor::block_on(async {
        let mut later = open_store_on(&home).await;
        let mut owner = later
            .open_owner_session(&owner_id, trogonai_harness_session::child_store::Mode::Writable)
            .await
            .expect("the owning session is still filed");
        let clock = FixedClock::new();
        let claim = crate::store::profile_store::load_or_create_owner_catalog_claim(
            &mut owner,
            crate::store::profile_store::OwnerCatalogAuthorityReload {
                profile_user: AuthorityText::new("p").expect("well-formed text"),
                durable_session_id: owner_id.clone(),
                workspace_root: AbsolutePath::new("/workspace").expect("a well-formed path"),
                transport_role: TransportRole::Interactive,
                actor: ActorRole::Human,
            },
            &FixedEntropy::repeating([3]),
            &clock,
            &trogonai_harness_host::memory::FixedTimer::on(clock.clone()),
            &trogonai_harness_host::CancelToken::new(),
        )
        .await
        .expect("the owner can claim its own catalog");
        let filters = crate::request::ListFilters {
            task_id: None,
            workspace_root: None,
            lifecycle: None,
            backend: None,
            owner_authority: Some(claim),
        };

        let fresh = registry::SupportedRegistry::for_seams(seams_with_backing_store(scripted));
        let listed = super::list(&fresh, &later, &filters, processes, &clock).await;

        let ActionOutcome::Success(ActionResult::List(result)) = listed else {
            panic!("expected the owner's terminals, got {listed:?}");
        };
        let ids: Vec<_> = result.as_slice().iter().map(|facts| facts.session_id.clone()).collect();
        assert_eq!(ids, vec![terminal_id.clone()]);
        later
            .open_terminal(&terminal_id)
            .await
            .expect("the terminal reopens from where it was filed");
        later.release_terminal(&terminal_id);
    });
}
