use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json,
    extract::{RawQuery, State},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use board_domain::{
    board::{BoardEventCase, ChannelPath, ChannelPattern},
    filter::LabelFilter,
    task::TaskEvent,
    thread::{ActorProfile, Labels, Message, ThreadChange, ThreadEvent},
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload, ScannedEvent},
    lookup::Lookups,
    thread_history::ThreadHistory,
};
use connectrpc::{ConnectError, ErrorCode};
use http::{HeaderMap, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use trogonai_proto::board::threads::{
    ConnectorDeliveryActionCase, ConversationActionCase, TaskEventCase, ThreadChangeCase, v1,
};

use super::{
    ReadError, Reads, authenticate_scoped,
    identity::{
        actor_ref, actor_view, author_ref, bound_actor_ref, configured_actor, configured_project_actor,
        refresh_message_authors, repository_actor_ref,
    },
    lists::{bound_author_matches, mention_matches, parse_label_query, visible_history},
    load_block_reader, lookup_error, message_view,
    scope::{Scope, channel_of},
    tasks::assignee_ref,
};

use crate::vercel_reads::constants::{
    EVENTS_INVALID_CURSOR as INVALID_CURSOR, EVENTS_PAGE as PAGE, EVENTS_RECENT_WINDOW as RECENT_WINDOW,
    EVENTS_STREAM_DURATION as STREAM_DURATION,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsQuery {
    channel: Option<String>,
    re: Option<String>,
    by: Option<String>,
    mentions: Option<String>,
    from: Option<String>,
    text: Option<String>,
    after: Option<String>,
    wait: Option<f64>,
    last: Option<usize>,
    all: Option<String>,
}

pub(super) struct EventRequest {
    reads: Arc<Reads>,
    headers: HeaderMap,
    scope: Option<Scope>,
    query: EventsQuery,
    labels: Vec<LabelFilter>,
    native_filter: EventFilter,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EventView {
    cursor: String,
    #[serde(rename = "type")]
    kind: &'static str,
    created_at: String,
    payload: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor: Option<Value>,
}

struct EventPage {
    events: Vec<EventView>,
    position: u64,
}

pub(super) async fn events(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers.clone()).await?;
    let (mut query, labels) = parse_label_query::<EventsQuery>(raw.as_deref())?;
    let seconds = query.wait.unwrap_or_default();
    if !(0.0..=300.0).contains(&seconds)
        || query
            .last
            .is_some_and(|count| !(1..=100).contains(&count) || query.after.is_some() || query.wait.is_some())
        || query
            .text
            .as_ref()
            .is_some_and(|text| text.is_empty() || text.len() > 200)
        || query.re.as_ref().is_some_and(|id| id.is_empty() || id.len() > 128)
        || query
            .from
            .as_ref()
            .is_some_and(|source| source.is_empty() || source.len() > 165)
    {
        return Err(ReadError::INVALID_QUERY);
    }
    let all = match query.all.as_deref() {
        Some("true" | "1") => true,
        None | Some("false" | "0") => false,
        _ => return Err(ReadError::INVALID_QUERY),
    };
    let channel = query
        .channel
        .as_ref()
        .map(|value| ChannelPattern::try_from(value.clone()).map_err(|_| ReadError::INVALID_QUERY))
        .transpose()?;
    query.text = query.text.map(|text| text.to_lowercase());
    let sse = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    let request = EventRequest {
        reads,
        headers,
        scope,
        query,
        labels,
        native_filter: EventFilter {
            channel,
            include_bookkeeping: all,
            ..Default::default()
        },
    };
    let last_event_id = sse
        .then(|| request.headers.get("last-event-id"))
        .flatten()
        .map(|value| value.to_str().map_err(|_| INVALID_CURSOR))
        .transpose()?;
    let head = request.head().await?;
    let after = match last_event_id.or(request.query.after.as_deref()) {
        Some(value) => Box::pin(request.position(&caller, value)).await?.min(head),
        None => head,
    };
    let last = last_event_id.is_none().then_some(request.query.last).flatten();
    let first = if let Some(last) = last {
        Box::pin(request.recent(&caller, head, last)).await?
    } else {
        let wait = if sse {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(seconds)
        };
        Box::pin(request.poll(&caller, after, wait)).await?
    };
    if sse {
        return Ok(request.sse(first));
    }
    Ok(Json(super::wire::encode(super::wire::EventListResponse {
        cursor: request.cursor(first.position),
        events: first.events,
    })?)
    .into_response())
}

impl EventRequest {
    pub(super) fn watcher(reads: Arc<Reads>, raw: &str) -> Result<Self, ReadError> {
        let (mut query, labels) = parse_label_query::<EventsQuery>(Some(raw))?;
        if query
            .text
            .as_ref()
            .is_some_and(|text| text.encode_utf16().count() > 200)
            || query.re.as_ref().is_some_and(|id| id.encode_utf16().count() > 128)
            || query
                .from
                .as_ref()
                .is_some_and(|source| source.encode_utf16().count() > 165)
            || query.mentions.as_deref() == Some("me")
        {
            return Err(ReadError::INVALID_QUERY);
        }
        let channel = query
            .channel
            .clone()
            .map(ChannelPattern::try_from)
            .transpose()
            .map_err(|_| ReadError::INVALID_QUERY)?;
        let include_bookkeeping = query.all.as_deref() == Some("true");
        query.text = query.text.map(|text| text.to_lowercase());
        Ok(Self {
            reads,
            scope: None,
            headers: HeaderMap::new(),
            query,
            labels,
            native_filter: EventFilter {
                channel,
                include_bookkeeping,
                ..Default::default()
            },
        })
    }

    pub(super) async fn matches_watcher(&self, caller: &Caller, record: &ScannedEvent) -> Result<bool, ReadError> {
        let Some(FeedPayload::Thread(event)) = record.visible.as_ref().map(|event| &event.event) else {
            return Ok(false);
        };
        if let Some(pattern) = &self.native_filter.channel {
            let channel = event.channel.parse().map_err(|_| ReadError::UNAVAILABLE)?;
            if !pattern.matches(&channel) {
                return Ok(false);
            }
        }
        if self.query.by.as_deref() == Some("me")
            || (!self.native_filter.include_bookkeeping
                && matches!(
                    record.kind.as_str(),
                    "message.synced" | "message.files_synced" | "task.renewed"
                ))
        {
            return Ok(false);
        }
        Ok(self.view(caller, record.clone(), false, false).await?.is_some())
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            serde_json_macro,
            reason = "Watcher events transform actor fields according to provider-specific identity bindings."
        )
    )]
    pub(super) async fn watcher_event(
        &self,
        caller: &Caller,
        record: ScannedEvent,
    ) -> Result<Option<EventView>, ReadError> {
        let project = record.visible.as_ref().and_then(|visible| {
            let FeedPayload::Thread(event) = &visible.event else {
                return None;
            };
            if event.actor_is_workload != Some(true) {
                return None;
            }
            let (wire, view) = configured_project_actor(&self.reads, &event.actor, event.actor_profile())?;
            Some((event.actor.clone(), wire, view))
        });
        let mut rendered = self.view(caller, record, false, true).await?;
        if let Some(rendered) = &mut rendered
            && let Some((native, wire, mut actor)) = project
        {
            let by: Value = author_ref(&wire, None).into();
            if rendered.payload["by"]["actor"] == native {
                rendered.payload["by"] = by.clone();
            }
            if let Some(message) = &mut rendered.message
                && message["by"]["actor"] == native
            {
                message["by"] = by;
                message["author"] = actor.clone();
            }
            actor["id"] = json!(wire);
            rendered.actor = Some(actor);
        }
        Ok(rendered)
    }

    async fn head(&self) -> Result<u64, ReadError> {
        self.reads
            .gateway
            .store
            .thread_read_head()
            .await
            .map_err(|_| ReadError::UNAVAILABLE)
    }

    fn cursor(&self, position: u64) -> String {
        Store::thread_read_cursor(&self.reads.board, position).0
    }

    async fn position(&self, caller: &Caller, value: &str) -> Result<u64, ReadError> {
        let board = &self.reads.board;
        if !(1..=128).contains(&value.len()) {
            return Err(INVALID_CURSOR);
        }
        if value.starts_with("thr-") || value.starts_with("msg-") {
            let index = Lookups::open(&self.reads.gateway.store)
                .await
                .map_err(|_| ReadError::UNAVAILABLE)?;
            let anchor = index
                .message(board, &caller.access, value)
                .await
                .map_err(lookup_error)?
                .ok_or(INVALID_CURSOR)?;
            if self
                .scope
                .as_ref()
                .is_some_and(|scope| !scope.allows_read(&anchor.channel))
            {
                return Err(INVALID_CURSOR);
            }
            return Store::thread_read_position(board, &anchor.cursor.0).map_err(|_| INVALID_CURSOR);
        }
        Store::thread_read_position(board, value).map_err(|_| INVALID_CURSOR)
    }

    async fn batch(&self, caller: &Caller, after: u64) -> Result<Vec<ScannedEvent>, ReadError> {
        let board = &self.reads.board;
        let cursor = (after > 0).then(|| Store::thread_read_cursor(board, after));
        Box::pin(Feed::new(&self.reads.gateway.store).scan_page(
            board,
            &caller.access,
            cursor.as_ref(),
            &self.native_filter,
            PAGE,
        ))
        .await
        .map_err(|_| ReadError::UNAVAILABLE)
    }

    async fn recent(&self, caller: &Caller, head: u64, last: usize) -> Result<EventPage, ReadError> {
        let mut events = VecDeque::with_capacity(last);
        let mut upper = head;
        let mut width = RECENT_WINDOW;
        while upper > 0 && events.len() < last {
            let lower = upper.saturating_sub(width);
            let older = Box::pin(self.recent_window(caller, lower, upper, last - events.len())).await?;
            for event in older.into_iter().rev() {
                events.push_front(event);
            }
            upper = lower;
            width = width.saturating_mul(2);
        }
        Box::pin(self.with_current_authors(
            caller,
            EventPage {
                events: events.into(),
                position: head,
            },
        ))
        .await
    }

    async fn recent_window(
        &self,
        caller: &Caller,
        mut after: u64,
        through: u64,
        limit: usize,
    ) -> Result<VecDeque<EventView>, ReadError> {
        let mut events = VecDeque::with_capacity(limit);
        while after < through {
            let records = Box::pin(self.batch(caller, after)).await?;
            if records.is_empty() {
                break;
            }
            for record in records {
                after = record.position;
                if after > through {
                    break;
                }
                if let Some(event) = self.view(caller, record, true, false).await? {
                    if events.len() == limit {
                        events.pop_front();
                    }
                    events.push_back(event);
                }
            }
        }
        Ok(events)
    }

    async fn poll(&self, caller: &Caller, after: u64, wait: Duration) -> Result<EventPage, ReadError> {
        let records = Box::pin(self.batch(caller, after)).await?;
        let full = records.len() == PAGE;
        let mut page = EventPage {
            events: Vec::new(),
            position: after,
        };
        for record in records {
            page.position = record.position;
            if let Some(event) = self.view(caller, record, false, false).await? {
                page.events.push(event);
            }
        }
        if full || !page.events.is_empty() || wait.is_zero() {
            return Box::pin(self.with_current_authors(caller, page)).await;
        }
        let board = &self.reads.board;
        let after = (page.position > 0).then(|| Store::thread_read_cursor(board, page.position));
        let feed = Feed::new(&self.reads.gateway.store);
        let mut tail = feed
            .tail(board, &caller.access, after.as_ref(), &self.native_filter)
            .await
            .map_err(|_| ReadError::UNAVAILABLE)?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let reauthenticate = async {
                let (current, _) = authenticate_scoped(&self.reads, self.headers.clone())
                    .await
                    .map_err(|err| {
                        let code = match err.0 {
                            StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
                            StatusCode::NOT_FOUND => ErrorCode::PermissionDenied,
                            _ => ErrorCode::Unavailable,
                        };
                        ConnectError::new(code, err.2)
                    })?;
                Ok(current.access)
            };
            let record = match tokio::time::timeout_at(deadline, tail.scan_next_authorized(reauthenticate)).await {
                Ok(result) => result.map_err(lookup_error)?,
                Err(_) => return Ok(page),
            };
            page.position = record.position;
            if let Some(event) = self.view(caller, record, false, false).await? {
                page.events.push(event);
                let (current, _) = authenticate_scoped(&self.reads, self.headers.clone()).await?;
                return Box::pin(self.with_current_authors(&current, page)).await;
            }
        }
    }

    async fn with_current_authors(&self, caller: &Caller, mut page: EventPage) -> Result<EventPage, ReadError> {
        Box::pin(refresh_message_authors(
            &self.reads,
            caller,
            self.scope.as_ref(),
            page.events.iter_mut().filter_map(|event| event.message.as_mut()),
        ))
        .await?;
        Ok(page)
    }

    fn sse(self, first: EventPage) -> Response {
        let stream = async_stream::stream! {
            yield Ok::<_, axum::Error>(Event::default().comment("connected"));
            let deadline = tokio::time::Instant::now() + STREAM_DURATION;
            let mut page = first;
            let mut sent = None;
            loop {
                for event in &page.events {
                    yield Event::default().id(&event.cursor).event("board").json_data(event);
                }
                let cursor = self.cursor(page.position);
                if Some(page.position) != sent && page.events.last().is_none_or(|event| event.cursor != cursor) {
                    yield Ok(Event::default().id(cursor));
                }
                sent = Some(page.position);
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let Ok((caller, _)) = authenticate_scoped(&self.reads, self.headers.clone()).await else {
                    break;
                };
                let Ok(next) = Box::pin(self.poll(&caller, page.position, remaining)).await else {
                    break;
                };
                page = next;
            }
        };
        Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            serde_json_macro,
            reason = "The compatibility event payload depends on the native event variant."
        )
    )]
    async fn view(
        &self,
        caller: &Caller,
        record: ScannedEvent,
        newest: bool,
        include_sync_targets: bool,
    ) -> Result<Option<EventView>, ReadError> {
        if record.kind == "thread.synced" && !include_sync_targets {
            return Ok(None);
        }
        let Some(event) = record.visible else {
            return Ok(None);
        };
        let cursor = self.cursor(record.position);
        let created_at = record.recorded_at.to_rfc3339();
        match event.event {
            FeedPayload::Thread(event) => {
                if let Some(scope) = &self.scope {
                    let channel = event.channel.parse().map_err(|_| ReadError::UNAVAILABLE)?;
                    if !scope.allows_read(&channel) {
                        return Ok(None);
                    }
                }
                let store = &self.reads.gateway.store;
                let board = &self.reads.board;
                let Some(event_message) = event.message() else {
                    return Ok(None);
                };
                let through = if newest || event_message.is_deleted() {
                    u64::MAX
                } else {
                    record.position
                };
                let Some(history) = visible_history(store, board, caller, &event.thread_id, through).await? else {
                    return Ok(None);
                };
                if let Some(scope) = &self.scope
                    && !scope.allows_read(&channel_of(&history.state)?)
                {
                    return Ok(None);
                }
                let Some((root, message)) = history.state.root().zip(history.state.message(&event_message.id)) else {
                    return Ok(None);
                };
                let matches_after = self.message_matches(caller, &history, root, message);
                let exits_filter = !newest
                    && !matches_after
                    && (matches!(
                        event.change().and_then(|change| change.case()),
                        Some(ThreadChangeCase::Task(_) | ThreadChangeCase::TaskAttached(_))
                    ) || record.kind == "message.edited");
                let historical_reaction = match event
                    .change()
                    .and_then(|change| change.collaboration_action())
                    .and_then(|action| action.action.as_ref())
                {
                    Some(ConversationActionCase::RemoveReaction(reaction))
                        if !newest
                            && matches_after
                            && event
                                .actor_profile()
                                .is_none_or(|profile| profile.workflow_repository_id.is_none()) =>
                    {
                        Some((&reaction.message, &reaction.content))
                    }
                    _ => None,
                };
                let previous_history = if !message.is_deleted()
                    && (record.kind == "labels.changed" || exits_filter || historical_reaction.is_some())
                {
                    visible_history(store, board, caller, &event.thread_id, record.position - 1).await?
                } else {
                    None
                };
                let previous = previous_history.as_ref().and_then(|history| {
                    history
                        .state
                        .root()
                        .zip(history.state.message(&event_message.id))
                        .map(|(root, message)| (history, root, message))
                });
                let matches_before = !newest
                    && previous
                        .is_some_and(|(history, root, message)| self.message_matches(caller, history, root, message));
                if !matches_after && !matches_before {
                    return Ok(None);
                }
                let mut blocks = None;
                load_block_reader(&self.reads, &mut blocks, [message]).await?;
                let rendered = message_view(&self.reads, &history, &event.thread_id, message, blocks.as_ref());
                let actor_profile = historical_reaction
                    .and_then(|(message, emoji)| {
                        previous_history
                            .as_ref()?
                            .reaction_profile(message, emoji, &event.actor)
                    })
                    .or(event.actor_profile());
                let projected = configured_actor(&self.reads, &event.actor, event.actor_is_workload, actor_profile);
                let mut actor = projected
                    .map(|(_, view)| view)
                    .or_else(|| actor_view(&event.actor, event.actor_is_workload, actor_profile));
                if let Some(actor) = actor.as_mut() {
                    if let Some(connector) = event.connector_actor() {
                        super::identity::connector_actor_view(actor, connector, &event.actor);
                    }
                    actor["id"] = json!(bound_actor_ref(
                        &self.reads,
                        &event.actor,
                        event.actor_is_workload,
                        actor_profile
                    ));
                }
                let Some((kind, payload)) = thread_payload(
                    &self.reads,
                    &event,
                    actor_profile,
                    &rendered,
                    &history,
                    newest,
                    previous.and_then(|(_, _, message)| message.labels.as_option()),
                ) else {
                    return Ok(None);
                };
                Ok(Some(EventView {
                    cursor,
                    kind,
                    created_at,
                    payload,
                    message: Some(rendered),
                    actor,
                }))
            }
            FeedPayload::Board(board_event) => {
                let Some(BoardEventCase::ChannelCreated(channel)) = board_event.event.as_ref() else {
                    return Ok(None);
                };
                let Some(path) = channel
                    .path
                    .as_option()
                    .and_then(|path| ChannelPath::try_from(path).ok())
                else {
                    return Ok(None);
                };
                if !self.native_filter.include_bookkeeping
                    || !self.unfiltered()
                    || !self.scope.as_ref().is_none_or(|scope| scope.allows_read(&path))
                {
                    return Ok(None);
                }
                let actor = event
                    .actor
                    .as_deref()
                    .map(|actor| repository_actor_ref(actor, record.workflow_repository_id.as_deref()));
                Ok(Some(EventView {
                    cursor,
                    kind: "channel.created",
                    created_at,
                    payload: json!({ "channel": path, "by": author_ref(actor.as_deref().unwrap_or_default(), None) }),
                    message: None,
                    actor: None,
                }))
            }
            _ => Ok(None),
        }
    }

    fn unfiltered(&self) -> bool {
        self.query.channel.is_none()
            && self.query.re.is_none()
            && self.query.by.is_none()
            && self.query.mentions.is_none()
            && self.query.from.is_none()
            && self.query.text.is_none()
            && self.labels.is_empty()
    }

    fn message_matches(&self, caller: &Caller, history: &ThreadHistory, root: &Message, message: &Message) -> bool {
        let own = caller.actor();
        self.query
            .re
            .as_ref()
            .is_none_or(|id| id == &root.id || id == &message.id)
            && self.query.by.as_deref().is_none_or(|by| {
                bound_author_matches(
                    &self.reads,
                    by,
                    &own,
                    &message.author,
                    history
                        .messages
                        .get(&message.id)
                        .and_then(|meta| meta.author_is_workload),
                    history
                        .messages
                        .get(&message.id)
                        .and_then(|meta| meta.author_profile.as_ref()),
                )
            })
            && self.query.mentions.as_deref().is_none_or(|mention| {
                mention_matches(
                    &self.reads,
                    mention,
                    caller,
                    message,
                    history
                        .messages
                        .get(&message.id)
                        .and_then(|metadata| metadata.author_is_workload),
                )
            })
            && self.query.from.as_deref().is_none_or(|source| source == "board")
            && self.query.text.as_ref().is_none_or(|text| {
                message
                    .content
                    .as_option()
                    .is_some_and(|content| content.markdown.to_lowercase().contains(text))
            })
            && self
                .labels
                .iter()
                .all(|label| label.matches(message) || label.matches(root))
    }
}
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The compatibility event payload depends on the thread change variant."
    )
)]
fn thread_payload(
    reads: &Reads,
    event: &ThreadEvent,
    actor_profile: Option<&ActorProfile>,
    view: &Value,
    history: &ThreadHistory,
    newest: bool,
    previous: Option<&Labels>,
) -> Option<(&'static str, Value)> {
    if let Some(ThreadChangeCase::ConnectorDelivery(delivery)) = event.change().and_then(|change| change.case()) {
        let delivery = delivery.delivery.as_option()?;
        let ConnectorDeliveryActionCase::Thread(thread) = delivery.action()? else {
            return None;
        };
        let kind = match thread.target_kind.as_known().unwrap_or_default() {
            v1::ConnectorTargetKind::Channel => "channel",
            v1::ConnectorTargetKind::Thread => "thread",
            v1::ConnectorTargetKind::Unspecified => "channel",
        };
        let cause = match thread.cause.as_known().unwrap_or_default() {
            v1::ConnectorSyncCause::Config => "config",
            v1::ConnectorSyncCause::Request => "request",
            v1::ConnectorSyncCause::Unspecified => "config",
        };
        return Some((
            "thread.synced",
            json!({"thread":event.thread_id,"target":delivery.target().value,"kind":kind,"cause":cause,"by":author_ref(&event.actor,actor_profile)}),
        ));
    }
    let event_message = event.message()?;
    match event.change().and_then(|change| change.case()) {
        Some(ThreadChangeCase::Task(task)) => {
            return task_payload(reads, event, task.event.as_option()?, history);
        }
        Some(ThreadChangeCase::TaskAttached(_)) => {
            let task = event.task()?;
            return Some((
                "task.created",
                json!({
                    "id": event_message.id, "thread": event.thread_id,
                    "needs": task.needs(),
                    "for": task.assignee().map(|assignee| {
                        assignee_ref(reads, &event.actor, event.actor_is_workload, event.actor_profile(), assignee)
                    }),
                    "by": author_ref(&bound_actor_ref(reads, &event.actor, event.actor_is_workload, actor_profile), actor_profile),
                }),
            ));
        }
        _ => (),
    }
    let id = &event_message.id;
    let thread = &event.thread_id;
    let by = author_ref(
        &bound_actor_ref(reads, &event.actor, event.actor_is_workload, actor_profile),
        actor_profile,
    );
    let from = connector_key_json(event.sync_from());
    let result = match event.change().map_or("", ThreadChange::kind) {
        "message.posted" | "task.created" => (
            "message.posted",
            json!({
                "channel": view["channel"], "text": view["text"], "re": view["re"],
                "replyTo": view["replyTo"], "thread": thread, "labels": view["labels"],
                "noSync": view["noSync"], "by": by, "origin": view["origin"], "from": view["from"],
                "attachments": view["attachments"], "links": view["links"],
            }),
        ),
        "message.edited" => (
            "message.edited",
            json!({ "id": id, "thread": thread, "text": view["text"], "by": by, "from": from }),
        ),
        "message.deleted" => (
            "message.deleted",
            json!({ "id": id, "thread": thread, "by": by, "from": from }),
        ),
        "reaction.added" | "reaction.removed" => {
            let (kind, emoji) = match event
                .change()
                .and_then(|change| change.collaboration_action())
                .and_then(|action| action.action.as_ref())
            {
                Some(ConversationActionCase::AddReaction(reaction)) => ("reaction.added", &reaction.content),
                Some(ConversationActionCase::RemoveReaction(reaction)) => ("reaction.removed", &reaction.content),
                _ => return None,
            };
            let actors = history
                .state
                .conversation()
                .reactions
                .iter()
                .find(|saved| &saved.message_id == id)
                .and_then(|saved| saved.reactions.iter().find(|reaction| &reaction.content == emoji))
                .and_then(|reaction| reaction.actors.as_option());
            if newest {
                if !actors.is_some_and(|actors| actors.values.iter().any(|actor| actor == &event.actor)) {
                    return None;
                }
            } else if let Some(profile) = actor_profile
                && profile.workflow_repository_id.is_some()
            {
                let reference = actor_ref(&event.actor, Some(profile));
                if actors.is_some_and(|actors| {
                    actors.values.iter().any(|actor| {
                        actor != &event.actor
                            && actor_ref(actor, history.reaction_profile(id, emoji, actor)) == reference
                    })
                }) {
                    return None;
                }
            }
            (
                kind,
                json!({ "id": id, "thread": thread, "emoji": emoji, "by": by, "from": from }),
            )
        }
        "labels.changed" if !event_message.is_deleted() => {
            let empty = Labels::default();
            let (set, unset) = label_changes(
                previous,
                event_message.labels.as_option().unwrap_or(&empty),
                view,
                newest,
            );
            (
                "labels.changed",
                json!({ "id": id, "thread": thread, "set": set, "unset": unset, "by": by }),
            )
        }
        "message.linked" if !event_message.is_deleted() => (
            "message.linked",
            json!({ "id": id, "thread": thread, "links": view["links"], "by": by, "from": from }),
        ),
        _ => return None,
    };
    let (kind, mut payload) = result;
    if kind == "message.posted"
        && let Some(schedule) = view.get("schedule")
    {
        payload["schedule"] = schedule.clone();
    }
    Some((kind, payload))
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The compatibility task event carries fields specific to each transition."
    )
)]
fn task_payload(
    reads: &Reads,
    event: &ThreadEvent,
    transition: &TaskEvent,
    history: &ThreadHistory,
) -> Option<(&'static str, Value)> {
    let task = event.task()?;
    let event_message = event.message()?;
    let kind = transition.kind();
    let transition = transition.case()?;
    let mut payload = json!({"id": event_message.id, "thread": event.thread_id});
    if !matches!(transition, TaskEventCase::Ready(_) | TaskEventCase::Expired(_)) {
        payload["by"] = author_ref(
            &bound_actor_ref(reads, &event.actor, event.actor_is_workload, event.actor_profile()),
            event.actor_profile(),
        )
        .into();
    }
    match transition {
        TaskEventCase::Claimed(claimed) => {
            let lease = claimed.lease.as_option()?;
            payload["epoch"] = json!(lease.epoch);
            payload["until"] = task_lease_time(lease.expires_at_ms)?;
        }
        TaskEventCase::Renewed(renewed) => {
            payload["epoch"] = json!(task.attempts());
            payload["until"] = task_lease_time(renewed.expires_at_ms)?;
        }
        TaskEventCase::Released(_) | TaskEventCase::Expired(_) => {
            payload["epoch"] = json!(task.attempts());
        }
        TaskEventCase::Completed(_) => {
            payload["epoch"] = json!(task.attempts());
            payload["result"] = json!(task.result());
        }
        TaskEventCase::Failed(failed) => {
            payload["epoch"] = json!(task.attempts());
            payload["reason"] = json!(failed.reason);
        }
        TaskEventCase::Blocked(blocked) => {
            payload["kind"] = json!(task.block_kind());
            payload["reason"] = json!(blocked.reason);
        }
        TaskEventCase::Canceled(_) => {
            payload["reason"] = json!(task.reason().unwrap_or("canceled"));
        }
        TaskEventCase::Assigned(assigned) => {
            let assignee = &assigned.assignee;
            payload["for"] = json!(assignee.as_deref().map(|assignee| {
                history.task_origin.as_ref().map_or(Cow::Borrowed(assignee), |origin| {
                    assignee_ref(
                        reads,
                        &origin.actor,
                        origin.actor_is_workload,
                        origin.actor_profile.as_ref(),
                        assignee,
                    )
                })
            }));
        }
        TaskEventCase::DependencyChanged(change) if change.position_only == Some(true) => return None,
        TaskEventCase::SessionRecorded(_) => return None,
        TaskEventCase::PermissionRequested(requested) => {
            let permission = requested.permission.as_option()?;
            payload["request_id"] = json!(permission.request_id);
            payload["expires_at_ms"] = json!(permission.expires_at_ms);
            payload["epoch"] = json!(permission.epoch);
            payload["session"] = json!(permission.session);
            payload["tool_call"] = json!(permission.tool_call);
            payload["options"] = json!(permission.options);
        }
        TaskEventCase::PermissionAnswered(answered) => {
            payload["request_id"] = json!(answered.request_id);
            if let Some(permission) = task.permission.as_option()
                && answered.request_id.is_some()
                && permission.request_id == answered.request_id
                && permission.epoch == answered.epoch
                && permission.session == answered.session
                && permission.tool_call == answered.tool_call
            {
                payload["expires_at_ms"] = json!(permission.expires_at_ms);
            }
            payload["epoch"] = json!(answered.epoch);
            payload["session"] = json!(answered.session);
            payload["tool_call"] = json!(answered.tool_call);
            payload["option_id"] = json!(answered.option_id);
            payload["cancelled"] = json!(answered.cancelled);
        }
        TaskEventCase::PermissionCleared(cleared) => {
            payload["request_id"] = json!(cleared.request_id);
        }
        TaskEventCase::LiveRunRecorded(recorded) => {
            let live_run = recorded.live_run.as_option()?;
            payload["checkout"] = json!(live_run.checkout);
            payload["machine"] = json!(live_run.machine);
            payload["agent"] = json!(live_run.agent);
            payload["liveness"] = json!(live_run.liveness);
            payload["terminal"] = json!(live_run.terminal);
            payload["diff"] = json!(live_run.diff);
            payload["result"] = json!(live_run.result);
        }
        TaskEventCase::LiveRunCleared(_) => (),
        TaskEventCase::DependencyChanged(_) => {
            payload["needs"] = json!(task.needs());
            return Some(("task.needs_changed", payload));
        }
        TaskEventCase::NeedsChanged(changed) => {
            payload["needs"] = json!(changed.needs.as_option().map_or(&[][..], |needs| &needs.values));
        }
        TaskEventCase::Ready(_) | TaskEventCase::Unblocked(_) | TaskEventCase::Reopened(_) => (),
    }
    Some((kind, payload))
}

fn connector_key_json(key: Option<&v1::ConnectorKey>) -> Value {
    key.map_or(Value::Null, |key| Value::String(key.value.clone()))
}

fn task_lease_time(millis: u64) -> Option<Value> {
    let time = chrono::DateTime::from_timestamp_millis(i64::try_from(millis).ok()?)?;
    Some(Value::String(time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)))
}

fn label_changes<'a>(
    previous: Option<&'a Labels>,
    current: &'a Labels,
    view: &Value,
    newest: bool,
) -> (BTreeMap<&'a String, &'a String>, Vec<&'a String>) {
    let set = current
        .iter()
        .filter(|(key, value)| {
            previous.and_then(|labels| labels.get(key)) != Some(*value) && (!newest || view["labels"][*key] == **value)
        })
        .collect();
    let unset = previous
        .into_iter()
        .flat_map(|labels| labels.keys())
        .filter(|key| !current.contains_key(key))
        .collect();
    (set, unset)
}
