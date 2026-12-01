use std::sync::mpsc;
use std::time::Duration;

use futures_executor::block_on;

use super::*;

#[test]
fn work_runs_exactly_once_whether_or_not_a_thread_was_had() {
    let (done, finished) = mpsc::channel();
    run_on_worker(move || done.send(()).expect("the test is still listening"));
    finished.recv_timeout(Duration::from_secs(5)).expect("the work ran");
    assert!(
        finished.recv_timeout(Duration::from_millis(50)).is_err(),
        "the work must not run twice"
    );
}

#[test]
fn a_turn_cancelled_before_admission_starts_never_hands_anything_to_a_worker() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let empty = block_on(trogonai_harness_gateway::load_turn_images(
        &trogonai_harness_images::SnapshotDirectory::new(
            trogonai_harness_host::private_state::memory::MemoryPrivateDir::new()
                .put_dir("snapshots", trogonai_harness_host::Mode::PRIVATE_DIR),
            "/state/snapshots",
        ),
        &[],
        &trogonai_harness_images::CaptureBudget::unbounded(),
    ))
    .expect("nothing to read");

    let outcome = block_on(admit_off_thread(
        empty,
        ProviderImageLimits::conservative_fallback(),
        &cancel,
    ));

    assert!(matches!(outcome, AdmissionOutcome::Cancelled));
}
