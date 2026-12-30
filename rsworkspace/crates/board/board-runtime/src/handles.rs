//! Delegated credential handles. Each handle is a reservation aggregate on its own subject, so a
//! handle binds to exactly one owner and every write is a single-subject command.

use crate::keyed_streams::{KeyedHandles, KeyedStreams};
use anyhow::{Result, anyhow};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    handle::{HandleError, HandleOwner, HandleState, ReleaseHandle, ReserveHandle},
    watcher::Owner,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_decider::Decider;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, DecisionError, ReplayError};
use trogonai_proto::board::handles::v1;

mod constants;
use constants::SCOPE;
pub use constants::{MAX_TTL_SECONDS, PREFIX};

pub fn now() -> Result<u64, std::time::SystemTimeError> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// The stored key for a token: its SHA-256 digest, so the token itself is never persisted.
fn handle_key(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

#[derive(Clone)]
pub struct Handles {
    streams: KeyedStreams,
}

impl Handles {
    pub(crate) fn new(handles: Arc<KeyedHandles>) -> Self {
        Self {
            streams: KeyedStreams::new(handles, SCOPE),
        }
    }

    /// Runs one command on a single handle subject. Domain rejections come back in the inner result.
    async fn run<C>(&self, command: &C) -> Result<Result<HandleState, HandleError>>
    where
        C: Decider<StreamId = str, State = HandleState, Event = v1::HandleEvent, DecideError = HandleError> + Sync,
    {
        let store = self.streams.store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(Ok(out.into_state())),
            Err(
                CommandError::Decision(DecisionError::Decide(error) | DecisionError::Evolve(error))
                | CommandError::Replay(ReplayError::Evolve(error)),
            ) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Reserves `key` for `holder`. Reserving again for the same holder is a no-op; a handle held
    /// by anyone else is rejected with [`HandleError::AlreadyReserved`].
    pub async fn reserve(&self, key: &str, holder: HandleOwner) -> Result<()> {
        let command = ReserveHandle {
            handle: key.to_owned(),
            holder,
        };
        match self.run(&command).await? {
            Ok(_) | Err(HandleError::AlreadyHeld) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Releases the handle behind `token`. Only its current holder may release it.
    pub async fn release(&self, token: &str, holder: HandleOwner) -> Result<()> {
        let command = ReleaseHandle {
            handle: handle_key(token),
            holder,
        };
        self.run(&command).await??;
        Ok(())
    }

    async fn state(&self, key: &str) -> Result<HandleState> {
        self.streams.state::<HandleState, v1::HandleEvent>(key).await
    }

    /// Binds a new random handle to `owner` on `board` and returns the bearer token.
    pub async fn issue(&self, parent: &str, board: &str, owner: Owner) -> Result<String> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| anyhow!("credential entropy unavailable"))?;
        let token = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(random));
        self.reserve(
            &handle_key(&token),
            HandleOwner {
                parent: parent.into(),
                board: board.into(),
                owner,
            },
        )
        .await?;
        Ok(token)
    }

    pub async fn resolve(&self, parent: &str, token: &str, board: &str) -> Result<Option<Owner>> {
        if token.len() != PREFIX.len() + 43 || !token.starts_with(PREFIX) {
            return Ok(None);
        }
        let state = self.state(&handle_key(token)).await?;
        let Some(holder) = state.holder() else {
            return Ok(None);
        };
        let now = now()?;
        Ok((holder.parent == parent
            && holder.board == board
            && holder.owner.delegated_cap.is_some()
            && holder.owner.delegated_until.is_some_and(|expiry| expiry > now))
        .then(|| holder.owner.clone()))
    }
}
