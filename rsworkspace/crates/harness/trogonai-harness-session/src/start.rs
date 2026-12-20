//! Bringing a session into being through the store that keeps them.

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::trace_log;

use crate::child_store::{ChildStoreError, Mode, SessionChildCapability};
use crate::constants::WRITABLE_TRACE_SCOPE as TRACE_SCOPE;
use crate::latest_publish::{HeldCommitWait, start_latest_pointer};
use crate::layout;
use crate::loaded_writable::LoadedWritableSession;
use crate::log::{CommitPreparation, Options, SessionOpenError};
use crate::store::SessionStore;
use crate::summary_scan::initial_index_effect;
use crate::writable::{SessionHost, SessionStartError};

/// Why a session could not be started in this store.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// There is no sessions directory to keep it in.
    #[error(transparent)]
    Unavailable(#[from] SessionOpenError),
    /// The directory would not become a session.
    #[error(transparent)]
    Start(#[from] SessionStartError),
    /// The session was made but will not take what is written beside its log.
    #[error(transparent)]
    Children(#[from] ChildStoreError),
}

/// Starts a session this store will be able to find again.
///
/// # Errors
///
/// See [`StartError`].
pub async fn start_writable_session(
    store: &SessionStore,
    initial_state: crate::durable_state::DurableSessionState,
    options: &Options,
    wait: HeldCommitWait,
    host: &SessionHost<'_>,
) -> Result<LoadedWritableSession, StartError> {
    Ok(
        start_writable_session_observing_latest(store, initial_state, options, wait, host)
            .await?
            .session,
    )
}

/// Starts a child session, which never names the project's latest session and so
/// needs none of the latest-pointer upkeep.
///
/// # Errors
///
/// See [`StartError`].
pub async fn start_child_session(
    store: &SessionStore,
    initial_state: crate::durable_state::DurableSessionState,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<LoadedWritableSession, StartError> {
    let mut session = store
        .root()
        .start_conversation_session(initial_state, options, host)
        .await?;
    attach_loaded_writable_child_capability(store.root().display_root(), &mut session).await?;
    Ok(session)
}

/// A fresh session and the workspace pointer it replaced.
pub struct StartedSession {
    /// The newly created writable session.
    pub session: LoadedWritableSession,
    /// The ready pointer this project had before the session took it.
    pub prior_latest: Option<crate::latest_pointer::LatestPointer>,
}

/// Starts a session in the conversation format and makes it its project's latest.
///
/// The pointer is moved once, around the start: the pending pointer is written
/// before the directory exists, so a run that dies in between leaves readers
/// waiting at the barrier and walking the directories rather than trusting the
/// pointer it had. Later commits leave the pointer alone. Each changes the session's `updated_at`, so the pointer
/// stops matching and taking the latest session up again finds it by walking
/// the directories, as for any session the conversation format has written.
///
/// # Errors
/// See [`start_writable_session`].
pub async fn start_writable_session_observing_latest(
    store: &SessionStore,
    initial_state: crate::durable_state::DurableSessionState,
    options: &Options,
    wait: HeldCommitWait,
    host: &SessionHost<'_>,
) -> Result<StartedSession, StartError> {
    let observation = std::sync::Arc::new(std::sync::OnceLock::new());
    let effect = initial_index_effect(&initial_state);
    let mut lifecycle = start_latest_pointer(store, effect, wait)?.observing_prior_latest(observation.clone());
    lifecycle
        .prepare(
            &CommitPreparation {
                session_id: initial_state.id.clone(),
                previous_workspace_root: initial_state.workspace_root.clone(),
                next_workspace_root: initial_state.workspace_root.clone(),
                commit_lock_deadline: options.commit_lock_deadline,
            },
            host.cancel,
        )
        .await
        .map_err(SessionStartError::from)?;
    let mut session = match store
        .root()
        .start_conversation_session(initial_state, options, host)
        .await
    {
        Ok(session) => session,
        Err(error) => {
            lifecycle.abort();
            return Err(error.into());
        }
    };
    if let Err(error) = lifecycle.publish(session.state()).await {
        // The session is on disk; a pointer left pending only sends readers
        // through the barrier to the directories, which find it.
        trace_log!(
            host.tracer,
            TRACE_SCOPE,
            "event=latest_cache_publish_failed err={}",
            error.name()
        );
    }
    attach_loaded_writable_child_capability(store.root().display_root(), &mut session).await?;
    Ok(StartedSession {
        session,
        prior_latest: observation.get().cloned().flatten(),
    })
}

/// Gives a loaded conversation session the hold it writes its managed children through.
///
/// The path is spelled from the sessions directory rather than asked of the handle, because
/// what it is for is telling a person where a file is, and a directory that has been replaced
/// under an open handle still answers with the name it had.
pub async fn attach_loaded_writable_child_capability(
    sessions_display_root: &std::path::Path,
    session: &mut LoadedWritableSession,
) -> Result<(), ChildStoreError> {
    if session.child_capability().is_ok() {
        return Ok(());
    }
    let display_path = layout::session_dir(sessions_display_root, session.log().session_id());
    let handle: &std::sync::Arc<dyn PrivateDirHandle> = session.log().store().handle();
    let capability =
        SessionChildCapability::init(handle.clone(), display_path.to_string_lossy(), Mode::Writable).await?;
    session.install_child_capability(capability);
    Ok(())
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
