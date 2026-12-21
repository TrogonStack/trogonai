//! Small single-subject aggregates under one tenant subject scope, such as handle reservations,
//! request bindings, subscriptions and view catalogs. Each command touches exactly one subject and
//! guards on that subject's expected version. State is rebuilt from the subject's own events.

use crate::constants::KEYED_STREAM_KEY_LIMIT;
use anyhow::{Result, bail};
use async_nats::jetstream::{self, kv};
use std::sync::Arc;
use trogon_decider::Evolve;
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError,
    SubjectState, subject_current_position,
};
use trogon_decider_runtime::{EventDecode, EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead};

/// True for one or more dot-separated subject tokens of URL-safe characters.
fn valid_key(key: &str) -> bool {
    key.len() <= KEYED_STREAM_KEY_LIMIT
        && key.split('.').all(|token| {
            !token.is_empty()
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

#[derive(Clone)]
pub(crate) struct KeyedResolver {
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum KeyedResolveError {
    #[error("invalid aggregate key")]
    InvalidId,
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for KeyedResolver {
    type Error = KeyedResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        id: &str,
    ) -> Result<SubjectState, Self::Error> {
        if !valid_key(id) {
            return Err(KeyedResolveError::InvalidId);
        }
        let subject = StreamSubject::new(format!("{}{id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// The NATS handles keyed aggregates in one stream share. They add up to about 3 KB, so
/// [`KeyedStreams`] holds them behind an `Arc` to keep them out of the futures that hold it.
pub(crate) struct KeyedHandles {
    pub(crate) js: jetstream::Context,
    pub(crate) stream: jetstream::stream::Stream,
    pub(crate) snapshots: kv::Store,
}

/// One family of keyed aggregates, all under `scope`.
#[derive(Clone)]
pub(crate) struct KeyedStreams {
    handles: Arc<KeyedHandles>,
    scope: &'static str,
}

impl KeyedStreams {
    pub(crate) fn new(handles: Arc<KeyedHandles>, scope: &'static str) -> Self {
        Self { handles, scope }
    }

    pub(crate) fn store(&self) -> Result<JetStreamStore<KeyedResolver>, SubjectScopeError> {
        let KeyedHandles { js, stream, snapshots } = &*self.handles;
        Ok(
            JetStreamStore::builder(js.clone(), stream.clone(), snapshots.clone()).with_subject_resolver(
                KeyedResolver {
                    scope: SubjectScope::new(self.scope)?,
                },
            ),
        )
    }

    /// Rebuilds one aggregate from its own subject.
    pub(crate) async fn state<S, E>(&self, key: &str) -> Result<S>
    where
        S: Default + Evolve<E>,
        S::Error: std::error::Error + Send + Sync + 'static,
        E: EventDecode,
        E::Error: std::error::Error + Send + Sync + 'static,
    {
        let store = self.store()?;
        let page = Box::pin(store.read_stream(ReadStreamRequest {
            stream_id: key,
            from: ReadFrom::Beginning,
        }))
        .await?;
        let mut state = S::default();
        for event in &page.events {
            let EventDecodeOutcome::Decoded(decoded) = event.decode::<E>()? else {
                bail!("unexpected event type in {}", self.scope);
            };
            state = state.evolve(&decoded)?;
        }
        Ok(state)
    }
}
