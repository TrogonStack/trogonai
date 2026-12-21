//! Drains a native terminal handle's event stream into the owning
//! [`Session`], the native counterpart to
//! [`super::super::drive_tmux_control`].
//!
//! `ShellReady` and `CommandStarted` each carry the started process's
//! [`trogonai_harness_host::ProcessId`], forwarded as `frame.value` the same way the tmux
//! backend's own control frames already do; [`Session::publish_started`]
//! decodes it back through `ProcessId::new`, so an out-of-range value still
//! fails closed through that existing path rather than a bespoke one added
//! here.

use std::rc::Rc;

use futures_util::StreamExt;
use futures_util::lock::Mutex;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::terminal_session::{TerminalEvent, TerminalLifecycle, TerminalStartupFailure};
use trogonai_harness_types::time::UnixMillis;

use crate::store::durable_session::ProfileCapacity;
use crate::tmux_session::BackendSeams as TmuxBackendSeams;

use super::super::{ControlFrame, ControlKind};
use super::{ControlSeams, Session};

/// [`Session::drive`]'s native control sub-future.
///
/// Takes its event stream from `session.native_handle` directly, one time:
/// [`trogonai_harness_host::terminal_session::TerminalHandle::events`] answers `None` on every call after its first,
/// so a session with no native handle, or one whose events another caller
/// already took, makes this return at once with nothing to drive. This
/// mirrors [`super::super::drive_output`]'s own `tmux_capture`-or-return-early
/// shape for the tmux backend's analogous resource.
pub(crate) async fn drive_native_control(
    session: &Rc<Mutex<Session>>,
    timer: &dyn Timer,
    clock: &dyn Clock,
    processes: &dyn BackgroundProcesses,
    profile: &dyn ProfileCapacity,
    tmux: &TmuxBackendSeams<'_>,
) {
    let taken = {
        let mut guard = session.lock().await;
        guard.native_handle.as_mut().and_then(|handle| handle.events())
    };
    let Some(mut events) = taken else {
        return;
    };

    loop {
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        match events.next().await {
            Some(Ok(TerminalEvent::Output(bytes))) => {
                let mut guard = session.lock().await;
                guard.append_output(&bytes, now, profile).await;
            }
            Some(Ok(TerminalEvent::Lifecycle(lifecycle))) => {
                let control_seams = ControlSeams {
                    timer,
                    clock,
                    processes,
                    profile,
                    tmux,
                };
                let frame = control_frame_for_lifecycle(lifecycle);
                let mut guard = session.lock().await;
                guard.handle_control(frame, &control_seams, now).await;
            }
            Some(Ok(TerminalEvent::Ended(status))) => {
                let mut guard = session.lock().await;
                guard.set_term(status, now, profile).await;
            }
            Some(Err(_)) | None => {
                let mut guard = session.lock().await;
                guard.mark_lost(now).await;
                break;
            }
        }
    }
    session.lock().await.mark_not_live();
}

/// Translates a [`TerminalLifecycle`] into the [`ControlFrame`] shape
/// [`Session::handle_control`] already knows how to interpret.
///
/// `Prepared` carries no payload of its own in a `TerminalLifecycle`, so it
/// becomes a frame with `value: 0`. `ShellReady` and `CommandStarted` each
/// carry a [`trogonai_harness_host::ProcessId`], converted to the `u32` `frame.value`
/// carries the same way [`Session::publish_started`]'s own signal-encoding
/// sibling does; a pid that could never have come from `ProcessId::new` in
/// the first place has nothing to fall back to, so this fails closed to `0`.
///
/// `StartupFailed` maps its [`TerminalStartupFailure`] to the `frame.value`
/// [`Session::handle_control`]'s own `ControlKind::StartupFailed` arm
/// expects, by variant name rather than declaration order: the two enums
/// order their variants differently.
fn control_frame_for_lifecycle(lifecycle: TerminalLifecycle) -> ControlFrame {
    match lifecycle {
        TerminalLifecycle::Prepared => ControlFrame {
            kind: ControlKind::Prepared,
            value: 0,
        },
        TerminalLifecycle::ShellReady(pid) => ControlFrame {
            kind: ControlKind::ShellReady,
            value: u32::try_from(pid.get()).unwrap_or(0),
        },
        TerminalLifecycle::CommandStarted(pid) => ControlFrame {
            kind: ControlKind::CommandStarted,
            value: u32::try_from(pid.get()).unwrap_or(0),
        },
        TerminalLifecycle::StartupFailed(failure) => {
            let value = match failure {
                TerminalStartupFailure::ShellUnavailable => 1,
                TerminalStartupFailure::ProfileFailed => 2,
                TerminalStartupFailure::ControlFailed => 3,
            };
            ControlFrame {
                kind: ControlKind::StartupFailed,
                value,
            }
        }
    }
}

#[cfg(test)]
mod tests;
