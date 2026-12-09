use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{BytesRejection, PathRejection, QueryRejection},
    },
};
use board_domain::{
    board::{ChannelPath, Permission, Principal},
    task::{TaskError, valid_vercel_assignee},
    thread::{Labels, ThreadError},
};
use board_runtime::{
    access::Caller,
    attachments::{ATTACHMENTS_PER_MESSAGE_LIMIT, AttachmentClaims, valid_attachment_id},
    tasks::{PlanNeed, VercelBatch, VercelBatchReceipt, VercelBatchTask},
};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    INVALID_NEEDS, NEEDS_MAX, NOT_A_TASK, ReadError, Reads, authenticate_scoped, load_block_reader, lookup_error,
    mentions, message_view, native_assignee, resolve_needs,
};
use crate::vercel_reads::{
    identity::refresh_message_authors,
    scope::Scope,
    writes::{
        INVALID, authenticate_write, canonical_client_id, labels, parse_body, parse_content, validates_channel,
        validates_labels, write_error,
    },
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuarantinedBatchItem {
    id: String,
    status: &'static str,
    error: &'static str,
    item_index: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Create {
    channel: String,
    tasks: Vec<TaskInput>,
    id: Option<String>,
    request: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TaskInput {
    key: Option<String>,
    text: String,
    #[serde(default, deserialize_with = "labels")]
    labels: Labels,
    #[serde(default)]
    no_sync: bool,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default)]
    needs: Vec<Need>,
    #[serde(rename = "for")]
    assignee: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Need {
    Ref(String),
    Key(Key),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Key {
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::vercel_reads) struct Lookup {
    request: Option<String>,
}

use crate::vercel_reads::constants::{
    TASKS_BATCH_BATCH_MISSING as BATCH_MISSING, TASKS_BATCH_CONFLICT as CONFLICT, TASKS_BATCH_TOO_LARGE as TOO_LARGE,
};

fn valid_request(request: &str) -> bool {
    (1..=64).contains(&request.encode_utf16().count())
}

pub(in crate::vercel_reads) async fn create(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let mut input: Create = parse_body(&body.map_err(|_| INVALID)?)?;
    input.id = input
        .id
        .map(|id| canonical_client_id(id, &reads, &caller))
        .transpose()?;
    if !validates_channel(&input.channel)
        || input.tasks.is_empty()
        || input.request.as_deref().is_some_and(|request| !valid_request(request))
    {
        return Err(INVALID);
    }
    if input.tasks.len() > 100 {
        return Err(TOO_LARGE);
    }
    let channel: ChannelPath = input.channel.parse().map_err(|_| INVALID)?;
    let writer = match &scope {
        Some(scope) => scope.for_channel(&caller, &channel),
        None => caller.clone(),
    };
    let request = match &input.request {
        Some(request) => request.clone(),
        None => hex::encode(Sha256::digest(
            serde_json::to_vec(&input).map_err(|_| ReadError::UNAVAILABLE)?,
        )),
    };
    if let Some(id) = &input.id
        && let Some(receipt) = reads
            .gateway
            .store
            .vercel_batch_receipt(&reads.board, &caller, id)
            .await
            .map_err(write_error)?
    {
        return view(&reads, &caller, scope.as_ref(), receipt, Some(&request))
            .await
            .map(|view| (StatusCode::OK, view));
    }
    let mut external = BTreeSet::new();
    let mut tasks = Vec::with_capacity(input.tasks.len());
    let actor = caller.actor();
    let actor_profile = caller.actor_profile();
    for task in input.tasks {
        let assignee = task.assignee.map(|assignee| {
            native_assignee(
                &reads,
                &actor,
                Some(matches!(caller.access.principal, Principal::Workload(_))),
                actor_profile.as_ref(),
                assignee,
            )
        });
        if task.needs.len() > NEEDS_MAX {
            return Err(INVALID_NEEDS);
        }
        if !validates_labels(&task.labels)
            || task.attachments.len() > ATTACHMENTS_PER_MESSAGE_LIMIT
            || task.attachments.iter().any(|id| !valid_attachment_id(id))
            || assignee.as_deref().is_some_and(|id| !valid_vercel_assignee(&actor, id))
        {
            return Err(INVALID);
        }
        let mut content = parse_content(task.text, !task.attachments.is_empty())?;
        mentions::settle(&reads, &caller, scope.as_ref(), &mut content, None).await?;
        let needs = task
            .needs
            .into_iter()
            .map(|need| match need {
                Need::Ref(id) => {
                    external.insert(id.clone());
                    PlanNeed::ThreadId(id)
                }
                Need::Key(Key { key }) => PlanNeed::Key(key),
            })
            .collect();
        tasks.push(VercelBatchTask {
            key: task.key,
            content,
            labels: task.labels,
            needs,
            assignee,
            no_sync: task.no_sync,
            attachments: AttachmentClaims {
                ids: task.attachments,
                same_channel_only: scope.is_some(),
            },
        });
    }
    resolve_needs(&reads, &caller, scope.as_ref(), external).await?;
    let receipt = reads
        .gateway
        .store
        .create_vercel_batch(
            &reads.board,
            &writer,
            VercelBatch {
                channel,
                id: input.id,
                request: request.clone(),
                tasks,
            },
        )
        .await
        .map_err(|error| {
            if error
                .chain()
                .any(|cause| cause.downcast_ref::<TaskError>() == Some(&TaskError::InvalidDependencies))
            {
                INVALID_NEEDS
            } else if error
                .chain()
                .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::KeyConflict)))
            {
                CONFLICT
            } else {
                write_error(error)
            }
        })?;
    view(&reads, &caller, scope.as_ref(), receipt, Some(&request))
        .await
        .map(|view| (StatusCode::CREATED, view))
}

pub(in crate::vercel_reads) async fn read(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<Lookup>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Path(id) = path.map_err(|_| ReadError::MISSING)?;
    let Query(query) = query.map_err(|_| INVALID)?;
    let id = canonical_client_id(id, &reads, &caller)?;
    if query.request.as_deref().is_some_and(|request| !valid_request(request)) {
        return Err(INVALID);
    }
    let receipt = reads
        .gateway
        .store
        .vercel_batch_receipt(&reads.board, &caller, &id)
        .await
        .map_err(write_error)?
        .ok_or(BATCH_MISSING)?;
    view(&reads, &caller, scope.as_ref(), receipt, query.request.as_deref()).await
}

async fn view(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    receipt: VercelBatchReceipt,
    request: Option<&str>,
) -> Result<Json<Value>, ReadError> {
    let store = &reads.gateway.store;
    let scoped;
    let reader = if let Some(scope) = scope {
        scoped = scope.for_read(caller, &receipt.channel).map_err(|_| BATCH_MISSING)?;
        &scoped
    } else {
        caller
    };
    if !store
        .channel_access(&reads.board, &reader.access, &receipt.channel)
        .await
        .map_err(lookup_error)?
        .permissions
        .contains(&Permission::Read)
    {
        return Err(BATCH_MISSING);
    }
    if request.is_some_and(|request| request != receipt.request) {
        return Err(CONFLICT);
    }
    let mut tasks = Vec::with_capacity(receipt.threads.len());
    let mut blocks = None;
    for (index, thread) in receipt.threads.into_iter().enumerate() {
        if receipt.quarantined_item_indexes.contains(&(index as u32)) {
            tasks.push(super::super::wire::encode(QuarantinedBatchItem {
                id: thread,
                status: "quarantined",
                error: "historical_root_conflict",
                item_index: index,
            })?);
            continue;
        }
        let history = store
            .read_thread_history(&reads.board, reader, &thread)
            .await
            .map_err(lookup_error)?;
        let root = history.state.root().ok_or(NOT_A_TASK)?;
        load_block_reader(reads, &mut blocks, [root]).await?;
        tasks.push(message_view(reads, &history, &thread, root, blocks.as_ref()));
    }
    refresh_message_authors(reads, caller, scope, &mut tasks).await?;
    Ok(Json(super::super::wire::encode(
        super::super::wire::BatchTasksResponse { tasks },
    )?))
}
