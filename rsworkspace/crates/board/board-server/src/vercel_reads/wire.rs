use serde::Serialize;
use serde_json::Value;

use super::ReadError;

pub(super) fn encode(payload: impl Serialize) -> Result<Value, ReadError> {
    serde_json::to_value(payload).map_err(|_| ReadError::UNAVAILABLE)
}

#[derive(Serialize)]
pub(super) struct OkResponse {
    pub ok: bool,
}

#[derive(Serialize)]
pub(super) struct MessageResponse<Message> {
    pub message: Message,
}

#[derive(Serialize)]
pub(super) struct GrantResponse<Grant> {
    pub grant: Grant,
}

#[derive(Serialize)]
pub(super) struct GrantsResponse<Grants> {
    pub grants: Grants,
}

#[derive(Serialize)]
pub(super) struct SchemasResponse<Schemas> {
    pub schemas: Schemas,
}

#[derive(Serialize)]
pub(super) struct SchemaResponse<Schema> {
    pub schema: Schema,
}

#[derive(Serialize)]
pub(super) struct RegisteredSchemaResponse<Schema> {
    pub schema: Schema,
    pub created: bool,
}

#[derive(Serialize)]
pub(super) struct SchedulesResponse<Schedules> {
    pub schedules: Schedules,
}

#[derive(Serialize)]
pub(super) struct WatchersResponse<Watchers> {
    pub watchers: Watchers,
}

#[derive(Serialize)]
pub(super) struct MatchesResponse<Matches> {
    pub matches: Matches,
}

#[derive(Serialize)]
pub(super) struct CopiesResponse<Copies> {
    pub copies: Copies,
}

#[derive(Serialize)]
pub(super) struct RevokedResponse {
    pub revoked: bool,
}

#[derive(Serialize)]
pub(super) struct AttachmentResponse<Attachment> {
    pub attachment: Attachment,
}

#[derive(Serialize)]
pub(super) struct ThreadResponse {
    pub message: Value,
    pub replies: Vec<Value>,
    pub cursor: String,
    pub schedules: Vec<Value>,
}

#[derive(Serialize)]
pub(super) struct ScheduleResponse<Schedule> {
    pub schedule: Schedule,
}

#[derive(Serialize)]
pub(super) struct CancelledScheduleResponse {
    pub schedule: Value,
    pub canceled: bool,
}

#[derive(Serialize)]
pub(super) struct TaskResponse<Task> {
    pub task: Task,
}

#[derive(Serialize)]
pub(super) struct TaskListResponse {
    pub tasks: Vec<Value>,
    pub cursor: String,
}

#[derive(Serialize)]
pub(super) struct EventListResponse<Events> {
    pub cursor: String,
    pub events: Events,
}

#[derive(Serialize)]
pub(super) struct ActorListResponse<Actors> {
    pub actors: Actors,
    pub cursor: String,
}

#[derive(Serialize)]
pub(super) struct MessageListResponse {
    pub messages: Vec<Value>,
    pub cursor: String,
}

#[derive(Serialize)]
pub(super) struct ChannelPathView<Path> {
    pub path: Path,
}

#[derive(Serialize)]
pub(super) struct CreatedChannelResponse<Channel> {
    pub channel: Channel,
    pub created: bool,
}

#[derive(Serialize)]
pub(super) struct ChannelListResponse<A, B, C> {
    pub channels: A,
    pub cursor: B,
    pub next: C,
}

#[derive(Serialize)]
pub(super) struct ThreadListResponse<Older> {
    pub threads: Vec<Value>,
    pub cursor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<Older>,
}

#[derive(Serialize)]
pub(super) struct FindMessageResponse<A, B> {
    pub thread: A,
    pub message: B,
}

#[derive(Serialize)]
pub(super) struct Discovery<'a> {
    pub version: &'a str,
    pub url: &'a str,
    pub audience: &'a str,
    pub team_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub sync: [String; 0],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_by_path: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AttachmentTicketResponse<A, B> {
    pub id: String,
    pub url: String,
    pub headers: A,
    pub expires_at: B,
}

#[derive(Serialize)]
pub(super) struct SlackThreadResponse<A, B> {
    pub thread: String,
    pub root: String,
    pub channel: A,
    pub targets: Vec<String>,
    pub external: B,
}

#[derive(Serialize)]
pub(super) struct BatchTasksResponse {
    pub tasks: Vec<Value>,
}

#[derive(Serialize)]
pub(super) struct ClaimResponse {
    pub epoch: u64,
    pub token: String,
    pub until: String,
}

#[derive(Serialize)]
pub(super) struct TaskLeaseResponse {
    pub task: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<ClaimResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}
