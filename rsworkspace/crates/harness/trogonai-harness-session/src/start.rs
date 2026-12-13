//! Bringing a session into being through the store that keeps them.

use trogonai_harness_host::PrivateDirHandle;

use crate::child_store::{ChildStoreError, Mode, SessionChildCapability};
use crate::latest_publish::{HeldCommitWait, latest_cache_lifecycle};
use crate::layout;
use crate::loaded_writable::LoadedWritableSession;
use crate::log::{Options, SessionOpenError};
use crate::store::SessionStore;
use crate::summary_scan::initial_index_effect;
use crate::writable::{SessionHost, SessionStartError, WritableSession};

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
) -> Result<WritableSession, StartError> {
    Ok(
        start_writable_session_observing_latest(store, initial_state, options, wait, host)
            .await?
            .session,
    )
}

/// Starts a child session, written in the conversation format from the start.
///
/// A child is opened again right after it is made, and a session written in the
/// older event-log format would be imported into the conversation format on
/// that first open. A child never names the project's latest session, so it
/// needs none of the latest-pointer upkeep that format carries along.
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
    pub session: WritableSession,
    /// The prior ready pointer observed by the existing publication lifecycle.
    pub prior_latest: Option<crate::latest_pointer::LatestPointer>,
}

/// Starts a session while retaining the prior pointer without another disk read.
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
    let lifecycle = latest_cache_lifecycle(store, effect, wait)?.observing_prior_latest(observation.clone());
    let mut session = store
        .root()
        .start_writable_session_with_lifecycle(initial_state, options, Some(Box::new(lifecycle)), host)
        .await?;
    attach_writable_child_capability(store.root().display_root(), &mut session).await?;
    Ok(StartedSession {
        session,
        prior_latest: observation.get().cloned().flatten(),
    })
}

/// Gives a started session the hold it writes its managed children through.
///
/// The path is spelled from the sessions directory rather than asked of the handle, because
/// what it is for is telling a person where a file is, and a directory that has been replaced
/// under an open handle still answers with the name it had.
pub(crate) async fn attach_writable_child_capability(
    sessions_display_root: &std::path::Path,
    session: &mut WritableSession,
) -> Result<(), ChildStoreError> {
    let display_path = layout::session_dir(sessions_display_root, session.log().session_id());
    let handle: &std::sync::Arc<dyn PrivateDirHandle> = session.log().store().handle();
    let capability =
        SessionChildCapability::init(handle.clone(), display_path.to_string_lossy(), Mode::Writable).await?;
    session.install_child_capability(capability);
    Ok(())
}

/// Gives a loaded conversation session the hold it writes its managed children through.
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
