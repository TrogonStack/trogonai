use super::{ConnectorDeliveryActionCase, ConversationActionCase, TaskEventCase, TaskStatusCase, ThreadChangeCase, v1};
use serde_json::Value;

#[allow(clippy::borrowed_box)]
fn string(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "expected string".into())
}

fn uint64(value: Option<&Value>) -> u64 {
    value
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .unwrap_or_default()
}

fn labels_from_legacy(value: &Value) -> Result<v1::Labels, String> {
    let entries = value
        .as_object()
        .ok_or_else(|| "expected labels object".to_owned())?
        .iter()
        .map(|(key, value)| {
            Ok(v1::Label {
                key: key.clone(),
                value: string(value)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(v1::Labels { entries })
}

fn string_set_from_legacy(value: &Value) -> Result<v1::StringSet, String> {
    Ok(v1::StringSet {
        values: value
            .as_array()
            .ok_or_else(|| "expected string array".to_owned())?
            .iter()
            .map(string)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn actor_profile_from_legacy(value: &Value) -> Result<v1::ActorProfile, String> {
    let value = value.as_object().ok_or_else(|| "expected actor profile".to_owned())?;
    Ok(v1::ActorProfile {
        name: value.get("name").map(string).transpose()?.unwrap_or_default(),
        avatar: value.get("avatar").and_then(Value::as_str).map(str::to_owned),
        workflow_repository: value
            .get("workflow_repository")
            .and_then(Value::as_str)
            .map(str::to_owned),
        workflow_repository_id: value
            .get("workflow_repository_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn connector_actor_from_legacy(value: &Value) -> Result<v1::ConnectorActor, String> {
    let value = value.as_object().ok_or_else(|| "expected connector actor".to_owned())?;
    let kind = match value.get("kind").and_then(Value::as_str) {
        Some("bot") => v1::ConnectorActorKind::Bot,
        _ => v1::ConnectorActorKind::Person,
    };
    Ok(v1::ConnectorActor {
        handle: value.get("handle").map(string).transpose()?.unwrap_or_default(),
        profile: value
            .get("profile")
            .map(actor_profile_from_legacy)
            .transpose()?
            .unwrap_or_default()
            .into(),
        kind: kind.into(),
    })
}

fn connector_origin_from_legacy(value: &Value) -> Result<v1::ConnectorOrigin, String> {
    let value = value
        .as_object()
        .ok_or_else(|| "expected connector origin".to_owned())?;
    Ok(v1::ConnectorOrigin {
        channel: value.get("channel").and_then(Value::as_str).map(str::to_owned),
        thread: value.get("thread").map(string).transpose()?.unwrap_or_default(),
        message: value.get("message").map(string).transpose()?.unwrap_or_default(),
        subthread: value.get("subthread").and_then(Value::as_str).map(str::to_owned),
        context: value.get("context").and_then(Value::as_str).map(str::to_owned),
    })
}

fn connector_link_from_legacy(value: &Value) -> Result<v1::ConnectorLink, String> {
    let value = value.as_object().ok_or_else(|| "expected connector link".to_owned())?;
    let snapshot = match value.get("snapshot") {
        None | Some(Value::Null) => Default::default(),
        Some(snapshot) => {
            let snapshot = snapshot
                .as_object()
                .ok_or_else(|| "expected link snapshot".to_owned())?;
            let files = snapshot
                .get("files")
                .and_then(Value::as_array)
                .map(|files| {
                    files
                        .iter()
                        .map(|file| {
                            let file = file.as_object().ok_or_else(|| "expected link file".to_owned())?;
                            Ok(v1::ConnectorLinkFile {
                                name: file.get("name").map(string).transpose()?.unwrap_or_default(),
                                url: file.get("url").and_then(Value::as_str).map(str::to_owned),
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
                .transpose()?
                .unwrap_or_default();
            v1::ConnectorLinkSnapshot {
                author: snapshot.get("author").map(string).transpose()?.unwrap_or_default(),
                text: snapshot.get("text").map(string).transpose()?.unwrap_or_default(),
                created_at: snapshot.get("createdAt").and_then(Value::as_str).map(str::to_owned),
                files,
            }
            .into()
        }
    };
    Ok(v1::ConnectorLink {
        url: value.get("url").map(string).transpose()?.unwrap_or_default(),
        message: value.get("message").and_then(Value::as_str).map(str::to_owned),
        snapshot,
        unavailable: value.get("unavailable").and_then(Value::as_str).map(str::to_owned),
    })
}

fn connector_import_metadata_from_legacy(value: &Value) -> Result<v1::ConnectorImportMetadata, String> {
    let value = value
        .as_object()
        .ok_or_else(|| "expected connector metadata".to_owned())?;
    let key = v1::ConnectorKey {
        value: value.get("key").map(string).transpose()?.unwrap_or_default(),
    };
    let from = value.get("from").and_then(Value::as_str).map(|value| v1::ConnectorKey {
        value: value.to_owned(),
    });
    let origin = match value.get("origin") {
        None | Some(Value::Null) => Default::default(),
        Some(origin) => connector_origin_from_legacy(origin)?.into(),
    };
    let author = value
        .get("author")
        .map(connector_actor_from_legacy)
        .transpose()?
        .unwrap_or_default();
    let mentioned = value
        .get("mentioned")
        .and_then(Value::as_object)
        .map(|mentioned| {
            mentioned
                .iter()
                .map(|(handle, actor)| {
                    Ok(v1::MentionedActor {
                        handle: handle.clone(),
                        actor: connector_actor_from_legacy(actor)?.into(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?
        .unwrap_or_default();
    let links = value
        .get("links")
        .and_then(Value::as_array)
        .map(|links| {
            links
                .iter()
                .map(connector_link_from_legacy)
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(v1::ConnectorImportMetadata {
        key: key.into(),
        from: from.into(),
        origin,
        author: author.into(),
        mentioned: v1::MentionedActors { entries: mentioned }.into(),
        links,
    })
}

fn content_from_legacy(value: &Value) -> Result<v1::Content, String> {
    let value = value.as_object().ok_or_else(|| "expected content".to_owned())?;
    let blocks = value
        .get("blocks")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .map(|block| {
                    let block = block.as_object().ok_or_else(|| "expected block".to_owned())?;
                    Ok(v1::Block {
                        schema: block.get("schema").map(string).transpose()?.unwrap_or_default(),
                        data_json: block
                            .get("data")
                            .map(serde_json::to_string)
                            .transpose()
                            .map_err(|error| error.to_string())?
                            .unwrap_or_else(|| "null".into()),
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?
        .unwrap_or_default();
    let attachments = value
        .get("attachments")
        .and_then(Value::as_array)
        .map(|attachments| {
            attachments
                .iter()
                .map(|attachment| {
                    let attachment = attachment.as_object().ok_or_else(|| "expected attachment".to_owned())?;
                    Ok(v1::Attachment {
                        id: attachment.get("id").map(string).transpose()?.unwrap_or_default(),
                        name: attachment.get("name").map(string).transpose()?.unwrap_or_default(),
                        content_type: attachment.get("type").map(string).transpose()?.unwrap_or_default(),
                        size: attachment.get("size").and_then(Value::as_u64).unwrap_or_default(),
                        ..Default::default()
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(v1::Content {
        markdown: value.get("markdown").map(string).transpose()?.unwrap_or_default(),
        blocks,
        attachments,
    })
}

fn message_from_legacy(value: &Value) -> Result<v1::Message, String> {
    let value = value.as_object().ok_or_else(|| "expected message".to_owned())?;
    let slack_origin = match value.get("slack_origin") {
        None | Some(Value::Null) => Default::default(),
        Some(origin) => {
            let origin = origin.as_object().ok_or_else(|| "expected Slack origin".to_owned())?;
            let origin_value = origin.get("origin").ok_or_else(|| "missing Slack origin".to_owned())?;
            let origin_value = origin_value
                .as_object()
                .ok_or_else(|| "expected Slack origin".to_owned())?;
            v1::SlackImportMetadata {
                key: origin.get("key").map(string).transpose()?.unwrap_or_default(),
                origin: v1::SlackImportOrigin {
                    channel: origin_value.get("channel").map(string).transpose()?.unwrap_or_default(),
                    thread: origin_value.get("thread").map(string).transpose()?.unwrap_or_default(),
                    message: origin_value.get("message").map(string).transpose()?.unwrap_or_default(),
                }
                .into(),
            }
            .into()
        }
    };
    let sync_import = match value.get("sync_import") {
        None | Some(Value::Null) => Default::default(),
        Some(metadata) => connector_import_metadata_from_legacy(metadata)?.into(),
    };
    let mentioned_actors = value
        .get("mentioned_actors")
        .and_then(Value::as_object)
        .map(|mentioned| {
            mentioned
                .iter()
                .map(|(handle, actor)| {
                    Ok(v1::MentionedActor {
                        handle: handle.clone(),
                        actor: connector_actor_from_legacy(actor)?.into(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?
        .unwrap_or_default();
    let links = value
        .get("links")
        .and_then(Value::as_array)
        .map(|links| {
            links
                .iter()
                .map(connector_link_from_legacy)
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(v1::Message {
        id: value.get("id").map(string).transpose()?.unwrap_or_default(),
        author: value.get("author").map(string).transpose()?.unwrap_or_default(),
        no_sync: value.get("no_sync").and_then(Value::as_bool),
        slack_origin,
        sync_import,
        mentioned_actors: v1::MentionedActors {
            entries: mentioned_actors,
        }
        .into(),
        links,
        reply_to: value.get("reply_to").and_then(Value::as_str).map(str::to_owned),
        revision: value.get("revision").and_then(Value::as_u64).unwrap_or_default(),
        content: match value.get("content") {
            None | Some(Value::Null) => Default::default(),
            Some(content) => content_from_legacy(content)?.into(),
        },
        labels: value
            .get("labels")
            .map(labels_from_legacy)
            .transpose()?
            .unwrap_or_default()
            .into(),
        mentions: value
            .get("mentions")
            .map(string_set_from_legacy)
            .transpose()?
            .unwrap_or_default()
            .into(),
    })
}

fn work_disposition_from_legacy(value: &Value) -> v1::WorkDisposition {
    match value.as_str() {
        Some("execution_completed") => v1::WorkDisposition::ExecutionCompleted,
        Some("review_accepted") => v1::WorkDisposition::ReviewAccepted,
        Some("review_closed") => v1::WorkDisposition::ReviewClosed,
        Some("failed") => v1::WorkDisposition::Failed,
        Some("canceled") => v1::WorkDisposition::Canceled,
        _ => v1::WorkDisposition::Unspecified,
    }
}

fn work_completion_from_legacy(value: &Value) -> Result<v1::WorkCompletion, String> {
    let value = value.as_object().ok_or_else(|| "expected work completion".to_owned())?;
    Ok(v1::WorkCompletion {
        actor: value.get("actor").map(string).transpose()?.unwrap_or_default(),
        workload: value.get("workload").and_then(Value::as_bool).unwrap_or_default(),
        epoch: uint64(value.get("epoch")),
        disposition: work_disposition_from_legacy(value.get("disposition").unwrap_or(&Value::Null)).into(),
    })
}

fn lease_from_legacy(value: &Value) -> Result<v1::Lease, String> {
    let value = value.as_object().ok_or_else(|| "expected lease".to_owned())?;
    Ok(v1::Lease {
        holder: value.get("holder").map(string).transpose()?.unwrap_or_default(),
        epoch: value.get("epoch").and_then(Value::as_u64).unwrap_or_default(),
        expires_at_ms: value.get("expires_at_ms").and_then(Value::as_u64).unwrap_or_default(),
    })
}

fn task_permission_option_from_legacy(value: &Value) -> Result<v1::TaskPermissionOption, String> {
    let value = value
        .as_object()
        .ok_or_else(|| "expected task permission option".to_owned())?;
    Ok(v1::TaskPermissionOption {
        option_id: value
            .get("option_id")
            .or_else(|| value.get("optionId"))
            .map(string)
            .transpose()?
            .unwrap_or_default(),
        label: value.get("label").map(string).transpose()?.unwrap_or_default(),
        kind: value.get("kind").map(string).transpose()?.unwrap_or_default(),
    })
}

fn task_permission_from_legacy(value: &Value) -> Result<v1::TaskPermission, String> {
    let value = value.as_object().ok_or_else(|| "expected task permission".to_owned())?;
    let options = value
        .get("options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .map(task_permission_option_from_legacy)
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(v1::TaskPermission {
        request_id: value
            .get("request_id")
            .or_else(|| value.get("requestId"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        expires_at_ms: value
            .get("expires_at_ms")
            .or_else(|| value.get("expiresAtMs"))
            .filter(|v| !v.is_null())
            .map(|v| uint64(Some(v))),
        epoch: uint64(value.get("epoch")),
        session: value.get("session").map(string).transpose()?.unwrap_or_default(),
        tool_call: value
            .get("tool_call")
            .or_else(|| value.get("toolCall"))
            .map(string)
            .transpose()?
            .unwrap_or_default(),
        options,
        operation: value.get("operation").and_then(Value::as_str).map(str::to_owned),
        response_option_id: value
            .get("response_option_id")
            .or_else(|| value.get("responseOptionId"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        response_cancelled: value
            .get("response_cancelled")
            .or_else(|| value.get("responseCancelled"))
            .and_then(Value::as_bool),
    })
}

fn task_live_run_from_legacy(value: &Value) -> Result<v1::TaskLiveRun, String> {
    let value = value.as_object().ok_or_else(|| "expected task live run".to_owned())?;
    let string_field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
    Ok(v1::TaskLiveRun {
        checkout: string_field("checkout"),
        machine: string_field("machine"),
        agent: string_field("agent"),
        liveness: string_field("liveness"),
        terminal: string_field("terminal"),
        diff: string_field("diff"),
        result: string_field("result"),
    })
}

fn task_status_from_legacy(value: &Value) -> Result<v1::TaskStatus, String> {
    let value = value.as_object().ok_or_else(|| "expected task status".to_owned())?;
    let state = match value.get("state").and_then(Value::as_str) {
        Some("ready") => TaskStatusCase::Ready(Box::default()),
        Some("claimed") => TaskStatusCase::Claimed(Box::new(v1::TaskStatusClaimed {
            lease: value
                .get("lease")
                .map(lease_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some("blocked") => TaskStatusCase::Blocked(Box::new(v1::TaskStatusBlocked {
            reason: value.get("reason").map(string).transpose()?.unwrap_or_default(),
        })),
        Some("completed") => TaskStatusCase::Completed(Box::default()),
        Some("failed") => TaskStatusCase::Failed(Box::new(v1::TaskStatusFailed {
            reason: value.get("reason").map(string).transpose()?.unwrap_or_default(),
        })),
        Some("canceled") => TaskStatusCase::Canceled(Box::default()),
        _ => TaskStatusCase::Created(Box::default()),
    };
    Ok(v1::TaskStatus { state: Some(state) })
}

fn task_from_legacy(value: &Value) -> Result<v1::Task, String> {
    let value = value.as_object().ok_or_else(|| "expected task".to_owned())?;
    Ok(v1::Task {
        permission_request_ids: value
            .get("permission_request_ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(string)
            .collect::<Result<_, _>>()?,
        observed_positions: Default::default(),
        lease_is_workload: value.get("lease_is_workload").and_then(Value::as_bool),
        completion: match value.get("completion") {
            None | Some(Value::Null) => Default::default(),
            Some(completion) => work_completion_from_legacy(completion)?.into(),
        },
        claim_token_hash: value
            .get("claim_token_hash")
            .and_then(Value::as_array)
            .map(|bytes| bytes.iter().filter_map(Value::as_u64).map(|byte| byte as u8).collect()),
        result: value.get("result").and_then(Value::as_str).map(str::to_owned),
        cancel_reason: value.get("cancel_reason").and_then(Value::as_str).map(str::to_owned),
        block_kind: value.get("block_kind").and_then(Value::as_str).map(str::to_owned),
        session: value.get("session").and_then(Value::as_str).map(str::to_owned),
        permission: match value.get("permission") {
            None | Some(Value::Null) => Default::default(),
            Some(permission) => task_permission_from_legacy(permission)?.into(),
        },
        live_run: match value.get("live_run").or_else(|| value.get("liveRun")) {
            None | Some(Value::Null) => Default::default(),
            Some(live_run) => task_live_run_from_legacy(live_run)?.into(),
        },
        status: value
            .get("status")
            .map(task_status_from_legacy)
            .transpose()?
            .unwrap_or_default()
            .into(),
        attempts: value.get("attempts").and_then(Value::as_u64).unwrap_or_default(),
        workload_only: value.get("workload_only").and_then(Value::as_bool).unwrap_or_default(),
        assignee: value.get("assignee").and_then(Value::as_str).map(str::to_owned),
        needs: value
            .get("needs")
            .map(string_set_from_legacy)
            .transpose()?
            .unwrap_or_default()
            .into(),
        completed_needs: value
            .get("completed_needs")
            .map(string_set_from_legacy)
            .transpose()?
            .unwrap_or_default()
            .into(),
    })
}

fn task_event_from_legacy(value: &Value) -> Result<v1::TaskEvent, String> {
    let value = value.as_object().ok_or_else(|| "expected task event".to_owned())?;
    let event = match value.get("event").and_then(Value::as_str) {
        Some("claimed") => TaskEventCase::Claimed(Box::new(v1::TaskClaimedEvent {
            lease: value
                .get("lease")
                .map(lease_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some("renewed") => TaskEventCase::Renewed(Box::new(v1::TaskRenewedEvent {
            expires_at_ms: value.get("expires_at_ms").and_then(Value::as_u64).unwrap_or_default(),
        })),
        Some("released") => TaskEventCase::Released(Box::default()),
        Some("completed") => TaskEventCase::Completed(Box::default()),
        Some("failed") => TaskEventCase::Failed(Box::new(v1::TaskFailedEvent {
            reason: value.get("reason").map(string).transpose()?.unwrap_or_default(),
        })),
        Some("blocked") => TaskEventCase::Blocked(Box::new(v1::TaskBlockedEvent {
            reason: value.get("reason").map(string).transpose()?.unwrap_or_default(),
        })),
        Some("unblocked") => TaskEventCase::Unblocked(Box::default()),
        Some("canceled") => TaskEventCase::Canceled(Box::default()),
        Some("reopened") => TaskEventCase::Reopened(Box::default()),
        Some("assigned") => TaskEventCase::Assigned(Box::new(v1::TaskAssignedEvent {
            assignee: value.get("assignee").and_then(Value::as_str).map(str::to_owned),
        })),
        Some("needs_changed") => TaskEventCase::NeedsChanged(Box::new(v1::TaskNeedsChangedEvent {
            needs: value
                .get("needs")
                .map(string_set_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
            completed: value
                .get("completed")
                .map(string_set_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some(kind @ ("dependency_changed" | "dependency_observed")) => {
            TaskEventCase::DependencyChanged(Box::new(v1::TaskDependencyChangedEvent {
                dependency: string(value.get("dependency").ok_or("expected dependency")?)?,
                completed: value
                    .get("completed")
                    .and_then(Value::as_bool)
                    .ok_or("expected completion flag")?,
                observed_position: value
                    .get("observed_position")
                    .and_then(Value::as_u64)
                    .ok_or("expected observed position")?,
                position_only: Some(kind == "dependency_observed"),
            }))
        }
        Some("expired") => TaskEventCase::Expired(Box::default()),
        Some("session_recorded") => TaskEventCase::SessionRecorded(Box::new(v1::TaskSessionRecordedEvent {
            session: string(value.get("session").ok_or("expected session")?)?,
        })),
        Some("permission_requested") => {
            TaskEventCase::PermissionRequested(Box::new(v1::TaskPermissionRequestedEvent {
                permission: task_permission_from_legacy(value.get("permission").ok_or("expected permission")?)?.into(),
            }))
        }
        Some("permission_answered") => TaskEventCase::PermissionAnswered(Box::new(v1::TaskPermissionAnsweredEvent {
            request_id: value
                .get("request_id")
                .or_else(|| value.get("requestId"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            epoch: uint64(value.get("epoch")),
            session: value.get("session").map(string).transpose()?.unwrap_or_default(),
            tool_call: value
                .get("tool_call")
                .or_else(|| value.get("toolCall"))
                .map(string)
                .transpose()?
                .unwrap_or_default(),
            option_id: value
                .get("option_id")
                .or_else(|| value.get("optionId"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            cancelled: value.get("cancelled").and_then(Value::as_bool),
        })),
        Some("permission_cleared") => TaskEventCase::PermissionCleared(Box::new(v1::TaskPermissionClearedEvent {
            request_id: value
                .get("request_id")
                .or_else(|| value.get("requestId"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        })),
        Some("live_run_recorded") => TaskEventCase::LiveRunRecorded(Box::new(v1::TaskLiveRunRecordedEvent {
            live_run: task_live_run_from_legacy(value.get("live_run").ok_or("expected live run")?)?.into(),
        })),
        Some("live_run_cleared") => TaskEventCase::LiveRunCleared(Box::default()),
        _ => TaskEventCase::Ready(Box::default()),
    };
    Ok(v1::TaskEvent { event: Some(event) })
}

fn connector_files_from_legacy(value: &Value) -> Result<v1::ConnectorFiles, String> {
    let value = value.as_object().ok_or_else(|| "expected connector files".to_owned())?;
    let status = match value.get("status").and_then(Value::as_str) {
        Some("refused") => v1::connector_files::Status::Refused,
        Some("sent") => v1::connector_files::Status::Sent,
        _ => v1::connector_files::Status::Unspecified,
    };
    let ids = value
        .get("ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().map(string).collect::<Result<Vec<_>, _>>())
        .transpose()?
        .unwrap_or_default();
    Ok(v1::ConnectorFiles {
        status: status.into(),
        ids,
    })
}

fn connector_copy_from_legacy(value: &Value) -> Result<v1::ConnectorCopy, String> {
    let value = value.as_object().ok_or_else(|| "expected connector copy".to_owned())?;
    Ok(v1::ConnectorCopy {
        thread: v1::ConnectorTarget {
            value: value.get("thread").map(string).transpose()?.unwrap_or_default(),
        }
        .into(),
        message: value.get("message").map(string).transpose()?.unwrap_or_default(),
    })
}

fn connector_delivery_from_legacy(value: &Value) -> Result<v1::ConnectorDelivery, String> {
    let value = value
        .as_object()
        .ok_or_else(|| "expected connector delivery".to_owned())?;
    let fields = value
        .get("action")
        .map(|action| {
            action
                .as_object()
                .ok_or_else(|| "expected connector delivery action".to_owned())
        })
        .transpose()?
        .unwrap_or(value);
    let action = match fields.get("kind").and_then(Value::as_str) {
        Some("thread") => ConnectorDeliveryActionCase::Thread(Box::new(v1::ConnectorThreadDelivery {
            target_kind: match fields.get("target_kind").and_then(Value::as_str) {
                Some("thread") => v1::ConnectorTargetKind::Thread,
                _ => v1::ConnectorTargetKind::Channel,
            }
            .into(),
            cause: match fields.get("cause").and_then(Value::as_str) {
                Some("request") => v1::ConnectorSyncCause::Request,
                _ => v1::ConnectorSyncCause::Config,
            }
            .into(),
        })),
        Some("message") => ConnectorDeliveryActionCase::Message(Box::new(v1::ConnectorMessageDelivery {
            external: fields
                .get("external")
                .map(connector_copy_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
            files: fields
                .get("files")
                .map(connector_files_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some("files") => ConnectorDeliveryActionCase::Files(Box::new(v1::ConnectorFilesDelivery {
            files: fields
                .get("files")
                .map(connector_files_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some("failed") => ConnectorDeliveryActionCase::Failed(Box::new(v1::ConnectorFailedDelivery {
            error: fields.get("error").map(string).transpose()?.unwrap_or_default(),
        })),
        _ => return Err("unknown connector delivery kind".into()),
    };
    Ok(v1::ConnectorDelivery {
        owner: crate::board::v1::PrincipalId {
            value: value.get("owner").map(string).transpose()?.unwrap_or_default(),
        }
        .into(),
        target: v1::ConnectorTarget {
            value: value.get("target").map(string).transpose()?.unwrap_or_default(),
        }
        .into(),
        action: Some(action),
    })
}

fn conversation_action_from_legacy(value: &Value) -> Result<v1::ConversationAction, String> {
    let action = if let Some(action) = value.as_str() {
        match action {
            "unlock" => ConversationActionCase::Unlock(Box::default()),
            _ => return Err("unknown conversation action".into()),
        }
    } else {
        let value = value
            .as_object()
            .ok_or_else(|| "expected conversation action".to_owned())?;
        let (kind, payload) = value
            .iter()
            .next()
            .ok_or_else(|| "empty conversation action".to_owned())?;
        let payload = payload.as_object().cloned().unwrap_or_default();
        match kind.as_str() {
            "lock" => ConversationActionCase::Lock(Box::new(v1::ConversationLock {
                reason: payload.get("reason").and_then(Value::as_str).map(str::to_owned),
            })),
            "pin" => ConversationActionCase::Pin(Box::new(v1::ConversationPin {
                message: payload.get("message").map(string).transpose()?.unwrap_or_default(),
            })),
            "unpin" => ConversationActionCase::Unpin(Box::new(v1::ConversationUnpin {
                message: payload.get("message").map(string).transpose()?.unwrap_or_default(),
            })),
            "add_reaction" => ConversationActionCase::AddReaction(Box::new(v1::ConversationAddReaction {
                message: payload.get("message").map(string).transpose()?.unwrap_or_default(),
                content: payload.get("content").map(string).transpose()?.unwrap_or_default(),
            })),
            "remove_reaction" => ConversationActionCase::RemoveReaction(Box::new(v1::ConversationRemoveReaction {
                message: payload.get("message").map(string).transpose()?.unwrap_or_default(),
                content: payload.get("content").map(string).transpose()?.unwrap_or_default(),
            })),
            _ => return Err("unknown conversation action".into()),
        }
    };
    Ok(v1::ConversationAction { action: Some(action) })
}

fn change_from_legacy(value: &Value) -> Result<v1::ThreadChange, String> {
    let change = if let Some(change) = value.as_str() {
        match change {
            "posted" => ThreadChangeCase::Posted(Box::default()),
            "edited" => ThreadChangeCase::Edited(Box::default()),
            "linked" => ThreadChangeCase::Linked(Box::default()),
            "deleted" => ThreadChangeCase::Deleted(Box::default()),
            "labels_changed" => ThreadChangeCase::LabelsChanged(Box::default()),
            "task_created" => ThreadChangeCase::TaskCreated(Box::default()),
            "task_attached" => ThreadChangeCase::TaskAttached(Box::default()),
            _ => return Err("unknown thread change".into()),
        }
    } else {
        let value = value.as_object().ok_or_else(|| "expected thread change".to_owned())?;
        let (kind, payload) = value.iter().next().ok_or_else(|| "empty thread change".to_owned())?;
        match kind.as_str() {
            "claim_attempt_closed" => ThreadChangeCase::ClaimAttemptClosed(Box::new(v1::ClaimAttemptClosed {
                request: string(&payload["request"])?,
                attempt: payload["attempt"].as_u64().ok_or("expected claim attempt")?,
            })),
            "graph_effect_closed" => ThreadChangeCase::GraphEffectClosed(Box::new(v1::GraphEffectClosed {
                proposal: string(&payload["proposal"])?,
            })),
            "collaboration" => ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
                action: conversation_action_from_legacy(payload)?.into(),
            })),
            "task" => ThreadChangeCase::Task(Box::new(v1::TaskChange {
                event: task_event_from_legacy(payload)?.into(),
            })),
            "connector_delivery" => ThreadChangeCase::ConnectorDelivery(Box::new(v1::ConnectorDeliveryChange {
                delivery: connector_delivery_from_legacy(payload)?.into(),
            })),
            _ => return Err("unknown thread change".into()),
        }
    };
    Ok(v1::ThreadChange { change: Some(change) })
}

fn receipt_from_legacy(value: &Value) -> Result<v1::Receipt, String> {
    let value = value.as_object().ok_or_else(|| "expected receipt".to_owned())?;
    Ok(v1::Receipt {
        key: value.get("key").map(string).transpose()?.unwrap_or_default(),
        actor_is_workload: value.get("actor_is_workload").and_then(Value::as_bool),
        fingerprint: value
            .get("fingerprint")
            .and_then(Value::as_array)
            .map(|bytes| bytes.iter().filter_map(Value::as_u64).map(|byte| byte as u8).collect())
            .unwrap_or_default(),
        message_id: value.get("message_id").map(string).transpose()?.unwrap_or_default(),
        revision: value.get("revision").and_then(Value::as_u64).unwrap_or_default(),
    })
}

pub fn from_legacy_event(value: &Value) -> Result<v1::ThreadEvent, String> {
    let value = value.as_object().ok_or_else(|| "expected thread event".to_owned())?;
    Ok(v1::ThreadEvent {
        thread_id: value.get("thread_id").map(string).transpose()?.unwrap_or_default(),
        channel: value.get("channel").map(string).transpose()?.unwrap_or_default(),
        actor: value.get("actor").map(string).transpose()?.unwrap_or_default(),
        actor_is_workload: value.get("actor_is_workload").and_then(Value::as_bool),
        actor_profile: match value.get("actor_profile") {
            None | Some(Value::Null) => Default::default(),
            Some(profile) => actor_profile_from_legacy(profile)?.into(),
        },
        sync_from: match value.get("sync_from") {
            None | Some(Value::Null) => Default::default(),
            Some(key) => v1::ConnectorKey { value: string(key)? }.into(),
        },
        connector_actor: match value.get("connector_actor") {
            None | Some(Value::Null) => Default::default(),
            Some(actor) => connector_actor_from_legacy(actor)?.into(),
        },
        change: match value.get("change") {
            None | Some(Value::Null) => Default::default(),
            Some(change) => change_from_legacy(change)?.into(),
        },
        message: match value.get("message") {
            None | Some(Value::Null) => Default::default(),
            Some(message) => message_from_legacy(message)?.into(),
        },
        root_labels: match value.get("root_labels") {
            None | Some(Value::Null) => Default::default(),
            Some(labels) => labels_from_legacy(labels)?.into(),
        },
        task: match value.get("task") {
            None | Some(Value::Null) => Default::default(),
            Some(task) => task_from_legacy(task)?.into(),
        },
        receipt: match value.get("receipt") {
            None | Some(Value::Null) => Default::default(),
            Some(receipt) => receipt_from_legacy(receipt)?.into(),
        },
    })
}

#[cfg(test)]
mod tests;
