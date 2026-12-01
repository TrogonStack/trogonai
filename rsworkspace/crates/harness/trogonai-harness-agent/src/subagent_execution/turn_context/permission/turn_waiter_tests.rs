use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptResponse};
use trogonai_harness_subagent::approval_registry::{ApprovalWaiter, PersistenceError, ResponseSubmission};
use trogonai_harness_types::ModelId;
use trogonai_harness_types::gateway::Credential;

use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use crate::worker_runtime::{PermissionAsked, WorkerRuntime};

use super::TurnWaiter;

/// A runtime part way through a turn, which is the only state in which it
/// admits to being asked anything.
fn mid_turn() -> (Rc<RefCell<WorkerRuntime>>, Arc<Tracer>) {
    let tracer = Arc::new(Tracer::disabled());
    let mut runtime = WorkerRuntime::new();
    let prompt = QueuedPrompt::new(
        "go",
        PromptRoute {
            model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
            authorization: Credential::new("secret")
                .expect("a credential a route can carry")
                .into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    );
    runtime
        .enqueue_prompt(prompt, tracer.as_ref())
        .expect("an empty queue takes a prompt");
    runtime
        .try_take_next_prompt(tracer.as_ref())
        .expect("the prompt that was just queued");
    (Rc::new(RefCell::new(runtime)), tracer)
}

/// Asks the runtime something, and hands back the number an answer to it has
/// to name.
///
/// The [`PermissionAsked`] is handed back rather than dropped because it is
/// the turn's end of the question, and a test that let it go would be
/// pinning the behaviour of a question nobody is waiting on.
fn asked(worker: &Rc<RefCell<WorkerRuntime>>, tracer: &Tracer) -> (PermissionAsked, u64) {
    let mut runtime = worker.borrow_mut();
    let waiting = block_on(runtime.ask_permission(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        tracer,
    ))
    .expect("a fresh runtime has request numbers left");
    let request_id = runtime
        .snapshot_state()
        .pending_permission
        .expect("a question is open")
        .request_id();
    (waiting, request_id)
}

/// Whether the runtime is still blocked on a question.
fn still_asking(worker: &Rc<RefCell<WorkerRuntime>>) -> bool {
    worker.borrow().snapshot_state().pending_permission.is_some()
}

#[test]
fn an_answer_to_the_open_question_wakes_the_turn_once_the_write_has_landed() {
    let (worker, tracer) = mid_turn();
    let (waiting, request_id) = asked(&worker, tracer.as_ref());
    let turn = TurnWaiter::new(Rc::clone(&worker), Arc::clone(&tracer));
    let written = AtomicUsize::new(0);
    let commit = || -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + '_>> {
        written.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    };

    let submitted = block_on(turn.submit_response_after_commit(
        request_id,
        PromptResponse::new(PromptAnswer::Always, None),
        &commit,
    ))
    .expect("a write that landed");

    assert_eq!(submitted, ResponseSubmission::Accepted);
    assert_eq!(written.load(Ordering::SeqCst), 1);
    assert_eq!(block_on(waiting.answer()).answer(), PromptAnswer::Always);
    assert!(!still_asking(&worker), "the question the answer named is closed");
}

/// A write that is not finished the first time it is looked at.
///
/// Standing in for the real one, which is a file write: what matters to the
/// waiter is that there is a suspension point between deciding to answer and
/// answering, not what happens during it.
struct FinishesOnTheSecondLook(bool);

impl Future for FinishesOnTheSecondLook {
    type Output = Result<(), PersistenceError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.0 {
            return Poll::Ready(Ok(()));
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[test]
fn the_runtime_is_free_while_the_write_the_answer_waits_on_is_in_flight() {
    let (worker, tracer) = mid_turn();
    let (_waiting, request_id) = asked(&worker, tracer.as_ref());
    let turn = TurnWaiter::new(Rc::clone(&worker), Arc::clone(&tracer));
    let commit = || -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + '_>> {
        Box::pin(FinishesOnTheSecondLook(false))
    };

    let mut submission = Box::pin(turn.submit_response_after_commit(
        request_id,
        PromptResponse::new(PromptAnswer::Always, None),
        &commit,
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(
        submission.as_mut().poll(&mut cx).is_pending(),
        "the write has not landed yet, so the answer has not been let through"
    );

    // The waiter is suspended inside the write. Taking the runtime here is
    // what a second task on this executor would do, and it is what would
    // panic if the waiter were holding a borrow across that await. Nothing
    // in the types forbids it: the borrow being taken only after
    // `commit().await` returns is the reason this holds, and it is what this
    // test exists to pin.
    assert!(
        worker.borrow_mut().snapshot_state().pending_permission.is_some(),
        "the question is still open while its write is in flight"
    );

    assert_eq!(
        block_on(submission).expect("a write that landed"),
        ResponseSubmission::Accepted
    );
}

#[test]
fn a_write_that_refuses_leaves_the_question_open_and_nobody_woken() {
    let (worker, tracer) = mid_turn();
    let (_waiting, request_id) = asked(&worker, tracer.as_ref());
    let turn = TurnWaiter::new(Rc::clone(&worker), Arc::clone(&tracer));
    let attempted = AtomicUsize::new(0);
    let commit = || -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + '_>> {
        attempted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(PersistenceError::CommitFailed) })
    };

    let refused = block_on(turn.submit_response_after_commit(
        request_id,
        PromptResponse::new(PromptAnswer::Always, None),
        &commit,
    ));

    assert_eq!(refused, Err(PersistenceError::CommitFailed));
    assert_eq!(attempted.load(Ordering::SeqCst), 1);
    assert!(
        still_asking(&worker),
        "an answer nobody could write down answered nothing"
    );
}

#[test]
fn an_answer_naming_another_question_is_refused_before_anything_is_written() {
    let (worker, tracer) = mid_turn();
    let (_waiting, request_id) = asked(&worker, tracer.as_ref());
    let turn = TurnWaiter::new(Rc::clone(&worker), Arc::clone(&tracer));
    let written = AtomicUsize::new(0);
    let commit = || -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + '_>> {
        written.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    };

    let submitted = block_on(turn.submit_response_after_commit(
        request_id + 1,
        PromptResponse::new(PromptAnswer::Always, None),
        &commit,
    ))
    .expect("a stale answer is an outcome, not a failure");

    assert_eq!(submitted, ResponseSubmission::Stale);
    assert_eq!(
        written.load(Ordering::SeqCst),
        0,
        "a question nobody asked earns no durable record of its answer"
    );
    assert!(still_asking(&worker), "the open question stays open");
}

#[test]
fn an_answer_arriving_when_nothing_is_asked_writes_nothing() {
    let (worker, tracer) = mid_turn();
    let turn = TurnWaiter::new(Rc::clone(&worker), Arc::clone(&tracer));
    let written = AtomicUsize::new(0);
    let commit = || -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + '_>> {
        written.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    };

    let submitted =
        block_on(turn.submit_response_after_commit(1, PromptResponse::new(PromptAnswer::Always, None), &commit))
            .expect("an unasked answer is an outcome, not a failure");

    assert_eq!(submitted, ResponseSubmission::NoPending);
    assert_eq!(written.load(Ordering::SeqCst), 0);
}

#[test]
fn cancelling_the_turn_answers_the_question_it_is_blocked_on() {
    let (worker, tracer) = mid_turn();
    let (waiting, _request_id) = asked(&worker, tracer.as_ref());
    let turn = TurnWaiter::new(Rc::clone(&worker), Arc::clone(&tracer));

    turn.cancel_approval_turn();

    assert_eq!(block_on(waiting.answer()).answer(), PromptAnswer::Deny);
    assert!(
        !still_asking(&worker),
        "cancelling has to answer the question too, or the turn stays blocked"
    );
    assert!(worker.borrow().snapshot_state().cancel_requested);
}
