//! Unit tests for the `ask::question_asker` module.

use std::future::Future;
use std::pin::Pin;

use trogonai_harness_host::memory::FixedTimer;
use trogonai_harness_types::question::QuestionOption;

use super::*;

/// A future that is `Pending` exactly once, then `Ready`, so a race
/// built on it gets one real yield point: [`FixedTimer::sleep`] never
/// yields on its own (it advances a virtual clock and returns
/// immediately), which would otherwise let `NativeWorkerAsker::ask`'s
/// own cancellation-poll loop spin to completion inside a single `poll`
/// call without ever handing control back to `select` to notice
/// `answers` resolving. Same pattern as `crate::launcher`'s own
/// `StepOnce`, needed here for the same reason.
struct StepOnce {
    stepped: bool,
}

impl Future for StepOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        if self.stepped {
            std::task::Poll::Ready(())
        } else {
            self.stepped = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

struct YieldingTimer {
    inner: FixedTimer,
}

#[async_trait]
impl Timer for YieldingTimer {
    async fn sleep(&self, duration: std::time::Duration) {
        StepOnce { stepped: false }.await;
        self.inner.sleep(duration).await;
    }
}

fn yielding_timer() -> Arc<dyn Timer> {
    Arc::new(YieldingTimer {
        inner: FixedTimer::default(),
    })
}

fn entries() -> Vec<QuestionBatchEntry> {
    vec![QuestionBatchEntry::new(
        "pick one".to_owned(),
        vec![
            QuestionOption {
                label: "a".to_owned(),
                description: None,
            },
            QuestionOption {
                label: "b".to_owned(),
                description: None,
            },
        ],
    )]
}

/// Polls until `worker` shows a pending batch, so a test can act on it
/// the way the actual footer prompt would once it noticed one, without
/// racing the background thread that puts `ask`'s future to sleep.
fn wait_for_pending_batch(worker: &Mutex<WorkerRuntime>) {
    for _ in 0..1000 {
        if worker
            .lock()
            .expect("the worker lock is not poisoned")
            .snapshot_pending_question_batch()
            .is_some()
        {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("no question batch appeared on the worker in time");
}

/// Runs `asker.ask(&entries)` to completion on its own thread, the way
/// `run_native_interactive`'s own worker thread would run it, so the test
/// thread is free to act as the person answering (or the turn
/// cancelling) while it is still in flight. `ask`'s future does nothing
/// until polled, so awaiting it on the calling thread instead would never
/// let a test observe the batch mid-ask.
fn ask_in_background(
    asker: Arc<NativeWorkerAsker>,
    entries: Vec<QuestionBatchEntry>,
) -> std::thread::JoinHandle<Result<Answered, AskFailureError>> {
    std::thread::spawn(move || futures_executor::block_on(asker.ask(&entries)))
}

/// Driving the adapter through the same [`WorkerRuntime::ask_question_batch`]
/// entry point `run_native_interactive` wires it to: a batch put in is a
/// batch the panel would show, and answering it the way a person would
/// (`submit_question_batch_answer`) is what the adapter's future
/// resolves on.
#[test]
fn asks_the_worker_and_returns_what_the_person_chose() {
    let worker = Arc::new(Mutex::new(WorkerRuntime::new()));
    let asker = Arc::new(NativeWorkerAsker {
        worker: Arc::clone(&worker),
        wake_ui: Arc::new(|| {}),
        timer: yielding_timer(),
        tracer: Arc::new(Tracer::disabled()),
        cancel: CancelToken::new(),
    });

    let handle = ask_in_background(asker, entries());
    wait_for_pending_batch(&worker);
    worker
        .lock()
        .expect("the worker lock is not poisoned")
        .submit_question_batch_answer(Some(vec!["a".to_owned()]), &Tracer::disabled());

    let asked = handle.join().expect("the asking thread does not panic");
    assert_eq!(asked, Ok(Answered::Given(vec!["a".to_owned()])));
}

#[test]
fn a_declined_batch_is_answered_declined_not_failed() {
    let worker = Arc::new(Mutex::new(WorkerRuntime::new()));
    let asker = Arc::new(NativeWorkerAsker {
        worker: Arc::clone(&worker),
        wake_ui: Arc::new(|| {}),
        timer: yielding_timer(),
        tracer: Arc::new(Tracer::disabled()),
        cancel: CancelToken::new(),
    });

    let handle = ask_in_background(asker, entries());
    wait_for_pending_batch(&worker);
    worker
        .lock()
        .expect("the worker lock is not poisoned")
        .submit_question_batch_answer(None, &Tracer::disabled());

    let asked = handle.join().expect("the asking thread does not panic");
    assert_eq!(asked, Ok(Answered::Declined));
}

/// Cancelling the turn while the panel is still up withdraws the pending
/// batch and answers [`AskFailure::Interrupted`], which
/// [`trogonai_harness_agent::question_tool::AskUserQuestionTool::call`] turns into
/// [`trogonai_harness_contracts::ToolError::Cancelled`].
#[test]
fn a_cancelled_turn_withdraws_the_batch_and_is_interrupted() {
    let worker = Arc::new(Mutex::new(WorkerRuntime::new()));
    let cancel = CancelToken::new();
    let asker = Arc::new(NativeWorkerAsker {
        worker: Arc::clone(&worker),
        wake_ui: Arc::new(|| {}),
        timer: yielding_timer(),
        tracer: Arc::new(Tracer::disabled()),
        cancel: cancel.clone(),
    });

    let handle = ask_in_background(asker, entries());
    wait_for_pending_batch(&worker);
    cancel.cancel();

    let asked = handle.join().expect("the asking thread does not panic");
    assert_eq!(asked, Err(AskFailureError::Interrupted));
    assert!(
        worker
            .lock()
            .expect("the worker lock is not poisoned")
            .snapshot_pending_question_batch()
            .is_none(),
        "the withdrawn batch should not still be pending after cancellation"
    );
}
