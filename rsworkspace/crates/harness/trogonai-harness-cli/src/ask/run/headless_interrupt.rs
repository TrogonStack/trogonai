//! Polls for SIGINT/SIGTERM during one headless `trogonai-agent ask` run.
//!
//! This workspace denies `unsafe_code` everywhere, and `sigaction` needs it, so this seam uses `signal-hook`'s safe `flag::register` (ruling 5): it sets an `AtomicBool` on the signal instead of running arbitrary code on the signal thread.

mod constants;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use trogonai_harness_host::cancel::CancelToken;

use constants::{COORDINATOR_ACTIVE, FORWARD_POLL_INTERVAL, SIGINT_FLAG, SIGTERM_FLAG};
pub(crate) use constants::{EXIT_CODE_INTERRUPT, EXIT_CODE_TERMINATION};
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use signal_hook::flag;
use signal_hook::low_level;

/// Whether SIGINT or SIGTERM has arrived for the currently installed [`Scope`], independent of holding one.
pub(crate) fn cancel_requested() -> bool {
    SIGINT_FLAG.load(Ordering::SeqCst) || SIGTERM_FLAG.load(Ordering::SeqCst)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum HeadlessInterruptInstallError {
    /// A [`Scope`] is already installed for this process.
    #[error("HeadlessInterruptBusy")]
    HeadlessInterruptBusy,
}

/// A live SIGINT/SIGTERM poll, installed for the length of one headless run.
pub(crate) struct Scope {
    sigint: Arc<AtomicBool>,
    sigterm: Arc<AtomicBool>,
    sigint_id: Option<signal_hook::SigId>,
    sigterm_id: Option<signal_hook::SigId>,
    installed: bool,
}

impl Scope {
    /// Installs the poll, or returns a scope that reports nothing when `enabled` is false.
    pub fn install(enabled: bool) -> Result<Scope, HeadlessInterruptInstallError> {
        let inert = || Scope {
            sigint: Arc::new(AtomicBool::new(false)),
            sigterm: Arc::new(AtomicBool::new(false)),
            sigint_id: None,
            sigterm_id: None,
            installed: false,
        };
        if !enabled {
            return Ok(inert());
        }
        if COORDINATOR_ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(HeadlessInterruptInstallError::HeadlessInterruptBusy);
        }
        let sigint = Arc::clone(&SIGINT_FLAG);
        let sigterm = Arc::clone(&SIGTERM_FLAG);
        sigint.store(false, Ordering::SeqCst);
        sigterm.store(false, Ordering::SeqCst);
        let sigint_id = match flag::register(SIGINT, Arc::clone(&sigint)) {
            Ok(id) => id,
            Err(_) => {
                COORDINATOR_ACTIVE.store(false, Ordering::SeqCst);
                return Ok(inert());
            }
        };
        let sigterm_id = match flag::register(SIGTERM, Arc::clone(&sigterm)) {
            Ok(id) => id,
            Err(_) => {
                low_level::unregister(sigint_id);
                COORDINATOR_ACTIVE.store(false, Ordering::SeqCst);
                return Ok(inert());
            }
        };
        Ok(Scope {
            sigint,
            sigterm,
            sigint_id: Some(sigint_id),
            sigterm_id: Some(sigterm_id),
            installed: true,
        })
    }

    /// Whether SIGINT or SIGTERM arrived since installation.
    pub(crate) fn requested(&self) -> bool {
        self.installed && cancel_requested()
    }

    /// The exit code for whichever signal arrived.
    pub(crate) fn exit_code(&self) -> u8 {
        if self.sigterm.load(Ordering::SeqCst) {
            EXIT_CODE_TERMINATION
        } else {
            EXIT_CODE_INTERRUPT
        }
    }

    fn restore(&mut self, redeliver: bool) {
        if !self.installed {
            return;
        }
        if let Some(id) = self.sigint_id.take() {
            low_level::unregister(id);
        }
        if let Some(id) = self.sigterm_id.take() {
            low_level::unregister(id);
        }
        if redeliver {
            redeliver_caught_signal();
        }
        COORDINATOR_ACTIVE.store(false, Ordering::SeqCst);
        self.installed = false;
    }

    /// Cancels `cancel` once a signal arrives, so work parked on the run's
    /// token wakes instead of waiting for its next poll of the flags.
    pub(crate) fn forward_to(&self, cancel: CancelToken) -> Option<InterruptForwarder> {
        if !self.installed {
            return None;
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let watching = Arc::clone(&stopped);
        #[cfg(test)]
        let (idle, observed_idle) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("trogonai-ask-interrupt".to_owned())
            .spawn(move || {
                while !watching.load(Ordering::Acquire) {
                    if cancel_requested() {
                        cancel.cancel();
                        return;
                    }
                    std::thread::sleep(FORWARD_POLL_INTERVAL);
                    #[cfg(test)]
                    let _ = idle.try_send(());
                }
            })
            .ok()?;
        Some(InterruptForwarder {
            stopped,
            thread: Some(thread),
            #[cfg(test)]
            observed_idle,
        })
    }
}

/// Ends the process the way the signal a finished run caught would have, so whoever started it
/// sees the signal rather than an ordinary failure.
pub(crate) fn redeliver_caught_signal() {
    let signal = if SIGTERM_FLAG.load(Ordering::SeqCst) {
        SIGTERM
    } else if SIGINT_FLAG.load(Ordering::SeqCst) {
        SIGINT
    } else {
        return;
    };
    let _ = low_level::emulate_default_handler(signal);
}

/// The watch [`Scope::forward_to`] keeps, stopped when it is dropped.
pub(crate) struct InterruptForwarder {
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    observed_idle: std::sync::mpsc::Receiver<()>,
}

impl Drop for InterruptForwarder {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.restore(false);
    }
}

/// Serializes the tests that touch the process-wide signal state.
///
/// `cargo test` runs this binary's tests across threads, and [`Scope::install`] refuses a second concurrent scope by design, so the tests that install one, and the tests that read the flags without one, take this in turn instead. Acquiring it clears both flags, so a test that leaves one set (including one that leaves it set by panicking) does not carry into the next.
#[cfg(test)]
pub(crate) fn lock_process_signal_state() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    SIGINT_FLAG.store(false, Ordering::SeqCst);
    SIGTERM_FLAG.store(false, Ordering::SeqCst);
    guard
}

/// Raises the interrupt this run polls for, without a signal.
///
/// [`Scope::install`] clears both flags, so a test that leaves this set does not carry into the next installed scope.
#[cfg(any(test, feature = "test-support"))]
pub fn request_test_interrupt() {
    SIGINT_FLAG.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests;
