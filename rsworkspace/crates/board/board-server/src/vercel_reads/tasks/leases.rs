use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, State,
        rejection::{BytesRejection, PathRejection},
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    task::{ClaimTokenHash, Lease, TaskClaimProof, TaskError, VercelTaskCommand},
    thread::{ThreadAction, ThreadError},
};
use board_runtime::access::{AccessError, Caller};
use chrono::{DateTime, SecondsFormat, Utc};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use super::{
    INVALID_NEEDS, NEEDS_MAX, NOT_A_TASK, Reads, ThreadHistory, channel_of, load_block_reader, lookup_error,
    message_view, native_assignee, resolve, resolve_needs,
};
use crate::vercel_reads::{
    ReadError,
    identity::refresh_message_authors,
    scope::Scope,
    writes::{INVALID, authenticate_write, parse_body, present, write_error},
};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    #[serde(default, deserialize_with = "present")]
    lease: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Renew {
    epoch: u64,
    token: String,
    #[serde(default, deserialize_with = "present")]
    lease: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    epoch: u64,
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    epoch: u64,
    token: String,
    #[serde(default, deserialize_with = "present")]
    result: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fail {
    epoch: u64,
    token: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    reason: String,
    #[serde(default, deserialize_with = "present")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "present")]
    epoch: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assign {
    #[serde(rename = "for", deserialize_with = "Deserialize::deserialize")]
    assignee: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetNeeds {
    needs: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

pub(super) fn duration(lease: Option<f64>) -> Result<u64, ReadError> {
    let seconds = lease.unwrap_or(900.0);
    if !(30.0..=3600.0).contains(&seconds) {
        return Err(INVALID);
    }
    Ok((seconds * 1000.0) as u64)
}

fn hash_proof(epoch: u64, token: &str) -> Result<ClaimTokenHash, ReadError> {
    if epoch == 0 || !(1..=128).contains(&token.encode_utf16().count()) {
        return Err(INVALID);
    }
    Ok(ClaimTokenHash::from_secret(token))
}

fn check_note(note: &str) -> Result<(), ReadError> {
    if note.trim().is_empty() || note.contains('\0') || note.encode_utf16().count() > 1000 {
        return Err(INVALID);
    }
    Ok(())
}

fn valid_hold_kind(kind: &str) -> bool {
    let mut bytes = kind.bytes();
    kind != "edited"
        && kind.len() <= 64
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte))
}

fn supplied_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub(super) fn claim_token(sent: Option<String>) -> Result<String, ReadError> {
    if let Some(token) = sent {
        return supplied_token(&token).then_some(token).ok_or(INVALID);
    }
    let mut entropy = [0; 32];
    getrandom::fill(&mut entropy).map_err(|_| ReadError::UNAVAILABLE)?;
    Ok(URL_SAFE_NO_PAD.encode(entropy))
}

pub(in crate::vercel_reads) async fn write(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let Path((id, operation)) = path.map_err(|_| ReadError::MISSING)?;
    let body = body.map_err(|_| INVALID)?;
    let mut returned_token = None;
    let mut command = match operation.as_str() {
        "claim" => {
            let input: Claim = if body.is_empty() {
                Claim::default()
            } else {
                parse_body(&body)?
            };
            let token = claim_token(input.token)?;
            let command = VercelTaskCommand::Claim {
                lease_ms: duration(input.lease)?,
                token_hash: ClaimTokenHash::from_secret(&token),
                if_revision: None,
            };
            returned_token = Some(token);
            command
        }
        "renew" => {
            let input: Renew = parse_body(&body)?;
            VercelTaskCommand::Renew {
                epoch: input.epoch,
                token_hash: hash_proof(input.epoch, &input.token)?,
                lease_ms: duration(input.lease)?,
            }
        }
        "release" => {
            let input: Proof = parse_body(&body)?;
            VercelTaskCommand::Release {
                epoch: input.epoch,
                token_hash: hash_proof(input.epoch, &input.token)?,
            }
        }
        "complete" => {
            let input: Complete = parse_body(&body)?;
            if let Some(result) = &input.result {
                check_note(result)?;
            }
            VercelTaskCommand::Complete {
                epoch: input.epoch,
                token_hash: hash_proof(input.epoch, &input.token)?,
                result: input.result,
            }
        }
        "fail" => {
            let input: Fail = parse_body(&body)?;
            check_note(&input.reason)?;
            VercelTaskCommand::Fail {
                epoch: input.epoch,
                token_hash: hash_proof(input.epoch, &input.token)?,
                reason: input.reason,
            }
        }
        "cancel" => {
            let input: Cancel = parse_body(&body)?;
            check_note(&input.reason)?;
            VercelTaskCommand::Cancel { reason: input.reason }
        }
        "block" => {
            let input: Block = parse_body(&body)?;
            check_note(&input.reason)?;
            if input.kind.as_deref().is_some_and(|kind| !valid_hold_kind(kind)) {
                return Err(INVALID);
            }
            let proof = match (input.epoch, input.token) {
                (Some(epoch), Some(token)) => Some(TaskClaimProof {
                    epoch,
                    token_hash: hash_proof(epoch, &token)?,
                }),
                (None, None) => None,
                _ => return Err(INVALID),
            };
            VercelTaskCommand::Block {
                reason: input.reason,
                kind: input.kind,
                proof,
            }
        }
        "assign" => {
            let input: Assign = parse_body(&body)?;
            VercelTaskCommand::Assign {
                assignee: input.assignee,
            }
        }
        "needs" => {
            let input: SetNeeds = parse_body(&body)?;
            if input.needs.len() > NEEDS_MAX {
                return Err(INVALID_NEEDS);
            }
            VercelTaskCommand::SetNeeds {
                needs: input.needs,
                completed: BTreeSet::new(),
            }
        }
        "reopen" | "unblock" => {
            if !body.is_empty() {
                let _: Empty = parse_body(&body)?;
            }
            if operation == "reopen" {
                VercelTaskCommand::Reopen
            } else {
                VercelTaskCommand::Unblock
            }
        }
        _ => return Err(ReadError::MISSING),
    };
    let (root, history) = resolve(&reads, &caller, &id).await?;
    let channel = channel_of(&history.state)?;
    if let Some(scope) = &scope {
        scope.for_read(&caller, &channel)?;
    }
    if id != root || history.state.task.is_none() {
        return Err(NOT_A_TASK);
    }
    if let VercelTaskCommand::SetNeeds { needs, .. } = &mut command {
        *needs = resolve_needs(&reads, &caller, scope.as_ref(), std::mem::take(needs)).await?;
    }
    if let VercelTaskCommand::Assign { assignee } = &mut command
        && let Some(origin) = &history.task_origin
    {
        *assignee = assignee.take().map(|assignee| {
            native_assignee(
                &reads,
                &origin.actor,
                origin.actor_is_workload,
                origin.actor_profile.as_ref(),
                assignee,
            )
        });
    }
    let scoped = scope.as_ref().map(|scope| scope.for_channel(&caller, &channel));
    let writer = scoped.as_ref().unwrap_or(&caller);
    let author_reader = (&caller, scope.as_ref());
    let store = &reads.gateway.store;
    for _ in 0..4 {
        let action = ThreadAction::VercelTask {
            command: command.clone(),
            now_ms: 0,
        };
        match Box::pin(store.write_vercel_message(&reads.board, writer, &root, None, action)).await {
            Ok(receipt) => {
                let position = board_runtime::Store::thread_read_position(&reads.board, &receipt.cursor.0)
                    .map_err(|_| ReadError::UNAVAILABLE)?;
                let history = store
                    .read_thread_history_through(&reads.board, writer, &root, position)
                    .await
                    .map_err(lookup_error)?;
                return reply(
                    &reads,
                    author_reader,
                    &root,
                    &history,
                    receipt.lease.as_ref(),
                    returned_token,
                    operation == "renew",
                )
                .await;
            }
            Err(error) => {
                if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::TaskNotOwned)) {
                    return Err(ReadError(
                        StatusCode::FORBIDDEN,
                        "task_not_owned",
                        "task ownership or channel management is required",
                    ));
                }
                if matches!(
                    command,
                    VercelTaskCommand::Reopen
                        | VercelTaskCommand::Unblock
                        | VercelTaskCommand::Assign { .. }
                        | VercelTaskCommand::SetNeeds { .. }
                ) && error
                    .chain()
                    .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::NoChange)))
                {
                    let history = store
                        .read_thread_history(&reads.board, writer, &root)
                        .await
                        .map_err(lookup_error)?;
                    return reply(&reads, author_reader, &root, &history, None, None, false).await;
                }
                let rejected = match error.chain().find_map(|cause| cause.downcast_ref::<ThreadError>()) {
                    Some(ThreadError::RevisionConflict) => continue,
                    Some(ThreadError::Task(error)) => *error,
                    Some(ThreadError::NoTask) => return Err(NOT_A_TASK),
                    _ if error
                        .chain()
                        .any(|cause| cause.downcast_ref::<TaskError>() == Some(&TaskError::InvalidDependencies)) =>
                    {
                        return Err(INVALID_NEEDS);
                    }
                    _ => return Err(write_error(error)),
                };
                if rejected == TaskError::ClaimHeld
                    && let VercelTaskCommand::Claim { token_hash, .. } = &command
                {
                    let history = store
                        .read_thread_history(&reads.board, writer, &root)
                        .await
                        .map_err(lookup_error)?;
                    let now = u64::try_from(Utc::now().timestamp_millis()).map_err(|_| ReadError::UNAVAILABLE)?;
                    if let Some(lease) = history
                        .state
                        .task
                        .as_ref()
                        .and_then(|task| task.vercel_claim(token_hash, now))
                    {
                        return reply(
                            &reads,
                            author_reader,
                            &root,
                            &history,
                            Some(lease),
                            returned_token,
                            false,
                        )
                        .await;
                    }
                }
                return Err(task_error(rejected));
            }
        }
    }
    Err(ReadError::UNAVAILABLE)
}

pub(super) async fn reply(
    reads: &Reads,
    (caller, scope): (&Caller, Option<&Scope>),
    root: &str,
    history: &ThreadHistory,
    lease: Option<&Lease>,
    token: Option<String>,
    renewing: bool,
) -> Result<Json<Value>, ReadError> {
    let message = history.state.root().ok_or(NOT_A_TASK)?;
    let mut blocks = None;
    load_block_reader(reads, &mut blocks, [message]).await?;
    let mut view = message_view(reads, history, root, message, blocks.as_ref());
    refresh_message_authors(reads, caller, scope, [&mut view]).await?;
    let mut response = super::super::wire::TaskLeaseResponse {
        task: view,
        claim: None,
        until: None,
    };
    if let Some(lease) = lease {
        let until = i64::try_from(lease.expires_at_ms)
            .ok()
            .and_then(DateTime::from_timestamp_millis)
            .ok_or(ReadError::UNAVAILABLE)?
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        if let Some(token) = token {
            response.claim = Some(super::super::wire::ClaimResponse {
                epoch: lease.epoch,
                token,
                until,
            });
        } else if renewing {
            response.until = Some(until);
        }
    }
    Ok(Json(super::super::wire::encode(response)?))
}

pub(super) fn task_error(error: TaskError) -> ReadError {
    let code = match error {
        TaskError::StaleLease => "claim_lost",
        TaskError::ClaimHeld => "task_claimed",
        TaskError::ClaimAssigned => "task_assigned",
        TaskError::ClaimWaiting => "task_waiting",
        TaskError::ClaimBlocked => "task_blocked",
        TaskError::ClaimFinished => "task_finished",
        TaskError::InvalidDependencies => return INVALID_NEEDS,
        _ => return INVALID,
    };
    ReadError(StatusCode::CONFLICT, code, "task state does not allow this operation")
}
