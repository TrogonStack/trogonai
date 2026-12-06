use crate::constants::{EDIT_INTERVAL, TEXT_CHUNK_LIMIT};
use channel_acp_port::{EditText, SendText, SendTyping, chunk_utf16};
use std::time::Duration;
use teloxide::Bot;
use teloxide::adaptors::Throttle;
use teloxide::adaptors::throttle::Limits;
use teloxide::requests::{Requester, RequesterExt as _};
use teloxide::types::{ChatAction, ChatId, Message, True};

#[cfg(test)]
mod tests;

/// Every request goes through teloxide's `Throttle`, which queues it inside
/// Telegram's limits: per chat, per group, and about thirty a second for the
/// bot as a whole. Each chat's reply paces its own edits, but many chats
/// streaming at once share the bot's budget, and a request over it would be
/// refused rather than delayed; queued, a busy bot is slower, never wrong.
pub struct TelegramOutbound {
    bot: Throttle<Bot>,
}

impl TelegramOutbound {
    /// Must be called inside a Tokio runtime: the throttle runs a worker task.
    pub fn new(bot: Bot) -> Self {
        Self {
            bot: bot.throttle(Limits::default()),
        }
    }
}

impl SendTyping<i64> for TelegramOutbound {
    type Error = teloxide::RequestError;
    type Output = True;

    async fn typing(&self, chat_id: i64) -> Result<Self::Output, Self::Error> {
        self.bot.send_chat_action(ChatId(chat_id), ChatAction::Typing).await
    }
}

impl SendText<i64> for TelegramOutbound {
    type Error = teloxide::RequestError;
    type Message = Message;

    async fn send_text(&self, chat_id: i64, text: &str) -> Result<Self::Message, Self::Error> {
        self.bot.send_message(ChatId(chat_id), text).await
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        chunk_utf16(text, TEXT_CHUNK_LIMIT)
    }
}

impl EditText<i64> for TelegramOutbound {
    type Edited = ();

    /// Telegram refuses an edit to the text a message already has. That is the
    /// edit's goal reached, not a failure: an earlier edit can land while its
    /// response is lost, and treating the refusal as an error would keep the
    /// reply from ever recording that text as shown.
    async fn edit_text(&self, chat_id: i64, sent: &Self::Message, text: &str) -> Result<Self::Edited, Self::Error> {
        match self.bot.edit_message_text(ChatId(chat_id), sent.id, text).await {
            Ok(_) | Err(teloxide::RequestError::Api(teloxide::ApiError::MessageNotModified)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn edit_interval(&self) -> Duration {
        EDIT_INTERVAL
    }
}
