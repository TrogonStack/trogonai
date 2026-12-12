use std::sync::Arc;
use tokio::sync::Barrier;

#[derive(PartialEq, Eq)]
pub(super) enum Point {
    Acquire,
    Accept,
}

tokio::task_local! {
    pub(super) static AT: (Point, Arc<Barrier>);
    pub(super) static READY_EVOLUTIONS: std::cell::Cell<usize>;
    pub(super) static CHUNK_EVOLUTIONS: std::cell::Cell<usize>;
    pub(super) static CRASH_AFTER_READY: usize;
    pub(super) static CRASH_AFTER_CHUNK: usize;
    pub(super) static CRASH_AFTER_CLAIM: ();
}

pub(super) fn crash_after_claim() -> bool {
    CRASH_AFTER_CLAIM.try_with(|()| ()).is_ok()
}

pub(super) async fn synchronize(point: Point) {
    if let Ok(Some(barrier)) = AT.try_with(|(at, barrier)| (at == &point).then(|| barrier.clone())) {
        barrier.wait().await;
    }
}
