use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use trogon_sealing::SeriesId;

use crate::journal_generation::JournalStore;
use crate::session_invalidation::{
    SessionInvalidationDenied, SessionInvalidationReady, SessionInvalidationReceiver, SessionInvalidationWatch,
    SessionInvalidationWatchError, SessionInvalidationWatchState,
};

#[cfg(any(test, feature = "test-support"))]
use crate::session_invalidation::ResumeProbe;

/// Failure while binding or running a provider-journal invalidation watch.
#[derive(Debug, thiserror::Error)]
pub enum JournalInvalidationWatchError {
    #[error("only the boot-pinned provider journal stream series with a checksummed account NKey is supported")]
    Series,
    #[error("the sealing key invalidation stream does not meet its protected KV profile")]
    Configuration,
    #[error("the sealing key invalidation stream incarnation changed")]
    StreamChanged,
    #[error("the sealing key invalidation stream could not be inspected")]
    Stream(#[source] jetstream::context::GetStreamError),
    #[error("the sealing key invalidation bucket could not be opened")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the sealing key invalidation leader last-key could not be read")]
    LastKey(#[source] async_nats::jetstream::stream::LastRawMessageError),
    #[error("the sealing key invalidation watch could not be opened")]
    Watch(#[source] async_nats::jetstream::kv::WatchError),
}

impl From<SessionInvalidationWatchError> for JournalInvalidationWatchError {
    fn from(error: SessionInvalidationWatchError) -> Self {
        match error {
            SessionInvalidationWatchError::Series => Self::Series,
            SessionInvalidationWatchError::Configuration => Self::Configuration,
            SessionInvalidationWatchError::StreamChanged => Self::StreamChanged,
            SessionInvalidationWatchError::Stream(error) => Self::Stream(error),
            SessionInvalidationWatchError::Bucket(error) => Self::Bucket(error),
            SessionInvalidationWatchError::LastKey(error) => Self::LastKey(error),
            SessionInvalidationWatchError::Watch(error) => Self::Watch(error),
        }
    }
}

/// Series-bound receiver for one boot-pinned provider journal watch.
///
/// Wraps the Session receiver privately so Journal callers never receive a
/// Session-named handle, without relaxing Session constructors.
#[derive(Clone, Debug)]
pub struct JournalInvalidationReceiver {
    pub(crate) inner: SessionInvalidationReceiver,
}

impl JournalInvalidationReceiver {
    pub fn series(&self) -> &SeriesId {
        self.inner.series()
    }

    /// Latest snapshot. Channel closure is Unhealthy(WatchLost).
    pub fn state(&self) -> Result<SessionInvalidationWatchState, SessionInvalidationDenied> {
        self.inner.state()
    }

    /// Denies until Ready. Callers retain [`SessionInvalidationReady::health_generation`]
    /// and re-check with [`Self::authority_changed`].
    pub fn require_ready(&self) -> Result<SessionInvalidationReady, SessionInvalidationDenied> {
        self.inner.require_ready()
    }

    /// True when the sender closed or `health_generation` moved since `generation`.
    pub fn authority_changed(&self, generation: u64) -> bool {
        self.inner.authority_changed(generation)
    }

    /// Waits for the next published state. Closed sender yields WatchLost.
    pub async fn changed(&mut self) -> Result<(), SessionInvalidationDenied> {
        self.inner.changed().await
    }

    pub fn borrow_and_update(&mut self) -> Result<SessionInvalidationWatchState, SessionInvalidationDenied> {
        self.inner.borrow_and_update()
    }
}

/// Bound watch over one tenant provider-journal series in `SEALING_KEY_INVALIDATIONS`.
///
/// Boot-pinned to exactly one [`JournalStore`]. The watch never creates the bucket and
/// keeps mutable state on the private Session machinery instance.
pub struct JournalInvalidationWatch {
    journal: JournalStore,
    inner: SessionInvalidationWatch,
}

impl JournalInvalidationWatch {
    /// Opens an existing protected bucket for one journal series. Provisioning owns creation.
    ///
    /// Production requires at least three replicas. `series` must name the boot-pinned
    /// journal store with a checksummed account NKey tenant.
    pub async fn bind(
        context: jetstream::Context,
        journal: JournalStore,
        series: SeriesId,
    ) -> Result<Self, JournalInvalidationWatchError> {
        let inner = SessionInvalidationWatch::bind_for_stream(context, series, journal.as_str()).await?;
        Ok(Self { journal, inner })
    }

    /// Test/support binding that may lower the replica floor against a single-node JetStream.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_with_replicas(
        context: jetstream::Context,
        journal: JournalStore,
        series: SeriesId,
        replicas: usize,
    ) -> Result<Self, JournalInvalidationWatchError> {
        let inner =
            SessionInvalidationWatch::bind_for_stream_with_replicas(context, series, journal.as_str(), replicas)
                .await?;
        Ok(Self { journal, inner })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_resume_probe(self, probe: ResumeProbe) -> Self {
        Self {
            journal: self.journal,
            inner: self.inner.with_resume_probe(probe),
        }
    }

    pub fn journal(&self) -> JournalStore {
        self.journal
    }

    pub fn series(&self) -> &SeriesId {
        self.inner.series()
    }

    /// Latest typed state. Prefer [`JournalInvalidationReceiver::require_ready`] for grants.
    pub fn state(&self) -> SessionInvalidationWatchState {
        self.inner.state()
    }

    /// Series-bound change notifications for issuer grant withdrawal and holder fence updates.
    pub fn subscribe(&self) -> JournalInvalidationReceiver {
        JournalInvalidationReceiver {
            inner: self.inner.subscribe(),
        }
    }

    /// Runs catch-up, live watch, and same-process resume until `shutdown` cancels.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), JournalInvalidationWatchError> {
        self.inner.run(shutdown).await.map_err(Into::into)
    }
}
