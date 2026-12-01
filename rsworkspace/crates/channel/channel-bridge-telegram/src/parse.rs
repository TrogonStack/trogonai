#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use channel_telegram::media_of;
use teloxide::types::{Update, UpdateKind};
use tracing::warn;
use trogon_channel::{
    AlbumRef, ChannelAccount, CommandTriggers, InboundEvent, MessageRef, PlatformUserId, SafeToken, Sender,
};

/// Normalize a raw Telegram update into the channel-neutral event, or `None` for
/// what the bridge does not carry: update kinds other than a new message (edits,
/// membership, ...) and messages with neither words nor a file in them.
/// Whatever is dropped here stays on the raw stream with full fidelity for
/// later.
pub fn inbound_event(update: &Update, account: &ChannelAccount, triggers: &CommandTriggers) -> Option<InboundEvent> {
    let UpdateKind::Message(msg) = &update.kind else {
        return None;
    };
    // Telegram files the words under `text` for a text message and under
    // `caption` for one that carries media, and teloxide keeps the two apart.
    let text = msg.text().or_else(|| msg.caption());
    // The file is named, never fetched: the downloader redeems the handle out
    // of band (ADR#0044), and the agent waits for it only if it opens it. One
    // that cannot be named is dropped and the words kept.
    let attachments = media_of(msg)
        .and_then(|named| {
            named
                .inspect_err(
                    |e| warn!(error = %e, "A Telegram file could not be named; forwarding the message without it"),
                )
                .ok()
        })
        .into_iter()
        .collect::<Vec<_>>();
    // Words or a file, as sent. Not `InboundEvent::has_content`, which looks
    // at the body left once a trigger is removed: a bare `/new` has none, and
    // still has to reach the pipeline to act on.
    if text.is_none() && attachments.is_empty() {
        return None;
    }
    let from = msg.from.as_ref()?;
    let (body, command) = text
        .map(|text| triggers.parse(text, account.account()))
        .map_or((None, None), |parsed| (parsed.body, parsed.command));

    // Telegram numbers chats, users, and messages, and every value object below
    // takes an integer without a failure case, so nothing an update carries can
    // spoil this event. The account was checked once, at boot.
    Some(InboundEvent {
        thread: None,
        endpoint: account.endpoint_for(&SafeToken::from(msg.chat.id.0)),
        sender: Sender {
            platform_user_id: PlatformUserId::from(from.id.0),
            display_name: from.full_name(),
        },
        text: body,
        command,
        attachments,
        album: msg
            .media_group_id()
            .and_then(|group| AlbumRef::new(group.0.as_str()).ok()),
        message_ref: MessageRef::from(i64::from(msg.id.0)),
        occurred_at: msg.date.timestamp(),
    })
}

/// The bridge's [`DecodeInbound`]: a raw Telegram update in, the event and the
/// chat to answer in out.
pub struct TelegramDecoder<'a> {
    pub account: &'a ChannelAccount,
    pub triggers: &'a CommandTriggers,
}

impl DecodeInbound for TelegramDecoder<'_> {
    type ReplyTo = i64;
    type Error = std::convert::Infallible;

    async fn decode(&self, body: &[u8]) -> Result<Option<(InboundEvent, i64)>, Self::Error> {
        Ok(self.place(body))
    }
}

impl TelegramDecoder<'_> {
    /// Telegram needs no lookup, so placing a message is all of decoding it.
    fn place(&self, body: &[u8]) -> Option<(InboundEvent, i64)> {
        let update = match serde_json::from_slice::<Update>(body) {
            Ok(update) => update,
            Err(e) => {
                warn!(error = %e, body_len = body.len(), "Unparseable Telegram update; dropping");
                return None;
            }
        };
        let event = inbound_event(&update, self.account, self.triggers)?;
        // `inbound_event` carries only new messages, and every message names
        // its chat.
        let chat_id = update.chat()?.id.0;
        Some((event, chat_id))
    }
}
