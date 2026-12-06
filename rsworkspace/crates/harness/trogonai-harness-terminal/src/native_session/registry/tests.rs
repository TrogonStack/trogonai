use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::FutureExt;

use super::*;
use crate::attention::ActorRole;
use crate::authority::{AuthorityClaim, AuthorityGeneration, HolderProof, Principal, TerminalLifetime, TransportRole};
use crate::host::Registry;
use crate::lifecycle::Lifecycle;
use crate::request::{ListFilters, ScreenRequest};
use crate::shell::Backend;
use crate::text::AuthorityText;
use trogonai_harness_types::SessionId;

fn session_id() -> SessionId {
    SessionId::new("r-terminal").expect("a session name")
}

/// A resident session built through [`Session::for_tests`], since
/// nothing outside `session.rs` can otherwise construct one. Only
/// `lifecycle` and `live_counted` matter to `SupportedRegistry`; both
/// only ever surface through [`Session::is_recyclable`].
fn handle(id: &str, lifecycle: Lifecycle, live_counted: bool) -> SessionHandle {
    Rc::new(Mutex::new(Session::for_tests(
        SessionId::new(id).expect("a session name"),
        lifecycle,
        live_counted,
    )))
}

/// An empty table, the state [`SupportedRegistry::init`] would produce
/// once it exists, built from [`test_seams`].
fn registry() -> SupportedRegistry<'static> {
    SupportedRegistry::for_seams(test_seams())
}

/// A table with every slot occupied and unreferenced, so
/// [`SupportedRegistry::reserve`] must fall to its recycle loop. Every
/// index in `recyclable_at` holds a session
/// [`Session::is_recyclable`] reports true for; every other index holds
/// one it reports false for.
fn full_registry(recyclable_at: &[usize]) -> (SupportedRegistry<'static>, Vec<SessionHandle>) {
    let mut registry = registry();
    let mut sessions = Vec::with_capacity(MAX_SESSIONS);
    for (index, slot) in registry.sessions.iter_mut().enumerate() {
        let recyclable = recyclable_at.contains(&index);
        let lifecycle = if recyclable {
            Lifecycle::Exited
        } else {
            Lifecycle::Running
        };
        let session = handle(&format!("terminal-{index}"), lifecycle, !recyclable);
        *slot = Some(Rc::clone(&session));
        sessions.push(session);
    }
    (registry, sessions)
}

#[test]
fn reserve_takes_the_first_empty_slot() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);

    let reservation =
        futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");

    assert_eq!(reservation.index, 0);
    assert!(reservation.evicted.is_none());
    assert_eq!(registry.references[0].get(), 1);
    assert!(Rc::ptr_eq(
        registry.sessions[0].as_ref().expect("just reserved"),
        &session
    ));
}

#[test]
fn reserve_fills_the_next_empty_slot_once_the_first_is_taken() {
    let mut registry = registry();
    futures_executor::block_on(registry.reserve(handle("r-terminal", Lifecycle::Running, true)))
        .expect("an empty table always has room");

    let second = handle("terminal-2", Lifecycle::Running, true);
    let reservation = futures_executor::block_on(registry.reserve(Rc::clone(&second)))
        .expect("a table with one slot taken still has room");

    assert_eq!(reservation.index, 1);
    assert!(reservation.evicted.is_none());
}

#[test]
fn reserve_recycles_the_first_recyclable_slot_starting_from_the_cursor() {
    let (mut registry, sessions) = full_registry(&[2, 5]);
    registry.recycle_cursor = 3;
    let incoming = handle("terminal-new", Lifecycle::Running, true);

    let reservation =
        futures_executor::block_on(registry.reserve(Rc::clone(&incoming))).expect("a recyclable slot is available");

    assert_eq!(reservation.index, 5, "5 comes before 2 starting from cursor 3");
    assert!(matches!(
        &reservation.evicted,
        Some(evicted) if Rc::ptr_eq(evicted, &sessions[5])
    ));
    assert!(Rc::ptr_eq(
        registry.sessions[5].as_ref().expect("just reserved"),
        &incoming
    ));
    assert_eq!(registry.references[5].get(), 1);
    assert_eq!(registry.recycle_cursor, 6);
}

#[test]
fn reserve_returns_none_when_a_full_table_has_nothing_recyclable() {
    let (mut registry, _sessions) = full_registry(&[]);
    let incoming = handle("terminal-new", Lifecycle::Running, true);

    assert!(futures_executor::block_on(registry.reserve(incoming)).is_none());
}

#[test]
fn reserve_skips_a_recyclable_slot_that_is_still_referenced() {
    let (mut registry, sessions) = full_registry(&[0]);
    registry.references[0].set(1);
    let incoming = handle("terminal-new", Lifecycle::Running, true);

    let reservation = futures_executor::block_on(registry.reserve(incoming));

    assert!(
        reservation.is_none(),
        "the only recyclable slot is still referenced, so nothing can be evicted"
    );
    assert!(Rc::ptr_eq(
        registry.sessions[0].as_ref().expect("untouched"),
        &sessions[0]
    ));
}

#[test]
fn find_returns_none_on_an_empty_table() {
    let mut registry = registry();

    assert!(futures_executor::block_on(registry.find(&session_id())).is_none());
}

#[test]
fn find_matches_by_session_id_and_counts_a_reference() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");

    let found =
        futures_executor::block_on(registry.find(&session_id())).expect("the reserved session matches its own id");

    assert_eq!(found.index, 0);
    assert!(Rc::ptr_eq(&found.session, &session));
    assert_eq!(
        registry.references[0].get(),
        2,
        "reserve counted one reference and find counted a second"
    );
}

#[test]
fn find_returns_none_when_no_session_matches_the_id() {
    let mut registry = registry();
    futures_executor::block_on(registry.reserve(handle("r-terminal", Lifecycle::Running, true)))
        .expect("an empty table always has room");

    let other_id = SessionId::new("terminal-other").expect("a session name");
    assert!(futures_executor::block_on(registry.find(&other_id)).is_none());
}

/// Proves [`SupportedRegistry::remove_owned`] never waits when the slot
/// is already exactly what it is asked to remove.
struct PanicsOnSleep;

#[async_trait]
impl Timer for PanicsOnSleep {
    async fn sleep(&self, _duration: Duration) {
        panic!("removing a slot held alone with one reference never waits");
    }
}

#[test]
fn remove_owned_empties_a_slot_it_still_owns_alone_without_waiting() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");

    futures_executor::block_on(registry.remove_owned(0, &session, &PanicsOnSleep));

    assert!(registry.sessions[0].is_none());
    assert_eq!(registry.references[0].get(), 0);
}

/// Records that a wait started, then never resolves it: enough to prove
/// [`SupportedRegistry::remove_owned`] chose to retry, without needing
/// anything to end its loop, since nothing outside the registry can
/// mutate it while it holds `&mut self` across the wait.
struct RecordsThenPends {
    called: AtomicBool,
}

#[async_trait]
impl Timer for RecordsThenPends {
    async fn sleep(&self, _duration: Duration) {
        self.called.store(true, Ordering::SeqCst);
        std::future::pending::<()>().await;
    }
}

#[test]
fn remove_owned_waits_instead_of_removing_a_slot_still_referenced_elsewhere() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");
    registry.references[0].set(2);
    let timer = RecordsThenPends {
        called: AtomicBool::new(false),
    };

    let outcome = registry.remove_owned(0, &session, &timer).now_or_never();

    assert!(
        outcome.is_none(),
        "a second outstanding reference must not be torn down"
    );
    assert!(timer.called.load(Ordering::SeqCst), "it must have started a wait");
    assert!(registry.sessions[0].is_some());
}

#[test]
fn remove_owned_waits_instead_of_removing_a_slot_that_now_holds_a_different_session() {
    let mut registry = registry();
    let original = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&original))).expect("an empty table always has room");
    let replacement = handle("terminal-2", Lifecycle::Running, true);
    registry.sessions[0] = Some(Rc::clone(&replacement));
    let timer = RecordsThenPends {
        called: AtomicBool::new(false),
    };

    let outcome = registry.remove_owned(0, &original, &timer).now_or_never();

    assert!(
        outcome.is_none(),
        "the slot now belongs to someone else, so the original owner keeps waiting"
    );
    assert!(timer.called.load(Ordering::SeqCst), "it must have started a wait");
    assert!(Rc::ptr_eq(
        registry.sessions[0].as_ref().expect("the replacement is still there"),
        &replacement
    ));
}

#[test]
fn an_owned_reference_releases_its_count_when_a_pending_action_is_dropped() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("reservation");
    let reference = futures_executor::block_on(registry.find(&SessionId::new("r-terminal").expect("session id")))
        .expect("resident");
    let owned = registry.own_reference(reference);
    assert_eq!(registry.references[0].get(), 2);
    drop(owned);
    assert_eq!(registry.references[0].get(), 1);
}

#[test]
fn dropping_an_old_owned_reference_cannot_release_a_replacement_slot() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("reservation");
    let reference = futures_executor::block_on(registry.find(&SessionId::new("r-terminal").expect("session id")))
        .expect("resident");
    let owned = registry.own_reference(reference);
    let _old = registry.drain();
    futures_executor::block_on(registry.reserve(handle("terminal-2", Lifecycle::Running, true))).expect("replacement");
    drop(owned);
    assert_eq!(registry.references[0].get(), 1);
}

#[test]
fn release_reference_gives_back_one_reference_from_a_match() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");
    registry.references[0].set(2);

    registry.release_reference(0, &session);

    assert_eq!(registry.references[0].get(), 1);
}

#[test]
fn release_reference_is_a_no_op_when_the_slot_holds_a_different_session() {
    let mut registry = registry();
    let original = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&original))).expect("an empty table always has room");
    let other = handle("terminal-2", Lifecycle::Running, true);

    registry.release_reference(0, &other);

    assert_eq!(
        registry.references[0].get(),
        1,
        "a mismatched session must not change the slot it does not own"
    );
}

#[test]
fn release_reference_is_a_no_op_on_an_empty_slot() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);

    registry.release_reference(0, &session);

    assert_eq!(registry.references[0].get(), 0);
}

#[test]
#[should_panic(expected = "a released reference was already at zero")]
fn release_reference_refuses_to_go_negative_on_a_matching_slot() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    registry.sessions[0] = Some(Rc::clone(&session));

    registry.release_reference(0, &session);
}

#[test]
fn every_action_fails_as_unsupported_host_on_a_host_that_cannot_run_terminals() {
    let mut backend = UnsupportedRegistry;
    let cancelled = CancelToken::new();
    let request = ActionRequest::Screen(ScreenRequest {
        session_id: session_id(),
        authority: None,
    });
    assert_eq!(
        futures_executor::block_on(backend.begin_authorized(&request, &cancelled)),
        Ok(Step::Done(ActionOutcome::Failure(StructuredError {
            action: request.action(),
            code: StructuredErrorCode::UnsupportedHost,
            session_id: None,
            retryable: false,
        })))
    );
}

#[test]
fn a_listing_also_fails_as_unsupported_host_even_though_it_shows_no_session() {
    let mut backend = UnsupportedRegistry;
    let cancelled = CancelToken::new();
    let request = ActionRequest::List(ListFilters::default());
    let step =
        futures_executor::block_on(backend.begin_authorized(&request, &cancelled)).expect("never actually errors");
    let Step::Done(outcome) = step;
    assert_eq!(
        outcome,
        ActionOutcome::Failure(StructuredError {
            action: request.action(),
            code: StructuredErrorCode::UnsupportedHost,
            session_id: None,
            retryable: false,
        })
    );
}

#[test]
fn cancelling_on_an_unsupported_host_is_always_a_no_op() {
    let claim = AuthorityClaim {
        principal: Principal {
            profile_user: AuthorityText::new("profile-user").expect("a profile"),
            durable_session_id: session_id(),
            workspace_root: AuthorityText::new("/workspace").expect("a workspace"),
            cwd: AuthorityText::new("/workspace/project").expect("a directory"),
            transport_role: TransportRole::Interactive,
            backend: Backend::Native,
            lifetime: TerminalLifetime::Session,
        },
        actor: ActorRole::Agent,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("bytes nobody else can guess"),
        process_owner: None,
    };

    let mut registry = UnsupportedRegistry;
    futures_executor::block_on(registry.cancel_authorized(&session_id(), &claim))
        .expect("a host that cannot run terminals has nothing to fail cancelling either");
}

#[test]
fn a_failure_names_the_action_the_code_and_the_session_but_is_never_retryable() {
    assert_eq!(
        failure(Action::Wait, StructuredErrorCode::SessionNotFound, None),
        ActionOutcome::Failure(StructuredError {
            action: Action::Wait,
            code: StructuredErrorCode::SessionNotFound,
            session_id: None,
            retryable: false,
        })
    );
    assert_eq!(
        failure(Action::Start, StructuredErrorCode::CapacityExceeded, Some(session_id())),
        ActionOutcome::Failure(StructuredError {
            action: Action::Start,
            code: StructuredErrorCode::CapacityExceeded,
            session_id: Some(session_id()),
            retryable: false,
        })
    );
}

mod drain_and_deinit_tests;

mod finalize_recovered_close_tests;

mod require_close_candidate_tests;
