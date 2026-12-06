use crate::{Store, access::Caller, feed::Cursor};
use anyhow::{Result, ensure};
use async_nats::jetstream::kv;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::thread::ThreadState;
use sha2::{Digest, Sha256};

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
    pub async fn subscription(&self, board: &str, caller: &Caller, thread: &str) -> Result<Option<Cursor>> {
        Box::pin(self.read_thread(board, caller, thread)).await?;
        let key = Self::subscription_key(board, caller, thread)?;
        self.subscriptions
            .get(key)
            .await?
            .map(|data| Ok(serde_json::from_slice(&data)?))
            .transpose()
    }
    pub async fn set_subscription(&self, board: &str, caller: &Caller, thread: &str, subscribed: bool) -> Result<()> {
        Box::pin(self.read_thread(board, caller, thread)).await?;
        let key = Self::subscription_key(board, caller, thread)?;
        let bucket = &self.subscriptions;
        loop {
            let previous = bucket.entry(&key).await?;
            let active = previous.as_ref().is_some_and(|e| e.operation == kv::Operation::Put);
            if active == subscribed {
                return Ok(());
            }
            let revision = previous.map_or(0, |e| e.revision);
            if subscribed {
                let stream = self.js.get_stream("BOARD_EVENTS").await?;
                let cursor = Cursor::at(board, stream.cached_info().state.last_sequence);
                let result = bucket.update(&key, serde_json::to_vec(&cursor)?.into(), revision).await;
                match result {
                    Ok(_) => return Ok(()),
                    Err(e) if e.kind() == kv::UpdateErrorKind::WrongLastRevision => {}
                    Err(e) => return Err(e.into()),
                }
            } else {
                match bucket.delete_expect_revision(&key, Some(revision)).await {
                    Ok(()) => return Ok(()),
                    Err(e) if e.kind() == kv::DeleteErrorKind::WrongLastRevision => {}
                    Err(e) => return Err(e.into()),
                }
            }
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
