use serde::{Deserialize, Serialize};

// ── Primitives ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackFile {
    pub id: Option<String>,
    pub name: Option<String>,
    pub mimetype: Option<String>,
    pub url_private: Option<String>,
    pub url_private_download: Option<String>,
    pub size: Option<u64>,
    /// Decoded text content downloaded by slack-bot for text-like files.
    /// `None` for binary files, files exceeding the size limit, or when
    /// the download failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Base64-encoded bytes for image files (JPEG/PNG/GIF/WebP).
    /// Populated by the bot when the file is within the size limit for Claude vision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64_content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackAttachment {
    pub fallback: Option<String>,
    pub text: Option<String>,
    pub pretext: Option<String>,
    pub author_name: Option<String>,
    pub from_url: Option<String>,
    pub image_url: Option<String>,
    pub thumb_url: Option<String>,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub ts: Option<String>,
    #[serde(default)]
    pub files: Vec<SlackFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SessionType {
    Direct,
    Channel,
    Group,
}

// ── Inbound messages ─────────────────────────────────────────────────────────

/// A user (or app_mention) message flowing from Slack → NATS → agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackInboundMessage {
    pub channel: String,
    pub user: String,
    pub text: String,
    pub ts: String,
    pub event_ts: Option<String>,
    pub thread_ts: Option<String>,
    pub parent_user_id: Option<String>,
    pub session_type: SessionType,
    /// Set to "app_mention" when the message was an @-mention.
    pub source: Option<String>,
    /// Routing key for the agent to select the conversation context.
    ///
    /// Format (mirrors OpenClaw session naming):
    /// - DM:     `"slack:dm:<userId>"`
    /// - Channel:`"slack:channel:<channelId>"`
    /// - Thread: `"slack:channel:<channelId>:thread:<threadTs>"`
    /// - Group:  `"slack:group:<channelId>"` (with optional `:thread:` suffix)
    #[serde(default)]
    pub session_key: Option<String>,
    #[serde(default)]
    pub files: Vec<SlackFile>,
    #[serde(default)]
    pub attachments: Vec<SlackAttachment>,
    /// Resolved display name of the user (populated by slack-bot via users.info).
    /// Absent for old messages or when the lookup fails.
    #[serde(default)]
    pub display_name: Option<String>,
}

/// A message that was edited. Carries both old and new text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackMessageChangedEvent {
    pub channel: String,
    /// Timestamp of the edited message.
    pub ts: String,
    /// Timestamp of the `message_changed` wrapper event.
    pub event_ts: Option<String>,
    pub previous_text: Option<String>,
    pub new_text: Option<String>,
    pub thread_ts: Option<String>,
    pub user: Option<String>,
}

/// A message that was deleted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackMessageDeletedEvent {
    pub channel: String,
    /// Timestamp of the deleted message.
    pub deleted_ts: String,
    /// Timestamp of the `message_deleted` wrapper event.
    pub event_ts: Option<String>,
    pub thread_ts: Option<String>,
}

/// A thread reply that was also broadcast to the channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackThreadBroadcastEvent {
    pub channel: String,
    pub user: String,
    pub text: String,
    pub ts: String,
    pub thread_ts: String,
    pub event_ts: Option<String>,
}

// ── Reactions ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReactionEvent {
    /// Emoji name without colons, e.g. `"thumbsup"`.
    pub reaction: String,
    /// User who reacted.
    pub user: String,
    /// Channel where the reacted-to message lives.
    pub channel: Option<String>,
    /// Timestamp of the reacted-to message.
    pub item_ts: Option<String>,
    /// Author of the reacted-to message.
    pub item_user: Option<String>,
    pub event_ts: String,
    /// `true` = reaction_added, `false` = reaction_removed.
    pub added: bool,
}

// ── Members ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackMemberEvent {
    pub user: String,
    pub channel: String,
    pub channel_type: Option<String>,
    pub team: Option<String>,
    pub inviter: Option<String>,
    /// `true` = joined, `false` = left.
    pub joined: bool,
}

// ── Channels ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ChannelEventKind {
    Created,
    Deleted,
    Renamed,
    Archived,
    Unarchived,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackChannelEvent {
    pub kind: ChannelEventKind,
    pub channel_id: String,
    pub channel_name: Option<String>,
    pub user: Option<String>,
}

// ── Slash commands ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackSlashCommandEvent {
    pub command: String,
    pub text: Option<String>,
    pub user_id: String,
    pub channel_id: String,
    pub team_id: Option<String>,
    pub response_url: String,
    pub trigger_id: Option<String>,
}

// ── Outbound messages ────────────────────────────────────────────────────────

/// A response flowing from agent → NATS → slack-bot → Slack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackOutboundMessage {
    pub channel: String,
    pub text: String,
    pub thread_ts: Option<String>,
    /// Slack Block Kit blocks as raw JSON. When present, `text` is used as
    /// fallback for notifications only.
    pub blocks: Option<serde_json::Value>,
    /// URL of a file/image to upload alongside the message.
    pub media_url: Option<String>,
    /// Custom display name for this message (requires `chat:write.customize`).
    pub username: Option<String>,
    /// Custom icon URL (requires `chat:write.customize`).
    pub icon_url: Option<String>,
    /// Custom icon emoji (requires `chat:write.customize`). E.g. ":robot_face:".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
}

// ── Streaming outbound ───────────────────────────────────────────────────────

/// Request to start a new streaming message. The bot posts an initial message
/// to Slack and returns the message `ts` via NATS reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackStreamStartRequest {
    pub channel: String,
    pub thread_ts: Option<String>,
    /// Initial placeholder text shown before content streams in.
    pub initial_text: Option<String>,
}

/// NATS reply to `SlackStreamStartRequest` — carries the Slack message `ts`
/// needed for subsequent append/stop calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackStreamStartResponse {
    pub channel: String,
    pub ts: String,
}

/// Appends (replaces) the full accumulated text of an in-flight stream.
/// The bot calls `chat.update` with this text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackStreamAppendMessage {
    pub channel: String,
    /// The `ts` returned by `SlackStreamStartResponse`.
    pub ts: String,
    /// Full accumulated text to display (not a diff).
    pub text: String,
}

/// Finalises a streaming message. The bot calls `chat.update` one last time
/// with `final_text`, optionally attaching Block Kit blocks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackStreamStopMessage {
    pub channel: String,
    pub ts: String,
    pub final_text: String,
    pub blocks: Option<serde_json::Value>,
}

// ── Block actions ─────────────────────────────────────────────────────────────

/// A Block Kit interactive element was triggered (button click, select, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackBlockActionEvent {
    /// ID of the triggered action element.
    pub action_id: String,
    pub block_id: Option<String>,
    pub user_id: String,
    pub channel_id: Option<String>,
    /// Timestamp of the message that contains the block (for subsequent updates).
    pub message_ts: Option<String>,
    /// Static value set on the action element (e.g. button value).
    pub value: Option<String>,
    /// Trigger ID — pass to `views.open` if a modal response is needed.
    pub trigger_id: Option<String>,
}

// ── Reaction actions ─────────────────────────────────────────────────────────

/// Instructs the bot to add or remove a reaction on a Slack message.
///
/// Used for ack reactions: the agent adds an emoji while processing
/// and removes it once the response is delivered.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReactionAction {
    pub channel: String,
    /// Timestamp of the message to react to.
    pub ts: String,
    /// Emoji shortcode without colons, e.g. `"eyes"`.
    pub reaction: String,
    /// `true` = add the reaction, `false` = remove it.
    pub add: bool,
}

// ── App Home ──────────────────────────────────────────────────────────────────

/// Emitted when a user opens the App Home tab in Slack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackAppHomeOpenedEvent {
    pub user: String,
    /// "home" or "messages"
    pub tab: String,
    /// The view currently displayed in the App Home, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_id: Option<String>,
}

// ── View submissions ──────────────────────────────────────────────────────────

/// A modal view was submitted by a user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackViewSubmissionEvent {
    pub user_id: String,
    /// Trigger ID — may be used to open a follow-up modal.
    pub trigger_id: String,
    pub view_id: String,
    /// Callback ID set when the view was opened (identifies which modal this is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_id: Option<String>,
    /// Block Kit state values: `{ "block_id": { "action_id": { ... } } }`.
    pub values: serde_json::Value,
}

// ── View closed ───────────────────────────────────────────────────────────────

/// A modal view was dismissed (X or Cancel) without submitting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackViewClosedEvent {
    pub user_id: String,
    pub trigger_id: String,
    pub view_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_id: Option<String>,
    /// Block Kit state values at the time of closing.
    pub values: serde_json::Value,
}

// ── Pins ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PinEventKind {
    Added,
    Removed,
}

/// A message was pinned or unpinned in a channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackPinEvent {
    pub kind: PinEventKind,
    pub channel: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    pub event_ts: String,
}

// ── View outbound ─────────────────────────────────────────────────────────────

/// Instructs the bot to open a modal via `views.open`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackViewOpenRequest {
    /// Trigger ID from the block action or slash command that initiated this flow.
    pub trigger_id: String,
    /// Full Block Kit view payload as JSON (see Slack `views.open` docs).
    pub view: serde_json::Value,
}

/// Instructs the bot to publish (update) the App Home view via `views.publish`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackViewPublishRequest {
    /// The Slack user whose App Home should be updated.
    pub user_id: String,
    /// Full Block Kit view payload as JSON (see Slack `views.publish` docs).
    pub view: serde_json::Value,
}

// ── Typing status ─────────────────────────────────────────────────────────────

/// Instructs the bot to set (or clear) the "is thinking…" status on an
/// assistant thread via `assistant.threads.setStatus`.
/// Requires `assistant:write` scope and "Agents and AI Apps" enabled in the app.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackSetStatusRequest {
    pub channel_id: String,
    pub thread_ts: String,
    /// Status text. `None` clears the status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Instructs the bot to delete a Slack message (`chat.delete`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackDeleteMessage {
    pub channel: String,
    /// Timestamp of the message to delete.
    pub ts: String,
}

/// Instructs the bot to update an existing Slack message (`chat.update`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackUpdateMessage {
    pub channel: String,
    /// Timestamp of the message to update.
    pub ts: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<serde_json::Value>,
}

/// Request to fetch messages from a Slack channel (`conversations.history`).
/// Uses Core NATS request/reply — send to `SLACK_OUTBOUND_READ_MESSAGES`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReadMessagesRequest {
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
}

/// A single message entry from `conversations.history`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReadMessage {
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

/// NATS reply payload for `SlackReadMessagesRequest`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReadMessagesResponse {
    pub ok: bool,
    #[serde(default)]
    pub messages: Vec<SlackReadMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Instructs the bot to upload text content as a file to Slack.
/// Uses `files.getUploadURLExternal` + upload + `files.completeUploadExternal`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackUploadRequest {
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    /// File name including extension, e.g. "report.md" or "code.rs".
    pub filename: String,
    /// Text content to upload.
    pub content: String,
    /// Optional display title shown in Slack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

// ── New feature types ────────────────────────────────────────────────────────

/// Request to fetch thread replies via `conversations.replies`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReadRepliesRequest {
    pub channel: String,
    /// The `thread_ts` of the parent message.
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
}

/// Response from `conversations.replies`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackReadRepliesResponse {
    pub ok: bool,
    #[serde(default)]
    pub messages: Vec<SlackReadMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A single prompt suggestion for `assistant.threads.setSuggestedPrompts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackSuggestedPrompt {
    pub title: String,
    pub message: String,
}

/// Request to set suggested prompts on an assistant thread.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackSetSuggestedPromptsRequest {
    pub channel_id: String,
    pub thread_ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub prompts: Vec<SlackSuggestedPrompt>,
}

/// Request to send a proactive message (without an inbound trigger).
/// Provide either `channel` (channel/DM ID) OR `user_id` (bot will open a DM).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackProactiveMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// Custom icon emoji (requires `chat:write.customize`). E.g. ":robot_face:".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_emoji: Option<String>,
}

/// Request to post an ephemeral message (visible only to `user`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackEphemeralMessage {
    pub channel: String,
    pub user: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<String>,
}

/// Request to delete an uploaded file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackDeleteFile {
    pub file_id: String,
}

// ── Link sharing ─────────────────────────────────────────────────────────────

/// A `link_shared` event — one or more URLs were posted in a message.
/// The agent can respond with a `SlackUnfurlRequest` to attach rich previews.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackLinkSharedEvent {
    pub channel: String,
    /// Timestamp of the message that contained the links.
    pub message_ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_ts: Option<String>,
    /// The list of URLs found in the message.
    pub links: Vec<String>,
}

/// Instructs the bot to call `chat.unfurl` with the provided payloads.
///
/// `unfurls` maps each URL (from the original `link_shared` event) to its
/// preview payload.  Any URL not present in the map is left unattached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackUnfurlRequest {
    pub channel: String,
    /// Timestamp of the message that contained the links.
    pub ts: String,
    /// URL → unfurl payload mapping sent verbatim to `chat.unfurl`.
    pub unfurls: std::collections::HashMap<String, SlackUnfurlPayload>,
}

/// Rich preview content for a single URL passed to `chat.unfurl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackUnfurlPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

// ── Single user lookup ────────────────────────────────────────────────────────

/// Request to fetch a single user's profile via `users.info`.
/// Core NATS request/reply — send to `SLACK_OUTBOUND_GET_USER`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackGetUserRequest {
    pub user_id: String,
}

/// Response from `users.info`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackGetUserResponse {
    pub ok: bool,
    /// The resolved user profile.  `None` when `ok` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<SlackListUsersUser>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ── Emoji list ────────────────────────────────────────────────────────────────

/// Request to fetch the workspace custom emoji map via `emoji.list`.
/// Core NATS request/reply — send to `SLACK_OUTBOUND_GET_EMOJI`.
/// No request fields are required; the bot returns all custom emoji.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SlackGetEmojiRequest {}

/// Response from `emoji.list`.
/// `emoji` maps shortcode names to their image URL (or an `alias:name` value).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackGetEmojiResponse {
    pub ok: bool,
    #[serde(default)]
    pub emoji: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ── Slash command response_url ────────────────────────────────────────────────

/// Instructs the bot to POST a delayed response to a Slack `response_url` webhook.
///
/// Slash command response_url webhooks accept up to 5 messages within 30 minutes.
/// `ephemeral` controls the `response_type` field:
/// - `true`  → `"ephemeral"` (only visible to the invoking user)
/// - `false` → `"in_channel"` (visible to everyone in the channel)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackResponseUrlMessage {
    /// The Slack-provided `response_url` from the original slash command event.
    pub response_url: String,
    pub text: String,
    #[serde(default)]
    pub ephemeral: bool,
    /// Optional Block Kit blocks JSON string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<String>,
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;

// ── users.list and conversations.list types ───────────────────────────────────

/// Request to list workspace users.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackListUsersRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// A single user in the workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackListUsersUser {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub is_bot: bool,
    pub deleted: bool,
}

/// Response from users.list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackListUsersResponse {
    pub ok: bool,
    #[serde(default)]
    pub members: Vec<SlackListUsersUser>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request to list channels/conversations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackListConversationsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types: Option<String>,
}

/// A single conversation/channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackListConversationsChannel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub is_channel: bool,
    pub is_private: bool,
    pub is_archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_members: Option<u32>,
}

/// Response from conversations.list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlackListConversationsResponse {
    pub ok: bool,
    #[serde(default)]
    pub channels: Vec<SlackListConversationsChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[cfg(test)]
mod list_tests;
