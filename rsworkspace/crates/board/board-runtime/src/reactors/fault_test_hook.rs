//! Test-only fault injection for reactor steps, so a test can crash a step between recording a
//! command and running it, or between running it and settling it.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use tokio::sync::Barrier;

use super::FaultPoint as Point;

pub(crate) enum Action {
    Crash,
    Wait(Arc<Barrier>),
    /// Holds the first step that reaches the point until the test resumes it. Later steps pass.
    Pause(Arc<Pause>),
}

pub(crate) struct Pause {
    taken: AtomicBool,
    reached: Barrier,
    resume: Barrier,
}

impl Pause {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            taken: AtomicBool::new(false),
            reached: Barrier::new(2),
            resume: Barrier::new(2),
        })
    }

    /// Waits until a step is held at the point.
    pub(crate) async fn reached(&self) {
        self.reached.wait().await;
    }

    /// Lets the held step continue.
    pub(crate) async fn resume(&self) {
        self.resume.wait().await;
    }
}

pub(crate) struct Fault {
    pub(crate) board: String,
    pub(crate) point: Point,
    pub(crate) action: Action,
}

static FAULTS: Mutex<Vec<Arc<Fault>>> = Mutex::new(Vec::new());

/// Removes its fault when dropped, so a failing test never leaks one into another.
pub(crate) struct Installed(Arc<Fault>);

impl Drop for Installed {
    fn drop(&mut self) {
        FAULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|fault| !Arc::ptr_eq(fault, &self.0));
    }
}

pub(crate) fn install(fault: Fault) -> Installed {
    let fault = Arc::new(fault);
    FAULTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(fault.clone());
    Installed(fault)
}

/// Runs the fault installed for `board` at `point`, if any.
pub(crate) async fn reach(board: &str, point: Point) -> anyhow::Result<()> {
    let fault = FAULTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|fault| fault.board == board && fault.point == point)
        .cloned();
    match fault.as_deref().map(|fault| &fault.action) {
        Some(Action::Crash) => anyhow::bail!("injected reactor crash at {point:?}"),
        Some(Action::Wait(barrier)) => {
            barrier.wait().await;
            Ok(())
        }
        Some(Action::Pause(pause)) => {
            if !pause.taken.swap(true, Ordering::SeqCst) {
                pause.reached.wait().await;
                pause.resume.wait().await;
            }
            Ok(())
        }
        None => Ok(()),
    }
}
