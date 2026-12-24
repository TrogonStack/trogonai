use std::cell::Cell;
use std::sync::Arc;

use tokio::sync::Barrier;

pub struct CommitGate {
    pub barrier: Arc<Barrier>,
    waited: Cell<bool>,
}

impl CommitGate {
    pub fn new(barrier: Arc<Barrier>) -> Self {
        Self {
            barrier,
            waited: Cell::new(false),
        }
    }
}

tokio::task_local! {
    pub static BEFORE_TRIAGE_COMMIT: CommitGate;
}

pub(crate) async fn checkpoint() {
    let barrier = BEFORE_TRIAGE_COMMIT
        .try_with(|gate| {
            if gate.waited.replace(true) {
                None
            } else {
                Some(gate.barrier.clone())
            }
        })
        .ok()
        .flatten();
    if let Some(barrier) = barrier {
        barrier.wait().await;
    }
}
