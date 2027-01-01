mod tail;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
};
use board_domain::{
    board::{ChannelPath, ConnectorSyncGrant, Permission, Principal, project_workload_id},
    thread::ThreadEvent,
    watcher::Owner,
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload},
    pull_watchers::{
        ClaimCheck, MatchSource, PullWatcherError, Registration, SyncRegistration, VercelWakeTarget, WatchSnapshot,
    },
};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;
use trogonai_board_threads_proto::threads::{ConnectorDeliveryActionCase, ConversationActionCase, ThreadChangeCase};

use super::{
    ReadError, Reads, VercelWakeDelivery, authenticate_scoped,
    events::{EventRequest, EventView},
    identity::{caller_project, refresh_message_authors},
};

use crate::vercel_reads::constants::{
    WATCHERS_BAD_WATCHER as BAD_WATCHER, WATCHERS_FORBIDDEN as FORBIDDEN, WATCHERS_INVALID as INVALID,
    WATCHERS_NOT_A_PROJECT as NOT_A_PROJECT, WATCHERS_SCAN_PAGE as SCAN_PAGE, WATCHERS_SYNC_WATCHER as SYNC_WATCHER,
    WATCHERS_UNAVAILABLE as UNAVAILABLE,
};

#[derive(Deserialize)]
pub(super) struct RegisterBody {
    watch: BTreeMap<String, WatcherSpec>,
    path: Option<String>,
    url: Option<String>,
    branch: Option<String>,
    sync: Option<Vec<SyncRegistration>>,
}

#[derive(Deserialize)]
struct WatcherSpec {
    tail: String,
}

#[derive(Deserialize)]
pub(super) struct MatchQuery {
    limit: Option<usize>,
    wait: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct AckBody {
    lease: String,
    error: Option<String>,
    skip: Option<bool>,
}

async fn own(reads: &Reads, headers: HeaderMap) -> Result<Caller, ReadError> {
    let (caller, scope) = authenticate_scoped(reads, headers).await?;
    if scope.is_some() || caller.access.delegated_cap.is_some() {
        return Err(FORBIDDEN);
    }
    Ok(caller)
}

pub(super) fn registration_owner(reads: &Reads, registration: &Registration) -> String {
    if let Some(id) = registration.workflow_repository_id() {
        return format!("github:repo:{id}");
    }
    if let Principal::Workload(workload) = registration.owner()
        && let Some(project) = reads.project_for_workload(workload.as_str())
        && let Some(id) = project_workload_id(&project.project_id, &project.environment)
    {
        return id;
    }
    registration.owner_id()
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Watcher registrations use caller-provided watch names and optional deployment selectors."
    )
)]
fn registration_view(reads: &Reads, registration: &Registration) -> Value {
    let watch: BTreeMap<_, _> = registration
        .watch
        .iter()
        .map(|(id, tail)| (id, json!({ "tail": tail })))
        .collect();
    let mut view = json!({
        "owner": registration_owner(reads, registration),
        "watch": watch,
        "sync": registration.sync(),
        "url": null,
        "hash": registration.hash,
    });
    if let Some(wake) = registration.wake() {
        view["path"] = json!(wake.path);
        if let Some(branch) = &wake.branch {
            view["branch"] = json!(branch);
        }
    }
    view
}

pub(super) async fn list(State(reads): State<Arc<Reads>>, headers: HeaderMap) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let store = &reads.gateway.store;
    let state = store.board_state(&reads.board).await.map_err(queue_error)?;
    let access = state.access_summary(&caller.access);
    if state.name().is_none() || access.values().all(|permissions| permissions.is_empty()) {
        return Err(FORBIDDEN);
    }
    let queue = store.pull_watchers().await.map_err(queue_error)?;
    let all = scope.is_none()
        && access
            .get("*")
            .is_some_and(|rights| rights.contains(&Permission::Manage))
        && access.values().all(|rights| rights.contains(&Permission::Manage));
    let registrations = if all {
        let mut registrations = queue.list(&reads.board).await.map_err(queue_error)?;
        registrations.sort_by_cached_key(|registration| registration_owner(&reads, registration));
        registrations
    } else {
        queue
            .snapshot(&reads.board, &caller.access.principal)
            .await
            .map_err(queue_error)?
            .registration()
            .cloned()
            .into_iter()
            .collect()
    };
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::WatchersResponse {
            watchers: registrations
                .iter()
                .map(|registration| registration_view(&reads, registration))
                .collect::<Vec<_>>(),
        },
    )?))
}

pub(super) async fn register(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<RegisterBody>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = own(&reads, headers).await?;
    let Json(body) = body.map_err(|_| INVALID)?;
    let wake = match (body.path.as_deref(), body.url.as_deref(), body.branch.as_deref()) {
        (None, None, None) => None,
        (Some(path), None, branch)
            if path.starts_with('/')
                && !path.contains(['?', '#'])
                && path.encode_utf16().count() <= 300
                && branch.is_none_or(|name| (1..=255).contains(&name.encode_utf16().count())) =>
        {
            let Some(delivery) = reads.wake_delivery.as_deref() else {
                return Err(ReadError(
                    StatusCode::NOT_IMPLEMENTED,
                    "no_wake_by_path",
                    "this board does not wake deployments",
                ));
            };
            if path.starts_with("//") || path.chars().any(char::is_control) || path.contains('\\') {
                return Err(ReadError(
                    StatusCode::BAD_REQUEST,
                    "invalid_path",
                    "a wake path must stay on the deployment",
                ));
            }
            let project = caller_project(&reads, &caller).ok_or(NOT_A_PROJECT)?;
            let team_id = reads.team.as_deref().ok_or(NOT_A_PROJECT)?;
            if !reads
                .gateway
                .auth
                .is_vercel_project_member(&caller, team_id, &project.environment)
                .await
                .map_err(queue_error)?
            {
                return Err(NOT_A_PROJECT);
            }
            if branch.is_some() && project.environment != "preview" {
                return Err(ReadError(
                    StatusCode::BAD_REQUEST,
                    "invalid_branch",
                    "a wake branch requires a preview deployment",
                ));
            }
            let target = VercelWakeTarget {
                team_id: team_id.into(),
                project_id: project.project_id.clone(),
                environment: project.environment.clone(),
                path: if path == "/" {
                    path.into()
                } else {
                    path.trim_end_matches('/').into()
                },
                branch: branch.map(str::to_owned),
            };
            if !delivery.supports(&target) {
                return Err(ReadError(
                    StatusCode::NOT_IMPLEMENTED,
                    "no_wake_by_path",
                    "this project has no configured wake delivery",
                ));
            }
            Some(target)
        }
        (None, Some(url), None)
            if url.starts_with("https://") && url.encode_utf16().count() <= 500 && url::Url::parse(url).is_ok() =>
        {
            if reads.wake_delivery.is_some() {
                return Err(INVALID);
            }
            return Err(ReadError(
                StatusCode::NOT_IMPLEMENTED,
                "no_wake_by_url",
                "this board does not wake external URLs",
            ));
        }
        _ => return Err(INVALID),
    };
    let sync = body.sync.unwrap_or_default();
    if !sync.is_empty() && wake.is_some() {
        return Err(ReadError(
            StatusCode::NOT_IMPLEMENTED,
            "no_sync",
            "connector sync is unavailable",
        ));
    }
    if body.watch.len() > 64 {
        return Err(ReadError(
            StatusCode::BAD_REQUEST,
            "too_many_watchers",
            "a registration holds at most 64 watchers",
        ));
    }

    let store = &reads.gateway.store;
    let state = store.board_state(&reads.board).await.map_err(queue_error)?;
    if state.name().is_none()
        || !state
            .access_summary(&caller.access)
            .values()
            .any(|permissions| permissions.contains(&Permission::Read))
    {
        return Err(FORBIDDEN);
    }
    let mut sync_keys = BTreeSet::new();
    if sync.len() > 32
        || sync.iter().any(|entry| {
            !ConnectorSyncGrant::valid_key(&entry.key)
                || !(1..=64).contains(&entry.platform.encode_utf16().count())
                || !sync_keys.insert(&entry.key)
        })
    {
        return Err(INVALID);
    }
    if sync.iter().any(|entry| {
        !state
            .channels()
            .iter()
            .any(|channel| caller.can_sync(&state, channel, &entry.key))
    }) {
        return Err(FORBIDDEN);
    }
    for (id, spec) in &body.watch {
        if !tail::valid_id(id) || spec.tail.encode_utf16().count() > 1000 {
            return Err(BAD_WATCHER);
        }
        compile(&reads, &spec.tail)?;
    }
    let watch = body.watch.into_iter().map(|(id, spec)| (id, spec.tail)).collect();
    let head = store.thread_read_head().await.map_err(queue_error)?;
    let registration = store
        .pull_watchers()
        .await
        .map_err(queue_error)?
        .register_with_sync(&reads.board, &caller.access, watch, head, wake, sync)
        .await
        .map_err(queue_error)?;
    Ok(Json(registration_view(&reads, &registration)))
}

pub(super) async fn matches(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    query: Result<Query<MatchQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    // This GET advances the watcher cursor and leases matches. It needs an explicit workload credential.
    if reads.gateway.auth.trusted_proxy().is_some() {
        return Err(FORBIDDEN);
    }
    let caller = own(&reads, headers.clone()).await?;
    let Query(query) = query.map_err(|_| INVALID)?;
    let limit = query.limit.unwrap_or(10);
    let wait = query.wait.unwrap_or_default();
    if !(1..=50).contains(&limit) || !(0.0..=25.0).contains(&wait) {
        return Err(INVALID);
    }
    let deadline = Instant::now() + Duration::from_secs_f64(wait);
    let mut pause = Duration::from_millis(100);
    let mut caller = caller;
    loop {
        let matches = Box::pin(pull(&reads, &caller, limit)).await?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !matches.is_empty() || remaining.is_zero() {
            return Ok(Json(crate::vercel_reads::wire::encode(
                crate::vercel_reads::wire::MatchesResponse { matches },
            )?));
        }
        tokio::time::sleep(pause.min(remaining)).await;
        pause = (pause * 2).min(Duration::from_secs(1));
        caller = own(&reads, headers.clone()).await?;
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Watcher event payloads preserve variant-specific fields from the registered protocol filter."
    )
)]
async fn pull(reads: &Arc<Reads>, caller: &Caller, limit: usize) -> Result<Vec<Value>, ReadError> {
    let store = &reads.gateway.store;
    let board = &reads.board;
    let queue = store.pull_watchers().await.map_err(queue_error)?;
    let renderer = EventRequest::watcher(reads.clone(), "all=true")?;
    let filter = EventFilter {
        include_bookkeeping: true,
        ..Default::default()
    };

    for _ in 0..32 {
        let snapshot = queue
            .snapshot(board, &caller.access.principal)
            .await
            .map_err(queue_error)?;
        let Some(registration) = snapshot.registration() else {
            return Err(queue_error(PullWatcherError::NoRegistration.into()));
        };

        let now = milliseconds()?;
        let mut visibility = Vec::new();
        let mut rendered = BTreeMap::new();
        for head in snapshot.claimable(now) {
            let view = Box::pin(visible_match(
                reads,
                caller,
                registration,
                &renderer,
                &filter,
                &head.source,
            ))
            .await?;
            visibility.push(ClaimCheck {
                id: head.id.clone(),
                visible: view.is_some(),
            });
            if let Some(view) = view {
                rendered.insert(head.id, view);
                if rendered.len() >= limit {
                    break;
                }
            }
        }
        if !visibility.is_empty() {
            Box::pin(refresh_message_authors(
                reads,
                caller,
                None,
                rendered.values_mut().filter_map(|event| event.message.as_mut()),
            ))
            .await?;
            match queue
                .claim(&snapshot, now, limit, visibility)
                .await
                .map_err(queue_error)?
            {
                Some(claimed) if !claimed.is_empty() => {
                    return Ok(claimed
                        .into_iter()
                        .map(|item| {
                            json!({
                                "id": item.id,
                                "watcher": item.source.watcher,
                                "thread": item.source.thread,
                                "attempt": item.attempt,
                                "lease": item.lease,
                                "event": rendered.remove(&item.id),
                            })
                        })
                        .collect());
                }
                _ => continue,
            }
        }

        let head = store.thread_read_head().await.map_err(queue_error)?;
        if snapshot.after() >= head {
            return Ok(Vec::new());
        }
        let (through, candidates) = Box::pin(scan(reads, caller, &snapshot, head, &filter)).await?;
        queue
            .advance(&snapshot, through, candidates)
            .await
            .map_err(queue_error)?;
    }
    Ok(Vec::new())
}

async fn visible_match(
    reads: &Reads,
    caller: &Caller,
    registration: &Registration,
    renderer: &EventRequest,
    filter: &EventFilter,
    source: &MatchSource,
) -> Result<Option<EventView>, ReadError> {
    let store = &reads.gateway.store;
    let board = &reads.board;
    let after = (source.position > 1).then(|| Store::thread_read_cursor(board, source.position - 1));
    let record = Box::pin(Feed::new(store).scan_page(board, &caller.access, after.as_ref(), filter, 1))
        .await
        .map_err(queue_error)?
        .into_iter()
        .find(|record| record.position == source.position);
    let Some(record) = record else {
        return Ok(None);
    };
    if source.watcher == SYNC_WATCHER {
        let Some(FeedPayload::Thread(event)) = record.visible.as_ref().map(|event| &event.event) else {
            return Ok(None);
        };
        if event.thread_id != source.thread || !sync_change(reads, caller, registration, record.position, event).await?
        {
            return Ok(None);
        }
    }
    renderer.watcher_event(caller, record).await
}

pub(super) async fn wake(reads: &Arc<Reads>, delivery: &dyn VercelWakeDelivery) -> anyhow::Result<()> {
    let queue = reads.gateway.store.pull_watchers().await?;
    let mut error = None;
    for registration in queue.list(&reads.board).await? {
        if let Some(target) = registration.wake()
            && delivery.supports(target)
            && let Err(failure) = Box::pin(wake_project(reads, delivery, &registration, target)).await
        {
            error.get_or_insert(failure);
        }
    }
    error.map_or(Ok(()), Err)
}

async fn wake_project(
    reads: &Arc<Reads>,
    delivery: &dyn VercelWakeDelivery,
    registration: &Registration,
    target: &VercelWakeTarget,
) -> anyhow::Result<()> {
    let Some(caller) = recall_project(reads, registration, target).await? else {
        return Ok(());
    };
    let store = &reads.gateway.store;
    let board = &reads.board;
    let queue = store.pull_watchers().await?;
    let filter = EventFilter {
        include_bookkeeping: true,
        ..Default::default()
    };
    let mut snapshot = queue.snapshot(board, registration.owner()).await?;
    if snapshot.registration() != Some(registration) {
        return Ok(());
    }
    let head = store.thread_read_head().await?;
    if snapshot.after() < head {
        let (through, candidates) = Box::pin(scan(reads, &caller, &snapshot, head, &filter))
            .await
            .map_err(|error| anyhow::Error::msg(error.2))?;
        if !queue.advance(&snapshot, through, candidates).await? {
            return Ok(());
        }
        snapshot = queue.snapshot(board, registration.owner()).await?;
        if snapshot.registration() != Some(registration) {
            return Ok(());
        }
    }
    let now = milliseconds().map_err(|error| anyhow::Error::msg(error.2))?;
    if !snapshot.wake_due(now) {
        return Ok(());
    }

    let renderer = EventRequest::watcher(reads.clone(), "all=true").map_err(|error| anyhow::Error::msg(error.2))?;
    for head in snapshot.claimable(now) {
        if Box::pin(visible_match(
            reads,
            &caller,
            registration,
            &renderer,
            &filter,
            &head.source,
        ))
        .await
        .map_err(|error| anyhow::Error::msg(error.2))?
        .is_none()
        {
            continue;
        }
        if !queue.reserve_wake(&snapshot, now).await? {
            return Ok(());
        }
        let latest = queue.snapshot(board, registration.owner()).await?;
        if latest.registration() != Some(registration) || !latest.claimable(now).iter().any(|item| item.id == head.id) {
            return Ok(());
        }
        let Some(current) = recall_project(reads, registration, target).await? else {
            return Ok(());
        };
        if Box::pin(visible_match(
            reads,
            &current,
            registration,
            &renderer,
            &filter,
            &head.source,
        ))
        .await
        .map_err(|error| anyhow::Error::msg(error.2))?
        .is_some()
        {
            delivery.wake(target, &registration.hash).await?;
        }
        return Ok(());
    }
    Ok(())
}

async fn recall_project(
    reads: &Reads,
    registration: &Registration,
    target: &VercelWakeTarget,
) -> anyhow::Result<Option<Caller>> {
    let owner = Owner {
        principal: registration.owner().clone(),
        github: None,
        profile: None,
        delegated_cap: None,
        delegated_until: None,
    };
    let Some(caller) = reads
        .gateway
        .auth
        .recall(&reads.gateway.store, &reads.board, &owner)
        .await?
    else {
        return Ok(None);
    };
    let Some(project) = caller_project(reads, &caller) else {
        return Ok(None);
    };
    if reads.team.as_deref() != Some(target.team_id.as_str())
        || project.project_id != target.project_id
        || project.environment != target.environment
        || !reads
            .gateway
            .auth
            .is_vercel_project_member(&caller, &target.team_id, &target.environment)
            .await?
    {
        return Ok(None);
    }
    Ok(Some(caller))
}

async fn scan(
    reads: &Arc<Reads>,
    caller: &Caller,
    snapshot: &WatchSnapshot,
    head: u64,
    filter: &EventFilter,
) -> Result<(u64, Vec<MatchSource>), ReadError> {
    let board = &reads.board;
    let after = (snapshot.after() > 0).then(|| Store::thread_read_cursor(board, snapshot.after()));
    let mut through = head;
    let mut candidates = Vec::new();
    let mut compiled: BTreeMap<&str, Vec<(&str, EventRequest)>> = BTreeMap::new();
    let records =
        Box::pin(Feed::new(&reads.gateway.store).scan_page(board, &caller.access, after.as_ref(), filter, SCAN_PAGE))
            .await
            .map_err(queue_error)?;
    for record in records {
        if record.position > head {
            break;
        }
        through = record.position;
        let Some(FeedPayload::Thread(event)) = record.visible.as_ref().map(|event| &event.event) else {
            continue;
        };
        let Some(registration) = snapshot.registration_at(record.position) else {
            continue;
        };
        if let Some(active) = snapshot.registration()
            && sync_change(reads, caller, active, record.position, event).await?
        {
            candidates.push(MatchSource {
                position: record.position,
                watcher: SYNC_WATCHER.into(),
                thread: event.thread_id.clone(),
            });
        }
        let rules = match compiled.entry(&registration.hash) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let rules = registration
                    .watch
                    .iter()
                    .map(|(id, expression)| Ok((id.as_str(), compile(reads, expression)?)))
                    .collect::<Result<_, ReadError>>()?;
                entry.insert(rules)
            }
        };
        for (id, rule) in rules {
            if rule.matches_watcher(caller, &record).await? {
                candidates.push(MatchSource {
                    position: record.position,
                    watcher: (*id).into(),
                    thread: event.thread_id.clone(),
                });
            }
        }
    }
    Ok((through, candidates))
}

async fn sync_change(
    reads: &Reads,
    caller: &Caller,
    registration: &Registration,
    position: u64,
    event: &ThreadEvent,
) -> Result<bool, ReadError> {
    if registration.sync().is_empty()
        || registration.owner() != &caller.access.principal
        || !matches!(
            event.change().and_then(|change| change.case()),
            Some(
                ThreadChangeCase::Posted(_)
                    | ThreadChangeCase::Edited(_)
                    | ThreadChangeCase::Deleted(_)
                    | ThreadChangeCase::LabelsChanged(_)
                    | ThreadChangeCase::ConnectorDelivery(_)
            )
        ) && !matches!(
            event
                .change()
                .and_then(|change| change.collaboration_action())
                .and_then(|action| action.action.as_ref()),
            Some(ConversationActionCase::AddReaction(_) | ConversationActionCase::RemoveReaction(_))
        )
    {
        return Ok(false);
    }
    let delivery = match event.change().and_then(|change| change.case()) {
        Some(ThreadChangeCase::ConnectorDelivery(delivery)) => {
            let Some(delivery) = delivery.delivery.as_option() else {
                return Ok(false);
            };
            if !matches!(delivery.action(), Some(ConnectorDeliveryActionCase::Thread(_)))
                || !matches!(&caller.access.principal,Principal::Workload(owner) if owner.as_str()==delivery.owner().value)
            {
                return Ok(false);
            }
            Some(delivery)
        }
        _ => None,
    };
    let store = &reads.gateway.store;
    let state = store
        .thread_state(&reads.board, &event.thread_id)
        .await
        .map_err(queue_error)?;
    let Some(root) = state.root() else {
        return Ok(false);
    };
    let Some(event_message) = event.message() else {
        return Ok(false);
    };
    if (root.is_deleted()
        && !matches!(
            event.change().and_then(|change| change.case()),
            Some(ThreadChangeCase::Deleted(_))
        ))
        || state.channel.as_deref() != Some(event.channel.as_str())
        || !state.message(&event_message.id).is_some_and(|message| {
            !message.is_deleted()
                || matches!(
                    event.change().and_then(|change| change.case()),
                    Some(ThreadChangeCase::Deleted(_))
                )
        })
    {
        return Ok(false);
    }
    let channel: ChannelPath = event.channel.parse().map_err(|_| UNAVAILABLE)?;
    let board = store.board_state(&reads.board).await.map_err(queue_error)?;
    Ok(registration.sync().iter().any(|entry| {
        registration.accepts_sync(&entry.key, position)
            && caller.can_sync(&board, &channel, &entry.key)
            && delivery.is_none_or(|delivery| delivery.key() == entry.key)
    }))
}

fn compile(reads: &Arc<Reads>, expression: &str) -> Result<EventRequest, ReadError> {
    let raw = tail::query(expression).ok_or(BAD_WATCHER)?;
    EventRequest::watcher(reads.clone(), &raw).map_err(|_| BAD_WATCHER)
}

pub(super) async fn ack(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<AckBody>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = own(&reads, headers).await?;
    let Path(id) = path.map_err(|_| INVALID)?;
    let Json(body) = body.map_err(|_| INVALID)?;
    if id.is_empty()
        || id.len() > 128
        || !(1..=64).contains(&body.lease.encode_utf16().count())
        || body
            .error
            .as_ref()
            .is_some_and(|error| !(1..=500).contains(&error.encode_utf16().count()))
    {
        return Err(INVALID);
    }
    reads
        .gateway
        .store
        .pull_watchers()
        .await
        .map_err(queue_error)?
        .ack(
            &reads.board,
            &caller.access.principal,
            &id,
            &body.lease,
            body.error.is_some() && !body.skip.unwrap_or_default(),
            milliseconds()?,
        )
        .await
        .map_err(queue_error)?;
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::OkResponse { ok: true },
    )?))
}

pub(super) fn milliseconds() -> Result<u64, ReadError> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| UNAVAILABLE)?;
    since.as_millis().try_into().map_err(|_| UNAVAILABLE)
}

fn queue_error(error: anyhow::Error) -> ReadError {
    match error.downcast_ref::<PullWatcherError>() {
        Some(PullWatcherError::NoRegistration) => ReadError(
            StatusCode::NOT_FOUND,
            "no_registration",
            "this token has no watchers registered here",
        ),
        Some(PullWatcherError::NoMatch) => {
            ReadError(StatusCode::NOT_FOUND, "no_match", "no match is waiting for this token")
        }
        Some(PullWatcherError::StaleLease) => ReadError(
            StatusCode::CONFLICT,
            "stale_lease",
            "that lease ran out or has been replaced",
        ),
        _ => UNAVAILABLE,
    }
}
