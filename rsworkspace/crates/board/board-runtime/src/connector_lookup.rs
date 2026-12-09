use anyhow::{Context, Result, ensure};
use board_domain::thread::ThreadError;

use crate::{Store, access::Caller, connector_import::post_key};

impl Store {
    pub async fn find_legacy_connector_post(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        id: &str,
    ) -> Result<Option<(String, String)>> {
        self.authorize_connector_owner(board, caller, key).await?;
        let binding = format!("board.slack.import.{key}:{id}");
        if !self.has_owned_request_binding(board, caller, &binding).await? {
            return Ok(None);
        }
        let (history, message) = self
            .read_owned_bound_post(board, caller, &binding)
            .await?
            .ok_or(ThreadError::KeyConflict)?;
        let stored = history.state.message(&message).ok_or(ThreadError::KeyConflict)?;
        ensure!(
            stored.slack_origin.as_option().is_some_and(|origin| origin.key == key),
            ThreadError::KeyConflict
        );
        let channel = history
            .state
            .channel
            .as_deref()
            .context(ThreadError::NoThread)?
            .parse()?;
        self.authorize_connector(board, caller, &channel, key).await?;
        Ok(Some((
            history
                .state
                .thread_id
                .as_deref()
                .context(ThreadError::NoThread)?
                .to_owned(),
            message,
        )))
    }

    pub async fn find_connector_root(
        &self,
        board: &str,
        caller: &Caller,
        external_thread: &str,
        external_message: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let target: board_domain::thread::ConnectorTarget = external_thread.to_owned().try_into()?;
        self.authorize_connector_owner(board, caller, target.key()).await?;
        let claimed_message = match external_message {
            Some(message) => {
                self.connector_claimed_message(board, caller, target.key(), external_thread, message)
                    .await?
            }
            None => None,
        };
        let claimed_thread = match &claimed_message {
            Some((root, _)) => Some(root.clone()),
            None => {
                self.connector_claimed_thread(board, caller, target.key(), external_thread)
                    .await?
            }
        };
        if let Some(thread) = claimed_thread {
            let state = self.read_thread(board, caller, &thread).await?;
            let Some(root) = state.root().filter(|root| !root.is_deleted()) else {
                return Ok(None);
            };
            let channel = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
            self.authorize_connector(board, caller, &channel, target.key()).await?;
            let message = match external_message {
                None => root.id.clone(),
                Some(_) => {
                    let Some((claimed_root, message)) = claimed_message else {
                        return Ok(None);
                    };
                    ensure!(
                        claimed_root == thread,
                        crate::connector_delivery::ConnectorDeliveryError::Unavailable
                    );
                    message
                }
            };
            return Ok(state
                .message(&message)
                .filter(|message| !message.is_deleted())
                .map(|_| (thread, message)));
        }
        let thread = crate::slack_import::root_id(caller, external_thread)?;
        let state = self.thread_state(board, &thread).await?;
        let Some(root) = state
            .root()
            .filter(|root| !root.is_deleted() && caller.authored_message(&root.author))
        else {
            return Ok(None);
        };
        let Some(metadata) = root.sync_import.as_option().filter(|metadata| {
            metadata
                .origin
                .as_option()
                .is_some_and(|origin| origin.thread() == external_thread)
        }) else {
            return Ok(None);
        };
        let channel = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        self.authorize_connector(
            board,
            caller,
            &channel,
            metadata.key.as_option().map_or("", |key| key.value.as_str()),
        )
        .await?;
        let message = match external_message {
            None => Some(root),
            Some(id) => state.messages().find(|message| {
                !message.is_deleted()
                    && caller.authored_message(&message.author)
                    && message.sync_import.as_option().is_some_and(|candidate| {
                        candidate.key == metadata.key
                            && candidate
                                .origin
                                .as_option()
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
        let Some(stored) = history.state.message(&message).filter(|message| !message.is_deleted()) else {
            return Ok(None);
        };
        let Some(metadata) = stored.sync_import.as_option() else {
            return Ok(None);
        };
        let channel = history
            .state
            .channel
            .as_deref()
            .context(ThreadError::NoThread)?
            .parse()?;
        self.authorize_connector(
            board,
            caller,
            &channel,
            metadata.key.as_option().map_or("", |key| key.value.as_str()),
        )
        .await?;
        Ok(Some((
            history
                .state
                .thread_id
                .as_deref()
                .context(ThreadError::NoThread)?
                .to_owned(),
            message,
        )))
    }
}
