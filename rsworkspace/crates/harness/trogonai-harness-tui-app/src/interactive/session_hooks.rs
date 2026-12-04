//! Fires `SessionStart` and `SessionEnd` as the live session changes.
//!
//! The interactive runtime switches sessions from many places (a fresh
//! session, `/resume`, a fork, a session's first prompt putting it on disk),
//! so rather than fire from each, the composition reports what the live
//! session is now and this decides what changed. Reporting the same thing
//! twice fires nothing.

use std::sync::Mutex;

use trogonai_harness_agent::{LifecycleContext, dispatch_session_end, dispatch_session_start};
use trogonai_harness_contracts::Scope;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::SessionId;

/// The live session as hooks were last told about it.
#[derive(Default)]
pub(super) struct SessionHooks {
    announced: Mutex<Option<(SessionId, bool)>>,
}

impl SessionHooks {
    /// Tells hooks about `live` (the live session and whether it is on disk)
    /// if it differs from what they were last told.
    ///
    /// A different session ends the one announced before it. The same session
    /// reaching disk is announced again, now resumable.
    pub(super) fn sync(&self, view: &HookRuntimeView, scope: &Scope, live: Option<(SessionId, bool)>) {
        let mut announced = self.announced.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *announced == live {
            return;
        }
        if let Some((previous, _)) = announced.as_ref()
            && live.as_ref().is_none_or(|(id, _)| id != previous)
        {
            end(view, scope, previous.clone());
        }
        if let Some((id, resumable)) = &live {
            let session = scope.clone().in_session(id.clone());
            dispatch_to_completion(|| {
                futures_executor::block_on(dispatch_session_start(
                    &LifecycleContext::new(view, &session),
                    *resumable,
                ));
            });
        }
        *announced = live;
    }

    /// `scope` in the session hooks were last told about, so that what
    /// happens inside it names it too.
    pub(super) fn scope(&self, scope: &Scope) -> Scope {
        let announced = self.announced.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match announced.as_ref() {
            Some((id, _)) => scope.clone().in_session(id.clone()),
            None => scope.clone(),
        }
    }

    /// Ends the announced session, if there is one, so hooks can release what
    /// they claimed before the session is replaced or the process exits.
    pub(super) fn end(&self, view: &HookRuntimeView, scope: &Scope) {
        let previous = self
            .announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((id, _)) = previous {
            end(view, scope, id);
        }
    }
}

fn end(view: &HookRuntimeView, scope: &Scope, session: SessionId) {
    let session = scope.clone().in_session(session);
    dispatch_to_completion(|| {
        futures_executor::block_on(dispatch_session_end(&LifecycleContext::new(view, &session)));
    });
}

/// Runs a lifecycle dispatch to completion from synchronous code, and waits
/// for it.
///
/// The composition's synchronous methods are also reached from inside the
/// app's own `block_on`: `/fork` and `/new` end the live session there, and a
/// frame flushed while a prompt runs can announce one. `futures_executor`
/// refuses to be entered twice on one thread, so the dispatch gets a thread
/// of its own, which has no executor entered. The caller still waits, so a
/// hook has finished with a session before it is torn down.
pub(super) fn dispatch_to_completion<T: Send>(dispatch: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        scope
            .spawn(dispatch)
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

#[cfg(test)]
mod tests;
