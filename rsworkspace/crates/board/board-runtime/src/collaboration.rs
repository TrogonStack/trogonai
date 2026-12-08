use crate::{Store, access::Caller, constants::LEGACY_SUBSCRIPTIONS_BUCKET, feed::Cursor, legacy_bucket};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    subscription::{Subscribe, SubscriptionError, SubscriptionState, Unsubscribe},
    thread::ThreadState,
};
use sha2::{Digest, Sha256};
use trogon_decider::Decider;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::subscriptions::v1;

impl Store {
    /// Ordinary threads and issue discussions share one lock and comment history.
    pub async fn discussion(&self, board: &str, caller: &Caller, reference: &str) -> Result<(String, ThreadState)> {
        let id = if reference.bytes().all(|c| c.is_ascii_digit()) {
            Box::pin(self.get_issue(board, caller, reference)).await?.id
        } else {
            Box::pin(self.resolve_thread_id(board, &caller.access, reference)).await?
        };
        let state = Box::pin(self.read_thread(board, caller, &id)).await?;
        Ok((id, state))
    }
    fn subscription_key(board: &str, caller: &Caller, thread: &str) -> Result<String> {
        let binding = serde_json::to_vec(&(board, &caller.access.principal, &caller.profile, thread))?;
        Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(binding)))
    }
    /// Runs one command on a single subscription subject. Domain rejections come back in the inner result.
    async fn run_subscription<C>(&self, command: &C) -> Result<Result<SubscriptionState, SubscriptionError>>
    where
        C: Decider<
                StreamId = str,
                State = SubscriptionState,
                Event = v1::SubscriptionEvent,
                DecideError = SubscriptionError,
            > + Sync,
    {
        let store = self.subscriptions.store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(Ok(out.state)),
            Err(CommandError::Decide(error) | CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Rebuilds one subscription, importing its legacy stored record once when the stream is empty.
    async fn subscription_state(&self, board: &str, key: &str) -> Result<SubscriptionState> {
        let state = self
            .subscriptions
            .state::<SubscriptionState, v1::SubscriptionEvent>(key)
            .await?;
        if state.initialized() {
            return Ok(state);
        }
        let Some(kv) = legacy_bucket::open(self.subscriptions.js(), LEGACY_SUBSCRIPTIONS_BUCKET).await? else {
            return Ok(state);
        };
        let Some(bytes) = kv.get(key).await? else {
            return Ok(state);
        };
        let cursor: Cursor = serde_json::from_slice(&bytes)?;
        let command = Subscribe {
            subscription: key.to_owned(),
            position: cursor.position(board)?,
            imported: true,
        };
        match self.run_subscription(&command).await? {
            Ok(state) => Ok(state),
            // A concurrent import or subscription change already wrote the stream.
            Err(SubscriptionError::AlreadyImported | SubscriptionError::AlreadySubscribed) => {
                self.subscriptions
                    .state::<SubscriptionState, v1::SubscriptionEvent>(key)
                    .await
            }
            Err(error) => Err(error.into()),
        }
    }

    pub async fn subscription(&self, board: &str, caller: &Caller, thread: &str) -> Result<Option<Cursor>> {
        Box::pin(self.read_thread(board, caller, thread)).await?;
        let key = Self::subscription_key(board, caller, thread)?;
        let state = self.subscription_state(board, &key).await?;
        Ok(state.position().map(|position| Cursor::at(board, position)))
    }

    pub async fn set_subscription(&self, board: &str, caller: &Caller, thread: &str, subscribed: bool) -> Result<()> {
        Box::pin(self.read_thread(board, caller, thread)).await?;
        let key = Self::subscription_key(board, caller, thread)?;
        self.subscription_state(board, &key).await?;
        let result = if subscribed {
            // The notification floor is a board feed position, not a write guard.
            let stream = self.js.get_stream("BOARD_EVENTS").await?;
            let command = Subscribe {
                subscription: key,
                position: stream.cached_info().state.last_sequence,
                imported: false,
            };
            self.run_subscription(&command).await?
        } else {
            self.run_subscription(&Unsubscribe { subscription: key }).await?
        };
        match result {
            Ok(_) | Err(SubscriptionError::AlreadySubscribed | SubscriptionError::NotSubscribed) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
    pub async fn notification_cursor(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        after: Option<Cursor>,
    ) -> Result<Cursor> {
        let floor = self
            .subscription(board, caller, thread)
            .await?
            .ok_or(crate::access::AccessError::Denied)?;
        if let Some(after) = after {
            let position = after
                .next_sequence(board)
                .map_err(|_| crate::InvalidRequest("invalid notification cursor"))?;
            ensure!(
                position >= floor.next_sequence(board)?,
                crate::InvalidRequest("cursor precedes subscription")
            );
            return Ok(after);
        }
        Ok(floor)
    }
}
