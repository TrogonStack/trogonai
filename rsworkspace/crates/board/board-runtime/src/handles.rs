//! Delegated credential handles. Each handle is a reservation aggregate on its own subject, so a
//! handle binds to exactly one owner and every write is a single-subject command.

use crate::legacy_bucket;
use anyhow::{Result, anyhow, bail};
use async_nats::jetstream::{self, kv};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    handle::{HandleError, HandleOwner, HandleState, ReleaseHandle, ReserveHandle},
    watcher::Owner,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_decider::{Decider, Evolve};
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError,
    SubjectState, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead,
};
use trogonai_proto::board::handles::v1;

mod constants;
use constants::{LEGACY_BUCKET, SCOPE};
pub use constants::{MAX_TTL_SECONDS, PREFIX};

pub fn now() -> Result<u64, std::time::SystemTimeError> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// The stored key for a token: its SHA-256 digest, so the token itself is never persisted.
fn handle_key(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

fn valid_key(key: &str) -> bool {
    key.len() == 43
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Clone)]
struct HandleResolver {
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
enum HandleResolveError {
    #[error("invalid handle key")]
    InvalidId,
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for HandleResolver {
    type Error = HandleResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        id: &str,
    ) -> Result<SubjectState, Self::Error> {
        if !valid_key(id) {
            return Err(HandleResolveError::InvalidId);
        }
        let subject = StreamSubject::new(format!("{}{id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// Legacy stored record shape, decoded only to import it into the reservation stream.
#[derive(Deserialize)]
struct LegacyHandle {
    board: String,
    owner: Owner,
}

#[derive(Clone)]
pub struct Handles {
    js: jetstream::Context,
    stream: jetstream::stream::Stream,
    snapshots: kv::Store,
}

impl Handles {
    pub(crate) fn new(js: jetstream::Context, stream: jetstream::stream::Stream, snapshots: kv::Store) -> Self {
        Self { js, stream, snapshots }
    }

    fn decider_store(&self) -> Result<JetStreamStore<HandleResolver>, SubjectScopeError> {
        Ok(
            JetStreamStore::builder(self.js.clone(), self.stream.clone(), self.snapshots.clone())
                .with_subject_resolver(HandleResolver {
                    scope: SubjectScope::new(SCOPE)?,
                }),
        )
    }

    /// Runs one command on a single handle subject. Domain rejections come back in the inner result.
    async fn run<C>(&self, command: &C) -> Result<Result<HandleState, HandleError>>
    where
        C: Decider<StreamId = str, State = HandleState, Event = v1::HandleEvent, DecideError = HandleError> + Sync,
    {
        let store = self.decider_store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(Ok(out.state)),
            Err(CommandError::Decide(error)) | Err(CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Rebuilds one handle from its stream. The flag is true when the stream has no events yet.
    async fn state(&self, key: &str) -> Result<(HandleState, bool)> {
        let store = self.decider_store()?;
        let page = store
            .read_stream(ReadStreamRequest {
                stream_id: key,
                from: ReadFrom::Beginning,
            })
            .await?;
        let mut state = HandleState::default();
        for event in &page.events {
            let EventDecodeOutcome::Decoded(decoded) = event.decode::<v1::HandleEvent>()? else {
                bail!("unexpected event type in handle stream");
            };
            state = state.evolve(&decoded)?;
        }
        Ok((state, page.events.is_empty()))
    }

    /// Reserves `key` for `holder`. Reserving again for the same holder is a no-op; a handle held
    /// by anyone else is rejected with [`HandleError::AlreadyReserved`].
    pub async fn reserve(&self, key: &str, holder: HandleOwner) -> Result<()> {
        let command = ReserveHandle {
            handle: key.to_owned(),
            holder,
            imported: false,
        };
        match self.run(&command).await? {
            Ok(_) | Err(HandleError::AlreadyHeld) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Releases the handle behind `token`. Only its current holder may release it.
    pub async fn release(&self, token: &str, holder: HandleOwner) -> Result<()> {
        let key = handle_key(token);
        self.backfill(&key).await?;
        let command = ReleaseHandle { handle: key, holder };
        self.run(&command).await??;
        Ok(())
    }

    /// Imports a legacy stored handle once, when its reservation stream is still empty.
    async fn backfill(&self, key: &str) -> Result<HandleState> {
        let (state, empty) = self.state(key).await?;
        if !empty {
            return Ok(state);
        }
        let Some(kv) = legacy_bucket::open(&self.js, LEGACY_BUCKET).await? else {
            return Ok(state);
        };
        let Some(bytes) = kv.get(key).await? else {
            return Ok(state);
        };
        let legacy: LegacyHandle = serde_json::from_slice(&bytes)?;
        let command = ReserveHandle {
            handle: key.to_owned(),
            holder: HandleOwner {
                board: legacy.board,
                owner: legacy.owner,
            },
            imported: true,
        };
        match self.run(&command).await? {
            Ok(state) => Ok(state),
            // A concurrent import or reservation already wrote the stream.
            Err(HandleError::AlreadyHeld | HandleError::AlreadyReserved) => Ok(self.state(key).await?.0),
            Err(error) => Err(error.into()),
        }
    }

    /// Binds a new random handle to `owner` on `board` and returns the bearer token.
    pub async fn issue(&self, board: &str, owner: Owner) -> Result<String> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| anyhow!("credential entropy unavailable"))?;
        let token = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(random));
        self.reserve(
            &handle_key(&token),
            HandleOwner {
                board: board.into(),
                owner,
            },
        )
        .await?;
        Ok(token)
    }

    pub async fn resolve(&self, token: &str, board: &str) -> Result<Option<Owner>> {
        if token.len() != PREFIX.len() + 43 || !token.starts_with(PREFIX) {
            return Ok(None);
        }
        let state = self.backfill(&handle_key(token)).await?;
        let Some(holder) = state.holder() else {
            return Ok(None);
        };
        let now = now()?;
        Ok((holder.board == board
            && holder.owner.delegated_cap.is_some()
            && holder.owner.delegated_until.is_some_and(|expiry| expiry > now))
        .then(|| holder.owner.clone()))
    }
}
