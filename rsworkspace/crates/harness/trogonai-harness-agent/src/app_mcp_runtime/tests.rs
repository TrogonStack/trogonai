use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use super::*;

#[derive(Debug)]
struct Runtime(u64);

#[derive(Debug, PartialEq, Eq)]
struct LoadError;

fn state(disposed: Arc<AtomicUsize>) -> State<Runtime, LoadError> {
    State::new(move |_runtime| {
        disposed.fetch_add(1, Ordering::Relaxed);
    })
}

#[test]
fn transactional_reload_retains_old_runtime_and_publishes_only_accepted_candidates() {
    let disposed = Arc::new(AtomicUsize::new(0));
    let state = state(Arc::clone(&disposed));
    state.install_initial(Some(Runtime(1)));

    let failed = state.reload(|_| Err(LoadError), |_, _| unreachable!());
    assert_eq!(failed, Err(LoadError));
    assert_eq!(state.acquire().expect("old runtime remains").read(|r| r.0), 1);

    let rejected = state
        .reload(
            |_| Ok(Some(Runtime(2))),
            |_, _| Ok(PreparedCandidate::blocked("candidate required server failed")),
        )
        .expect("blocked startup is an outcome");
    assert!(matches!(
        rejected,
        ReloadOutcome::RetainedRequiredFailure(message)
            if message.contains("candidate") && message.contains("required")
    ));
    assert_eq!(state.acquire().expect("old runtime remains").read(|r| r.0), 1);

    let degraded = state
        .reload(
            |_| Ok(Some(Runtime(3))),
            |runtime, _| Ok(PreparedCandidate::accepted(Some(runtime.0), StartupDecision::Degraded)),
        )
        .expect("optional failure publishes");
    assert_eq!(
        degraded,
        ReloadOutcome::Published {
            generation: Some(3),
            health: StartupDecision::Degraded,
        }
    );

    let empty = state
        .reload(|_| Ok(None), |_, _| unreachable!())
        .expect("empty configuration publishes");
    assert_eq!(
        empty,
        ReloadOutcome::Published {
            generation: None,
            health: StartupDecision::Ready,
        }
    );
    assert!(state.acquire().is_none());
    assert_eq!(disposed.load(Ordering::Relaxed), 3);
}

#[test]
fn pending_reload_returns_immediately_and_publishes_one_completion() {
    let state = state(Arc::new(AtomicUsize::new(0)));
    state.install_initial(Some(Runtime(1)));
    let started = Instant::now();
    state.begin_reload(
        |_| {
            thread::sleep(Duration::from_millis(100));
            Ok(None)
        },
        |_, _| unreachable!(),
    );
    assert!(started.elapsed() < Duration::from_millis(50));
    assert_eq!(state.acquire().expect("old runtime remains").read(|r| r.0), 1);
    assert!(state.take_reload_completion().is_none());

    let deadline = Instant::now() + Duration::from_secs(2);
    let completion = loop {
        if let Some(completion) = state.take_reload_completion() {
            break completion;
        }
        assert!(Instant::now() < deadline, "reload did not complete");
        thread::sleep(Duration::from_millis(1));
    };
    assert!(matches!(
        completion,
        ReloadCompletion::Outcome(ReloadOutcome::Published {
            generation: None,
            health: StartupDecision::Ready,
        })
    ));
    assert!(state.take_reload_completion().is_none());
    assert!(state.acquire().is_none());
}

#[test]
fn superseding_and_dropping_a_stalled_reload_cancel_before_join() {
    let state = state(Arc::new(AtomicUsize::new(0)));
    state.install_initial(Some(Runtime(1)));
    state.begin_reload(stalled_loader, |_, _| unreachable!());
    thread::sleep(Duration::from_millis(25));

    let supersede_started = Instant::now();
    state.begin_reload(|_| Ok(None), |_, _| unreachable!());
    assert!(supersede_started.elapsed() < Duration::from_secs(1));

    let deadline = Instant::now() + Duration::from_secs(2);
    while state.take_reload_completion().is_none() {
        assert!(Instant::now() < deadline, "replacement did not complete");
        thread::sleep(Duration::from_millis(1));
    }

    state.begin_reload(stalled_loader, |_, _| unreachable!());
    thread::sleep(Duration::from_millis(25));
    let drop_started = Instant::now();
    drop(state);
    assert!(drop_started.elapsed() < Duration::from_secs(1));
}

fn stalled_loader(cancel: &AtomicBool) -> Result<Option<Runtime>, LoadError> {
    while !cancel.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(1));
    }
    Ok(None)
}
