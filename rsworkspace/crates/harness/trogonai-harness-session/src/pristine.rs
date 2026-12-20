//! Throwing away a session nothing ever happened in.
//!
//! Removing it is only safe while it is certain the directory holds nothing:
//! this store may write, the session was started by this store rather than
//! handed over from another, nothing has been written into it, and the pointer
//! that would name it as the project's latest has been told first. The answer
//! says which of those held, because a caller that asked for a discard and got
//! [`PristineDiscardDisposition::Indeterminate`] has to assume the directory is
//! half gone.

use crate::constants::PRISTINE_TRACE_SCOPE as TRACE_SCOPE;
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;

use crate::loaded_writable::LoadedWritableSession;
use crate::log_markers::OpenMode;
use crate::native_writable::NativeWritableSession;
use crate::store::SessionStore;

/// What became of a session that was asked to be thrown away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PristineDiscardDisposition {
    /// The directory is gone and its parent has been synced.
    Discarded,
    /// Nothing was touched, because something about the session said not to.
    Retained,
    /// The removal started and nothing can say whether it finished.
    Indeterminate,
}

impl PristineDiscardDisposition {
    /// The word a trace line spells this with.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Discarded => "discarded",
            Self::Retained => "retained",
            Self::Indeterminate => "indeterminate",
        }
    }
}

impl SessionStore {
    /// Throws away a native session that was started here and never used.
    pub async fn discard_pristine_native_session(
        &self,
        session: NativeWritableSession,
        tracer: &Tracer,
    ) -> PristineDiscardDisposition {
        match session {
            // Nothing starts a root session in the event-log format any more, so one offered here
            // was left by an older runtime. It is kept where it is.
            NativeWritableSession::EventLog(_) => {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "event=pristine_session_discard disposition=retained reason=event_log_format"
                );
                PristineDiscardDisposition::Retained
            }
            NativeWritableSession::Conversation(session) => {
                self.discard_pristine_conversation_session(session, tracer).await
            }
        }
    }

    async fn discard_pristine_conversation_session(
        &self,
        session: LoadedWritableSession,
        tracer: &Tracer,
    ) -> PristineDiscardDisposition {
        if !matches!(self.root().mode(), OpenMode::Writable)
            || self.workspace_root() != &session.state().workspace_root
            || !session.is_pristine_started()
        {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=pristine_session_discard disposition=retained reason=guard_failed"
            );
            return PristineDiscardDisposition::Retained;
        }
        if !session.stands_in(self.root().display_root()) {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=pristine_session_discard disposition=retained reason=store_root_mismatch"
            );
            return PristineDiscardDisposition::Retained;
        }
        let Some(sessions) = self.root().sessions() else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=pristine_session_discard disposition=indeterminate stage=sessions_root"
            );
            return PristineDiscardDisposition::Indeterminate;
        };
        let Ok(name) = LeafName::new(session.active_id().as_str()) else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=pristine_session_discard disposition=retained reason=guard_failed"
            );
            return PristineDiscardDisposition::Retained;
        };
        if let Err(failure) = sessions.handle().remove_child_tree(&name).await {
            let failure = failure.name();
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=pristine_session_discard disposition=indeterminate stage=delete err={failure}"
            );
            return PristineDiscardDisposition::Indeterminate;
        }
        if let Err(error) = sessions.sync().await {
            let error = error.name();
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=pristine_session_discard disposition=indeterminate stage=sync err={error}"
            );
            return PristineDiscardDisposition::Indeterminate;
        }
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event=pristine_session_discard disposition=discarded"
        );
        PristineDiscardDisposition::Discarded
    }
}

#[cfg(test)]
#[path = "pristine_tests.rs"]
mod tests;
