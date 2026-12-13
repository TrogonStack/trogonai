use super::constants::LISTS_INVALID_CHANNEL_CREATION as INVALID;
use super::{
    ReadError, Reads, authenticate_scoped, author_parts,
    identity::{actor_ref, bound_actor_ref, refresh_message_authors},
    load_block_reader, lookup_error, message_view,
    scope::channel_of,
    writes,
};
use axum::{
    Json,
    extract::{
        Query, RawQuery, State,
        rejection::{JsonRejection, QueryRejection},
    },
};
use board_domain::{
    board::{ChannelPath, Permission},
    filter::LabelFilter,
    thread::{ActorProfile, Message},
};
use board_runtime::{
    Store, access::Caller, board_schemas::BlockReader, lookup::Lookups, thread_history::ThreadHistory,
};
use connectrpc::ErrorCode;
use http::{HeaderMap, StatusCode, Uri};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateChannelBody {
    path: String,
}

pub(super) async fn create_channel(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<CreateChannelBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Json(body) = body.map_err(|_| INVALID)?;
    if !writes::validates_channel(&body.path) {
        return Err(INVALID);
    }
    let channel = body.path.parse().map_err(|_| INVALID)?;
    let scoped = scope.as_ref().map(|scope| scope.for_channel(&caller, &channel));
    let caller = scoped.as_ref().unwrap_or(&caller);
    let created = reads
        .gateway
        .store
        .create_vercel_channel(&reads.board, caller, channel)
        .await
        .map_err(|error| match crate::rpc::service_error(error).code {
            ErrorCode::PermissionDenied => ReadError(
                StatusCode::FORBIDDEN,
                "forbidden",
                "creating a channel requires read and post",
            ),
            ErrorCode::NotFound => ReadError(StatusCode::NOT_FOUND, "board_not_found", "board not found"),
            _ => ReadError::UNAVAILABLE,
        })?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((
        status,
        Json(super::wire::encode(super::wire::CreatedChannelResponse {
            channel: super::wire::ChannelPathView { path: body.path },
            created,
        })?),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelsQuery {
    prefix: Option<String>,
    after: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn channels(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    query: Result<Query<ChannelsQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let limit = query.limit.unwrap_or(100);
    if !(1..=500).contains(&limit)
        || invalid_length(query.prefix.as_deref(), 501)
        || invalid_length(query.after.as_deref(), 1024)
    {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let board = &reads.board;
    let (state, cursor) =
        tokio::try_join!(store.board_state(board), store.thread_read_head()).map_err(|_| ReadError::UNAVAILABLE)?;
    let selected: Vec<_> = state
        .channels()
        .iter()
        .filter(|path| {
            query
                .prefix
                .as_ref()
                .is_none_or(|prefix| path.as_str().starts_with(prefix))
                && query.after.as_ref().is_none_or(|after| path.as_str() > after.as_str())
                && scope.as_ref().is_none_or(|scope| scope.allows_read(path))
                && state
                    .resolve(&caller.access, path)
                    .permissions
                    .contains(&Permission::Read)
        })
        .take(limit + 1)
        .collect();
    let next = (selected.len() > limit).then(|| selected[limit - 1].as_str());
    let channels: Vec<_> = selected
        .iter()
        .take(limit)
        .map(|path| super::wire::ChannelPathView { path })
        .collect();
    Ok(Json(super::wire::encode(super::wire::ChannelListResponse {
        channels,
        cursor: Store::thread_read_cursor(board, cursor).0,
        next,
    })?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThreadsQuery {
    channel: Option<String>,
    after: Option<String>,
    before: Option<String>,
    re: Option<String>,
    by: Option<String>,
    mentions: Option<String>,
    text: Option<String>,
    from: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn threads(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let (mut query, labels) = parse_label_query::<ThreadsQuery>(raw.as_deref())?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=500).contains(&limit)
        || (query.before.is_some() && query.after.is_some())
        || invalid_length(query.before.as_deref(), 1024)
        || invalid_length(query.after.as_deref(), 128)
        || invalid_length(query.re.as_deref(), 128)
        || invalid_length(query.text.as_deref(), 200)
        || invalid_length(query.from.as_deref(), 165)
    {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let board = &reads.board;
    let channel = query.channel.as_deref().map(channel_selector).transpose()?;
    let after = match query.after.as_deref() {
        Some(value) if value.starts_with("thr-") || value.starts_with("msg-") => {
            let anchor = Lookups::open(store)
                .await
                .map_err(|_| ReadError::UNAVAILABLE)?
                .message(board, &caller.access, value)
                .await
                .map_err(lookup_error)?
                .ok_or(ReadError::INVALID_QUERY)?;
            if scope.as_ref().is_some_and(|scope| !scope.allows_read(&anchor.channel)) {
                return Err(ReadError::INVALID_QUERY);
            }
            Some(Store::thread_read_position(board, &anchor.cursor.0).map_err(|_| ReadError::INVALID_QUERY)?)
        }
        Some(value) => Some(Store::thread_read_position(board, value).map_err(|_| ReadError::INVALID_QUERY)?),
        None => None,
    };
    let before = query
        .before
        .as_deref()
        .map(|value| Store::thread_read_position(board, value).map_err(|_| ReadError::INVALID_QUERY))
        .transpose()?;
    let (state, head) =
        tokio::try_join!(store.board_state(board), store.thread_read_head()).map_err(|_| ReadError::UNAVAILABLE)?;
    if before.or(after).is_some_and(|position| position > head) {
        return Err(ReadError::INVALID_QUERY);
    }
    query.text = query.text.map(|text| text.to_lowercase());
    let mut selected = Vec::new();
    let mut blocks = None;
    if query.from.as_deref().is_none_or(|source| source == "board") {
        let channels: Vec<_> = state
            .channels()
            .iter()
            .filter(|path| {
                channel.as_ref().is_none_or(|(selected, subtree)| {
                    *path == selected
                        || (*subtree
                            && path
                                .as_str()
                                .strip_prefix(selected.as_str())
                                .is_some_and(|tail| tail.starts_with('/')))
                }) && scope.as_ref().is_none_or(|scope| scope.allows_read(path))
                    && state
                        .resolve(&caller.access, path)
                        .permissions
                        .contains(&Permission::Read)
            })
            .collect();
        for thread in Box::pin(visible_candidates(store, board, &channels)).await? {
            let Some(history) = visible_history(store, board, &caller, &thread, head).await? else {
                continue;
            };
            if let Some(scope) = &scope
                && !scope.allows_read(&channel_of(&history.state)?)
            {
                continue;
            }
            if !history
                .state
                .messages()
                .any(|message| query.matches(&reads, &caller, &history, message, &labels))
            {
                continue;
            }
            load_block_reader(&reads, &mut blocks, history.state.messages()).await?;
            if let Some((position, view)) = summary(&reads, &history, &thread, blocks.as_ref())
                && after.is_none_or(|after| position > after)
                && before.is_none_or(|before| position < before)
            {
                selected.push((position, view));
            }
        }
    }
    selected.sort_by_key(|(position, _)| *position);
    let omitted = selected.len().saturating_sub(limit);
    let older = if after.is_some() {
        selected.truncate(limit);
        None
    } else {
        selected.drain(..omitted);
        Some((omitted > 0).then(|| Store::thread_read_cursor(board, selected[0].0).0))
    };
    let cursor = if after.is_some() && omitted > 0 {
        selected[limit - 1].0
    } else {
        head
    };
    Box::pin(refresh_message_authors(
        &reads,
        &caller,
        scope.as_ref(),
        selected.iter_mut().flat_map(|(_, view)| summary_messages(view)),
    ))
    .await?;
    Ok(Json(super::wire::encode(super::wire::ThreadListResponse {
        threads: selected.into_iter().map(|(_, value)| value).collect::<Vec<_>>(),
        cursor: Store::thread_read_cursor(board, cursor).0,
        older,
    })?))
}

impl ThreadsQuery {
    fn matches(
        &self,
        reads: &Reads,
        caller: &Caller,
        history: &ThreadHistory,
        message: &Message,
        labels: &[LabelFilter],
    ) -> bool {
        let Some(root) = history.state.root() else {
            return false;
        };
        let metadata = history.messages.get(&message.id);
        let details = metadata.and_then(|metadata| metadata.author_profile.as_ref());
        let workload = metadata.and_then(|metadata| metadata.author_is_workload);
        let task_state = super::task_state::state(history);
        self.re
            .as_ref()
            .is_none_or(|target| target == &root.id || target == &message.id)
            && self.by.as_deref().is_none_or(|author| {
                bound_author_matches(reads, author, &caller.actor(), &message.author, workload, details)
            })
            && self
                .mentions
                .as_deref()
                .is_none_or(|mention| mention_matches(reads, mention, caller, message, workload))
            && self.text.as_ref().is_none_or(|text| {
                message
                    .content
                    .as_option()
                    .is_some_and(|content| content.markdown.to_lowercase().contains(text))
            })
            && labels
                .iter()
                .all(|label| label.matches_in_thread(root, message, task_state))
    }
}

pub(super) fn bound_author_matches(
    reads: &Reads,
    wanted: &str,
    own_actor: &str,
    actual: &str,
    workload: Option<bool>,
    details: Option<&ActorProfile>,
) -> bool {
    author_matches(wanted, own_actor, actual, details)
        || (wanted != "me"
            && author_matches(
                wanted,
                own_actor,
                &bound_actor_ref(reads, actual, workload, details),
                details,
            ))
}

pub(super) fn author_matches(wanted: &str, own_actor: &str, actual: &str, details: Option<&ActorProfile>) -> bool {
    if wanted == "me" {
        return actual == own_actor;
    }
    let handle = wanted.trim_start_matches('@');
    let (principal, _) = author_parts(actual);
    let reference = actor_ref(actual, details);
    let (wire_principal, _) = author_parts(&reference);
    actual.eq_ignore_ascii_case(handle)
        || principal.eq_ignore_ascii_case(handle)
        || reference.eq_ignore_ascii_case(handle)
        || wire_principal.eq_ignore_ascii_case(handle)
}

pub(super) fn mention_matches(
    reads: &Reads,
    wanted: &str,
    caller: &Caller,
    message: &Message,
    workload: Option<bool>,
) -> bool {
    message.content.as_option().is_some_and(|content| {
        super::mentions::matches(reads, &content.markdown, wanted, caller)
            || super::mentions::matches(
                reads,
                &super::mentions::imported_text(reads, message, workload),
                wanted,
                caller,
            )
    })
}

pub(super) fn parse_label_query<T: DeserializeOwned>(raw: Option<&str>) -> Result<(T, Vec<LabelFilter>), ReadError> {
    let mut labels = Vec::new();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if key == "label" {
            labels.push(value.parse().map_err(|_| ReadError::INVALID_QUERY)?);
        } else {
            query.append_pair(&key, &value);
        }
    }
    let uri = Uri::builder()
        .path_and_query(format!("/?{}", query.finish()))
        .build()
        .map_err(|_| ReadError::INVALID_QUERY)?;
    let Query(query) = Query::try_from_uri(&uri).map_err(|_| ReadError::INVALID_QUERY)?;
    Ok((query, labels))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelMessagesQuery {
    channel: ChannelPath,
    after: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn channel_messages(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    query: Result<Query<ChannelMessagesQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=500).contains(&limit) || invalid_length(query.after.as_deref(), 128) {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let board = &reads.board;
    let (state, head) =
        tokio::try_join!(store.board_state(board), store.thread_read_head()).map_err(|_| ReadError::UNAVAILABLE)?;
    let after = query
        .after
        .as_deref()
        .map(|value| Store::thread_read_position(board, value).map_err(|_| ReadError::INVALID_QUERY))
        .transpose()?;
    if after.is_some_and(|position| position > head) {
        return Err(ReadError::INVALID_QUERY);
    }
    let mut messages = Vec::new();
    let mut blocks = None;
    if state.channels().contains(&query.channel)
        && scope.as_ref().is_none_or(|scope| scope.allows_read(&query.channel))
        && state
            .resolve(&caller.access, &query.channel)
            .permissions
            .contains(&Permission::Read)
    {
        for thread in Box::pin(visible_candidates(store, board, &[&query.channel])).await? {
            let Some(history) = visible_history(store, board, &caller, &thread, head).await? else {
                continue;
            };
            if scope.is_some() && channel_of(&history.state)? != query.channel {
                continue;
            }
            for id in &history.state.message_order {
                let position = history.messages[id].created_position;
                if after.is_none_or(|after| position > after) {
                    let Some(message) = history.state.message(id) else {
                        continue;
                    };
                    load_block_reader(&reads, &mut blocks, [message]).await?;
                    messages.push((
                        position,
                        message_view(&reads, &history, &thread, message, blocks.as_ref()),
                    ));
                }
            }
        }
    }
    messages.sort_by_key(|(position, _)| *position);
    let cursor = if after.is_some() && messages.len() >= limit {
        messages.truncate(limit);
        messages[limit - 1].0
    } else {
        messages.drain(..messages.len().saturating_sub(limit));
        head
    };
    Box::pin(refresh_message_authors(
        &reads,
        &caller,
        scope.as_ref(),
        messages.iter_mut().map(|(_, message)| message),
    ))
    .await?;
    Ok(Json(super::wire::encode(super::wire::MessageListResponse {
        messages: messages.into_iter().map(|(_, message)| message).collect::<Vec<_>>(),
        cursor: Store::thread_read_cursor(board, cursor).0,
    })?))
}

pub(super) async fn visible_candidates(
    store: &Store,
    board: &str,
    channels: &[&ChannelPath],
) -> Result<std::collections::BTreeSet<String>, ReadError> {
    Lookups::open(store)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?
        .thread_candidates(board, channels)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)
}

pub(super) async fn visible_history(
    store: &Store,
    board: &str,
    caller: &Caller,
    thread: &str,
    head: u64,
) -> Result<Option<ThreadHistory>, ReadError> {
    match store.read_thread_history_through(board, caller, thread, head).await {
        Ok(history) => Ok(Some(history)),
        Err(error) => match lookup_error(error) {
            ReadError(StatusCode::NOT_FOUND, _, _) => Ok(None),
            other => Err(other),
        },
    }
}

pub(super) fn channel_selector(value: &str) -> Result<(ChannelPath, bool), ReadError> {
    let (path, subtree) = value.strip_suffix('/').map_or((value, false), |root| (root, true));
    Ok((path.parse().map_err(|_| ReadError::INVALID_QUERY)?, subtree))
}

fn invalid_length(value: Option<&str>, max: usize) -> bool {
    value.is_some_and(|value| value.is_empty() || value.len() > max)
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Thread summaries combine optional last replies and variant-specific message views."
    )
)]
pub(super) fn summary(
    reads: &Reads,
    history: &ThreadHistory,
    thread: &str,
    blocks: Option<&BlockReader>,
) -> Option<(u64, Value)> {
    let root = history.state.message(thread)?;
    let mut live = history
        .state
        .message_order
        .iter()
        .skip(1)
        .filter_map(|id| history.state.message(id))
        .filter(|message| !message.is_deleted());
    let replies = live.clone().count();
    let last = live.next_back();
    let position = history.messages[&last.unwrap_or(root).id].created_position;
    Some((
        position,
        json!({
            "message": message_view(reads, history, thread, root, blocks),
            "replies": replies,
            "last": last.map(|message| message_view(reads, history, thread, message, blocks)),
        }),
    ))
}

pub(super) fn summary_messages(summary: &mut Value) -> impl Iterator<Item = &mut Value> {
    summary
        .as_object_mut()
        .into_iter()
        .flat_map(serde_json::Map::iter_mut)
        .filter_map(|(key, value)| matches!(key.as_str(), "message" | "last").then_some(value))
}
