use anyhow::{Context, Result};
use board_domain::thread::ThreadError;

use crate::{Store, access::Caller, connector_import::post_key};

impl Store {
    pub async fn find_connector_root(
        &self,
        board: &str,
        caller: &Caller,
        external_thread: &str,
        external_message: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let thread = crate::slack_import::root_id(caller, external_thread)?;
        let state = self.thread_state(board, &thread).await?;
        let Some(root) = state
            .root()
            .filter(|root| !root.is_deleted() && caller.authored_message(&root.author))
        else {
            return Ok(None);
        };
        let Some(metadata) = root.sync_import.as_ref().filter(|metadata| {
            metadata
                .origin
                .as_ref()
                .is_some_and(|origin| origin.thread() == external_thread)
        }) else {
            return Ok(None);
        };
        let channel = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        self.authorize_connector(board, caller, &channel, metadata.key.as_str())
            .await?;
        let message = match external_message {
            None => Some(root),
            Some(id) => state.messages.values().find(|message| {
                !message.is_deleted()
                    && caller.authored_message(&message.author)
                    && message.sync_import.as_ref().is_some_and(|candidate| {
                        candidate.key == metadata.key
                            && candidate
                                .origin
                                .as_ref()
                                .is_some_and(|origin| origin.thread() == external_thread && origin.message() == id)
                    })
            }),
        };
        Ok(message.map(|message| (thread, message.id.clone())))
    }

    pub async fn find_connector_post(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<Option<(String, String)>> {
        let Some((history, message)) = self.read_owned_bound_post(board, caller, &post_key(id)).await? else {
            return Ok(None);
        };
        let Some(stored) = history
            .state
            .messages
            .get(&message)
            .filter(|message| !message.is_deleted())
        else {
            return Ok(None);
        };
        let Some(metadata) = &stored.sync_import else {
            return Ok(None);
        };
        let channel = history
            .state
            .channel
            .as_deref()
            .context(ThreadError::NoThread)?
            .parse()?;
        self.authorize_connector(board, caller, &channel, metadata.key.as_str())
            .await?;
        Ok(Some((history.state.thread_id.context(ThreadError::NoThread)?, message)))
    }
}
