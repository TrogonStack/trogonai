use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use serde_json::{Map, Value, json};
use trogonai_proto::board::threads::{
    ConnectorDeliveryActionCase, ConversationActionCase, TaskEventCase, TaskStatusCase, ThreadChangeCase, v1,
};

pub fn serialize<S>(event: &Box<v1::ThreadEvent>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    legacy_event(event).serialize(serializer)
}

pub fn deserialize<'de, D>(deserializer: D) -> Result<Box<v1::ThreadEvent>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    from_legacy_event(&value).map(Box::new).map_err(D::Error::custom)
}

fn object(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    Value::Object(map)
}

fn labels(labels: Option<&v1::Labels>) -> Value {
    labels.map_or_else(
        || json!({}),
        |labels| {
            Value::Object(
                labels
                    .entries
                    .iter()
                    .map(|entry| (entry.key.clone(), Value::String(entry.value.clone())))
                    .collect(),
            )
        },
    )
}

fn string_set(values: Option<&v1::StringSet>) -> Value {
    values.map_or_else(
        || json!([]),
        |values| Value::Array(values.values.iter().cloned().map(Value::String).collect()),
    )
}

fn actor_profile(profile: &v1::ActorProfile) -> Value {
    let mut value = Map::new();
    value.insert("name".into(), Value::String(profile.name.clone()));
    value.insert(
        "avatar".into(),
        profile
            .avatar
            .as_ref()
            .map_or(Value::Null, |avatar| Value::String(avatar.clone())),
    );
    if let Some(repository) = &profile.workflow_repository {
        value.insert("workflow_repository".into(), Value::String(repository.clone()));
    }
    if let Some(repository_id) = &profile.workflow_repository_id {
        value.insert("workflow_repository_id".into(), Value::String(repository_id.clone()));
    }
    Value::Object(value)
}

fn actor_kind(kind: v1::ConnectorActorKind) -> Value {
    Value::String(
        match kind {
            v1::ConnectorActorKind::Person => "person",
            v1::ConnectorActorKind::Bot => "bot",
            v1::ConnectorActorKind::Unspecified => "person",
        }
        .into(),
    )
}

fn connector_actor(actor: &v1::ConnectorActor) -> Value {
    object([
        ("handle", Value::String(actor.handle.clone())),
        ("profile", actor_profile(&actor.profile())),
        ("kind", actor_kind(actor.kind())),
    ])
}

fn connector_origin(origin: &v1::ConnectorOrigin) -> Value {
    let mut value = Map::new();
    if let Some(channel) = &origin.channel {
        value.insert("channel".into(), Value::String(channel.clone()));
    }
    value.insert("thread".into(), Value::String(origin.thread.clone()));
    value.insert("message".into(), Value::String(origin.message.clone()));
    value.insert(
        "subthread".into(),
        origin
            .subthread
            .as_ref()
            .map_or(Value::Null, |value| Value::String(value.clone())),
    );
    value.insert(
        "context".into(),
        origin
            .context
            .as_ref()
            .map_or(Value::Null, |value| Value::String(value.clone())),
    );
    Value::Object(value)
}

fn connector_link_file(file: &v1::ConnectorLinkFile) -> Value {
    object([
        ("name", Value::String(file.name.clone())),
        (
            "url",
            file.url.as_ref().map_or(Value::Null, |url| Value::String(url.clone())),
        ),
    ])
}

fn connector_link(link: &v1::ConnectorLink) -> Value {
    let snapshot = link.snapshot.as_option().map(|snapshot| {
        object([
            ("author", Value::String(snapshot.author.clone())),
            ("text", Value::String(snapshot.text.clone())),
            (
                "createdAt",
                snapshot
                    .created_at
                    .as_ref()
                    .map_or(Value::Null, |at| Value::String(at.clone())),
            ),
            (
                "files",
                Value::Array(snapshot.files.iter().map(connector_link_file).collect()),
            ),
        ])
    });
    object([
        ("url", Value::String(link.url.clone())),
        (
            "message",
            link.message
                .as_ref()
                .map_or(Value::Null, |message| Value::String(message.clone())),
        ),
        ("snapshot", snapshot.unwrap_or(Value::Null)),
        (
            "unavailable",
            link.unavailable
                .as_ref()
                .map_or(Value::Null, |reason| Value::String(reason.clone())),
        ),
    ])
}

fn mentioned_actors(actors: Option<&v1::MentionedActors>) -> Value {
    actors.map_or_else(
        || json!({}),
        |actors| {
            Value::Object(
                actors
                    .entries
                    .iter()
                    .filter_map(|entry| Some((entry.handle.clone(), connector_actor(entry.actor.as_option()?))))
                    .collect(),
            )
        },
    )
}

fn connector_import_metadata(metadata: &v1::ConnectorImportMetadata) -> Value {
    let mut value = Map::new();
    value.insert(
        "key".into(),
        metadata
            .key
            .as_option()
            .map_or(Value::Null, |key| Value::String(key.value.clone())),
    );
    if let Some(from) = metadata.from.as_option() {
        value.insert("from".into(), Value::String(from.value.clone()));
    }
    if let Some(origin) = metadata.origin.as_option() {
        value.insert("origin".into(), connector_origin(origin));
    }
    value.insert(
        "author".into(),
        metadata.author.as_option().map_or(Value::Null, connector_actor),
    );
    value.insert("mentioned".into(), mentioned_actors(metadata.mentioned.as_option()));
    if !metadata.links.is_empty() {
        value.insert(
            "links".into(),
            Value::Array(metadata.links.iter().map(connector_link).collect()),
        );
    }
    Value::Object(value)
}

fn slack_origin(origin: &v1::SlackImportOrigin) -> Value {
    object([
        ("channel", Value::String(origin.channel.clone())),
        ("thread", Value::String(origin.thread.clone())),
        ("message", Value::String(origin.message.clone())),
    ])
}

fn content(content: &v1::Content) -> Value {
    let mut value = Map::new();
    value.insert("markdown".into(), Value::String(content.markdown.clone()));
    value.insert(
        "blocks".into(),
        Value::Array(
            content
                .blocks
                .iter()
                .map(|block| {
                    object([
                        ("schema", Value::String(block.schema.clone())),
                        ("data", serde_json::from_str(&block.data_json).unwrap_or(Value::Null)),
                    ])
                })
                .collect(),
        ),
    );
    if !content.attachments.is_empty() {
        value.insert(
            "attachments".into(),
            Value::Array(
                content
                    .attachments
                    .iter()
                    .map(|attachment| {
                        object([
                            ("id", Value::String(attachment.id.clone())),
                            ("name", Value::String(attachment.name.clone())),
                            ("type", Value::String(attachment.content_type.clone())),
                            ("size", json!(attachment.size)),
                        ])
                    })
                    .collect(),
            ),
        );
    }
    Value::Object(value)
}

fn message(message: &v1::Message) -> Value {
    let mut value = Map::new();
    value.insert("id".into(), Value::String(message.id.clone()));
    value.insert("author".into(), Value::String(message.author.clone()));
    if let Some(no_sync) = message.no_sync {
        value.insert("no_sync".into(), Value::Bool(no_sync));
    }
    if let Some(origin) = message.slack_origin.as_option() {
        value.insert(
            "slack_origin".into(),
            object([
                ("key", Value::String(origin.key.clone())),
                ("origin", origin.origin.as_option().map_or(Value::Null, slack_origin)),
            ]),
        );
    }
    if let Some(metadata) = message.sync_import.as_option() {
        value.insert("sync_import".into(), connector_import_metadata(metadata));
    }
    let mentioned = mentioned_actors(message.mentioned_actors.as_option());
    if mentioned.as_object().is_some_and(|mentioned| !mentioned.is_empty()) {
        value.insert("mentioned_actors".into(), mentioned);
    }
    if !message.links.is_empty() {
        value.insert(
            "links".into(),
            Value::Array(message.links.iter().map(connector_link).collect()),
        );
    }
    if let Some(reply_to) = &message.reply_to {
        value.insert("reply_to".into(), Value::String(reply_to.clone()));
    }
    value.insert("revision".into(), json!(message.revision));
    value.insert(
        "content".into(),
        message.content.as_option().map_or(Value::Null, content),
    );
    value.insert("labels".into(), labels(message.labels.as_option()));
    value.insert("mentions".into(), string_set(message.mentions.as_option()));
    Value::Object(value)
}

fn work_disposition(disposition: v1::WorkDisposition) -> Value {
    Value::String(
        match disposition {
            v1::WorkDisposition::ExecutionCompleted => "execution_completed",
            v1::WorkDisposition::ReviewAccepted => "review_accepted",
            v1::WorkDisposition::ReviewClosed => "review_closed",
            v1::WorkDisposition::Failed => "failed",
            v1::WorkDisposition::Canceled => "canceled",
            v1::WorkDisposition::Unspecified => "execution_completed",
        }
        .into(),
    )
}

fn work_completion(completion: &v1::WorkCompletion) -> Value {
    object([
        ("actor", Value::String(completion.actor.clone())),
        ("workload", Value::Bool(completion.workload)),
        ("epoch", json!(completion.epoch)),
        (
            "disposition",
            work_disposition(completion.disposition.as_known().unwrap_or_default()),
        ),
    ])
}

fn lease(lease: &v1::Lease) -> Value {
    object([
        ("holder", Value::String(lease.holder.clone())),
        ("epoch", json!(lease.epoch)),
        ("expires_at_ms", json!(lease.expires_at_ms)),
    ])
}

fn task_status(status: &v1::TaskStatus) -> Value {
    let mut value = Map::new();
    match status.case() {
        Some(TaskStatusCase::Created(_)) => {
            value.insert("state".into(), Value::String("created".into()));
        }
        Some(TaskStatusCase::Ready(_)) => {
            value.insert("state".into(), Value::String("ready".into()));
        }
        Some(TaskStatusCase::Claimed(claimed)) => {
            value.insert("state".into(), Value::String("claimed".into()));
            value.insert("lease".into(), claimed.lease.as_option().map_or(Value::Null, lease));
        }
        Some(TaskStatusCase::Blocked(blocked)) => {
            value.insert("state".into(), Value::String("blocked".into()));
            value.insert("reason".into(), Value::String(blocked.reason.clone()));
        }
        Some(TaskStatusCase::Completed(_)) => {
            value.insert("state".into(), Value::String("completed".into()));
        }
        Some(TaskStatusCase::Failed(failed)) => {
            value.insert("state".into(), Value::String("failed".into()));
            value.insert("reason".into(), Value::String(failed.reason.clone()));
        }
        Some(TaskStatusCase::Canceled(_)) => {
            value.insert("state".into(), Value::String("canceled".into()));
        }
        None => {
            value.insert("state".into(), Value::String("created".into()));
        }
    }
    Value::Object(value)
}

fn task(task: &v1::Task) -> Value {
    let mut value = Map::new();
    if let Some(lease_is_workload) = task.lease_is_workload {
        value.insert("lease_is_workload".into(), Value::Bool(lease_is_workload));
    }
    if let Some(completion) = task.completion.as_option() {
        value.insert("completion".into(), work_completion(completion));
    }
    if let Some(fingerprint) = &task.claim_token_hash {
        value.insert(
            "claim_token_hash".into(),
            Value::Array(fingerprint.iter().map(|byte| json!(byte)).collect()),
        );
    }
    if let Some(result) = &task.result {
        value.insert("result".into(), Value::String(result.clone()));
    }
    if let Some(reason) = &task.cancel_reason {
        value.insert("cancel_reason".into(), Value::String(reason.clone()));
    }
    if let Some(kind) = &task.block_kind {
        value.insert("block_kind".into(), Value::String(kind.clone()));
    }
    value.insert("status".into(), task_status(task.status()));
    value.insert("attempts".into(), json!(task.attempts));
    value.insert("workload_only".into(), Value::Bool(task.workload_only));
    value.insert(
        "assignee".into(),
        task.assignee
            .as_ref()
            .map_or(Value::Null, |assignee| Value::String(assignee.clone())),
    );
    value.insert("needs".into(), string_set(task.needs.as_option()));
    value.insert("completed_needs".into(), string_set(task.completed_needs.as_option()));
    Value::Object(value)
}

fn task_event(event: &v1::TaskEvent) -> Value {
    let mut value = Map::new();
    match event.case() {
        Some(TaskEventCase::Ready(_)) => {
            value.insert("event".into(), Value::String("ready".into()));
        }
        Some(TaskEventCase::Claimed(claimed)) => {
            value.insert("event".into(), Value::String("claimed".into()));
            value.insert("lease".into(), claimed.lease.as_option().map_or(Value::Null, lease));
        }
        Some(TaskEventCase::Renewed(renewed)) => {
            value.insert("event".into(), Value::String("renewed".into()));
            value.insert("expires_at_ms".into(), json!(renewed.expires_at_ms));
        }
        Some(TaskEventCase::Released(_)) => {
            value.insert("event".into(), Value::String("released".into()));
        }
        Some(TaskEventCase::Completed(_)) => {
            value.insert("event".into(), Value::String("completed".into()));
        }
        Some(TaskEventCase::Failed(failed)) => {
            value.insert("event".into(), Value::String("failed".into()));
            value.insert("reason".into(), Value::String(failed.reason.clone()));
        }
        Some(TaskEventCase::Blocked(blocked)) => {
            value.insert("event".into(), Value::String("blocked".into()));
            value.insert("reason".into(), Value::String(blocked.reason.clone()));
        }
        Some(TaskEventCase::Unblocked(_)) => {
            value.insert("event".into(), Value::String("unblocked".into()));
        }
        Some(TaskEventCase::Canceled(_)) => {
            value.insert("event".into(), Value::String("canceled".into()));
        }
        Some(TaskEventCase::Reopened(_)) => {
            value.insert("event".into(), Value::String("reopened".into()));
        }
        Some(TaskEventCase::Assigned(assigned)) => {
            value.insert("event".into(), Value::String("assigned".into()));
            value.insert(
                "assignee".into(),
                assigned
                    .assignee
                    .as_ref()
                    .map_or(Value::Null, |assignee| Value::String(assignee.clone())),
            );
        }
        Some(TaskEventCase::NeedsChanged(changed)) => {
            value.insert("event".into(), Value::String("needs_changed".into()));
            value.insert("needs".into(), string_set(changed.needs.as_option()));
            value.insert("completed".into(), string_set(changed.completed.as_option()));
        }
        Some(TaskEventCase::Expired(_)) => {
            value.insert("event".into(), Value::String("expired".into()));
        }
        None => {}
    }
    Value::Object(value)
}

fn connector_files(files: &v1::ConnectorFiles) -> Value {
    let mut value = Map::new();
    match files.status.as_known().unwrap_or_default() {
        v1::connector_files::Status::Unspecified => {
            value.insert("status".into(), Value::String("unspecified".into()));
        }
        v1::connector_files::Status::Refused => {
            value.insert("status".into(), Value::String("refused".into()));
        }
        v1::connector_files::Status::Sent => {
            value.insert("status".into(), Value::String("sent".into()));
            value.insert(
                "ids".into(),
                Value::Array(files.ids.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    Value::Object(value)
}

fn connector_copy(copy: &v1::ConnectorCopy) -> Value {
    object([
        (
            "thread",
            copy.thread
                .as_option()
                .map_or(Value::Null, |thread| Value::String(thread.value.clone())),
        ),
        ("message", Value::String(copy.message.clone())),
    ])
}

fn connector_delivery(delivery: &v1::ConnectorDelivery) -> Value {
    let mut value = Map::new();
    value.insert(
        "owner".into(),
        delivery
            .owner
            .as_option()
            .map_or(Value::Null, |owner| Value::String(owner.value.clone())),
    );
    value.insert(
        "target".into(),
        delivery
            .target
            .as_option()
            .map_or(Value::Null, |target| Value::String(target.value.clone())),
    );
    match delivery.action() {
        Some(ConnectorDeliveryActionCase::Thread(thread)) => {
            value.insert("kind".into(), Value::String("thread".into()));
            value.insert(
                "target_kind".into(),
                Value::String(
                    match thread.target_kind.as_known().unwrap_or_default() {
                        v1::ConnectorTargetKind::Channel => "channel",
                        v1::ConnectorTargetKind::Thread => "thread",
                        v1::ConnectorTargetKind::Unspecified => "channel",
                    }
                    .into(),
                ),
            );
            value.insert(
                "cause".into(),
                Value::String(
                    match thread.cause.as_known().unwrap_or_default() {
                        v1::ConnectorSyncCause::Config => "config",
                        v1::ConnectorSyncCause::Request => "request",
                        v1::ConnectorSyncCause::Unspecified => "config",
                    }
                    .into(),
                ),
            );
        }
        Some(ConnectorDeliveryActionCase::Message(message)) => {
            value.insert("kind".into(), Value::String("message".into()));
            value.insert(
                "external".into(),
                message.external.as_option().map_or(Value::Null, connector_copy),
            );
            value.insert(
                "files".into(),
                message
                    .files
                    .as_option()
                    .map_or_else(|| connector_files(&v1::ConnectorFiles::default()), connector_files),
            );
        }
        Some(ConnectorDeliveryActionCase::Files(files)) => {
            value.insert("kind".into(), Value::String("files".into()));
            value.insert(
                "files".into(),
                files
                    .files
                    .as_option()
                    .map_or_else(|| connector_files(&v1::ConnectorFiles::default()), connector_files),
            );
        }
        Some(ConnectorDeliveryActionCase::Failed(failed)) => {
            value.insert("kind".into(), Value::String("failed".into()));
            value.insert("error".into(), Value::String(failed.error.clone()));
        }
        None => {}
    }
    Value::Object(value)
}

fn conversation_action(action: &v1::ConversationAction) -> Value {
    match action.action.as_ref() {
        Some(ConversationActionCase::Lock(lock)) => object([(
            "lock",
            object([(
                "reason",
                lock.reason
                    .as_ref()
                    .map_or(Value::Null, |reason| Value::String(reason.clone())),
            )]),
        )]),
        Some(ConversationActionCase::Unlock(_)) => Value::String("unlock".into()),
        Some(ConversationActionCase::Pin(pin)) => {
            object([("pin", object([("message", Value::String(pin.message.clone()))]))])
        }
        Some(ConversationActionCase::Unpin(unpin)) => {
            object([("unpin", object([("message", Value::String(unpin.message.clone()))]))])
        }
        Some(ConversationActionCase::AddReaction(reaction)) => object([(
            "add_reaction",
            object([
                ("message", Value::String(reaction.message.clone())),
                ("content", Value::String(reaction.content.clone())),
            ]),
        )]),
        Some(ConversationActionCase::RemoveReaction(reaction)) => object([(
            "remove_reaction",
            object([
                ("message", Value::String(reaction.message.clone())),
                ("content", Value::String(reaction.content.clone())),
            ]),
        )]),
        None => Value::Null,
    }
}

fn change(change: Option<&v1::ThreadChange>) -> Value {
    match change.and_then(v1::ThreadChange::case) {
        Some(ThreadChangeCase::Posted(_)) => Value::String("posted".into()),
        Some(ThreadChangeCase::Edited(_)) => Value::String("edited".into()),
        Some(ThreadChangeCase::Linked(_)) => Value::String("linked".into()),
        Some(ThreadChangeCase::Deleted(_)) => Value::String("deleted".into()),
        Some(ThreadChangeCase::LabelsChanged(_)) => Value::String("labels_changed".into()),
        Some(ThreadChangeCase::TaskCreated(_)) => Value::String("task_created".into()),
        Some(ThreadChangeCase::TaskAttached(_)) => Value::String("task_attached".into()),
        Some(ThreadChangeCase::Collaboration(collaboration)) => object([(
            "collaboration",
            collaboration
                .action
                .as_option()
                .map_or(Value::Null, conversation_action),
        )]),
        Some(ThreadChangeCase::Task(task)) => {
            object([("task", task.event.as_option().map_or(Value::Null, task_event))])
        }
        Some(ThreadChangeCase::ConnectorDelivery(delivery)) => object([(
            "connector_delivery",
            delivery.delivery.as_option().map_or(Value::Null, connector_delivery),
        )]),
        None => Value::Null,
    }
}

fn receipt(receipt: &v1::Receipt) -> Value {
    let mut value = Map::new();
    value.insert("key".into(), Value::String(receipt.key.clone()));
    if let Some(actor_is_workload) = receipt.actor_is_workload {
        value.insert("actor_is_workload".into(), Value::Bool(actor_is_workload));
    }
    value.insert(
        "fingerprint".into(),
        Value::Array(receipt.fingerprint.iter().map(|byte| json!(byte)).collect()),
    );
    value.insert("message_id".into(), Value::String(receipt.message_id.clone()));
    value.insert("revision".into(), json!(receipt.revision));
    Value::Object(value)
}

fn legacy_event(event: &v1::ThreadEvent) -> Value {
    let mut value = Map::new();
    value.insert("thread_id".into(), Value::String(event.thread_id.clone()));
    value.insert("channel".into(), Value::String(event.channel.clone()));
    value.insert("actor".into(), Value::String(event.actor.clone()));
    if let Some(actor_is_workload) = event.actor_is_workload {
        value.insert("actor_is_workload".into(), Value::Bool(actor_is_workload));
    }
    if let Some(profile) = event.actor_profile.as_option() {
        value.insert("actor_profile".into(), actor_profile(profile));
    }
    if let Some(sync_from) = event.sync_from.as_option() {
        value.insert("sync_from".into(), Value::String(sync_from.value.clone()));
    }
    if let Some(connector_actor) = event.connector_actor.as_option() {
        value.insert("connector_actor".into(), self::connector_actor(connector_actor));
    }
    value.insert("change".into(), change(event.change.as_option()));
    value.insert("message".into(), event.message.as_option().map_or(Value::Null, message));
    value.insert("root_labels".into(), labels(event.root_labels.as_option()));
    value.insert("task".into(), event.task.as_option().map_or(Value::Null, task));
    value.insert("receipt".into(), event.receipt.as_option().map_or(Value::Null, receipt));
    Value::Object(value)
}

fn string(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "expected string".into())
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
        epoch: value.get("epoch").and_then(Value::as_u64).unwrap_or_default(),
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
        Some("expired") => TaskEventCase::Expired(Box::default()),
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
    let action = match value.get("kind").and_then(Value::as_str) {
        Some("thread") => ConnectorDeliveryActionCase::Thread(Box::new(v1::ConnectorThreadDelivery {
            target_kind: match value.get("target_kind").and_then(Value::as_str) {
                Some("thread") => v1::ConnectorTargetKind::Thread,
                _ => v1::ConnectorTargetKind::Channel,
            }
            .into(),
            cause: match value.get("cause").and_then(Value::as_str) {
                Some("request") => v1::ConnectorSyncCause::Request,
                _ => v1::ConnectorSyncCause::Config,
            }
            .into(),
        })),
        Some("message") => ConnectorDeliveryActionCase::Message(Box::new(v1::ConnectorMessageDelivery {
            external: value
                .get("external")
                .map(connector_copy_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
            files: value
                .get("files")
                .map(connector_files_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some("files") => ConnectorDeliveryActionCase::Files(Box::new(v1::ConnectorFilesDelivery {
            files: value
                .get("files")
                .map(connector_files_from_legacy)
                .transpose()?
                .unwrap_or_default()
                .into(),
        })),
        Some("failed") => ConnectorDeliveryActionCase::Failed(Box::new(v1::ConnectorFailedDelivery {
            error: value.get("error").map(string).transpose()?.unwrap_or_default(),
        })),
        _ => return Err("unknown connector delivery kind".into()),
    };
    Ok(v1::ConnectorDelivery {
        owner: trogonai_proto::board::v1::PrincipalId {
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

fn from_legacy_event(value: &Value) -> Result<v1::ThreadEvent, String> {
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
mod tests {
    use std::collections::BTreeSet;

    use board_domain::task::{TaskCommand, TaskExt};
    use serde_json::{Value, json};

    use super::*;
    use crate::feed::FeedPayload;

    fn message() -> v1::Message {
        v1::Message {
            id: "msg-1".into(),
            author: "ada".into(),
            no_sync: Some(false),
            revision: 1,
            content: v1::Content {
                markdown: "hello".into(),
                blocks: Vec::new(),
                attachments: Vec::new(),
            }
            .into(),
            labels: v1::Labels {
                entries: vec![v1::Label {
                    key: "project".into(),
                    value: "board".into(),
                }],
            }
            .into(),
            mentions: v1::StringSet {
                values: vec!["grace".into()],
            }
            .into(),
            ..Default::default()
        }
    }

    fn event(change: v1::ThreadChange, task: Option<v1::Task>) -> v1::ThreadEvent {
        v1::ThreadEvent {
            thread_id: "thr-1".into(),
            channel: "dev".into(),
            actor: "ada".into(),
            actor_is_workload: Some(false),
            actor_profile: v1::ActorProfile {
                name: "Ada".into(),
                avatar: None,
                workflow_repository: None,
                workflow_repository_id: None,
            }
            .into(),
            change: change.into(),
            message: message().into(),
            root_labels: v1::Labels {
                entries: vec![v1::Label {
                    key: "root".into(),
                    value: "yes".into(),
                }],
            }
            .into(),
            task: task.into(),
            ..Default::default()
        }
    }

    fn claimed_task() -> (v1::Task, v1::TaskEvent) {
        let mut task = v1::Task::create(BTreeSet::new());
        let events = task.decide(&TaskCommand::Claim { lease_ms: 5000 }, "ada", 10).unwrap();
        task.apply(&events[0]);
        (task, events[0].clone())
    }

    fn assert_old_shape(event: v1::ThreadEvent, expected: &str) {
        let expected: Value = serde_json::from_str(expected).unwrap();
        let payload = FeedPayload::Thread(Box::new(event));
        let encoded = serde_json::to_value(&payload).unwrap();
        assert_eq!(encoded, json!({"aggregate": "thread", "event": expected}));

        let decoded: FeedPayload = serde_json::from_value(encoded).unwrap();
        let FeedPayload::Thread(decoded) = decoded else {
            panic!("expected thread payload");
        };
        assert_eq!(
            serde_json::to_value(FeedPayload::Thread(decoded)).unwrap()["event"],
            expected
        );
    }

    #[test]
    fn posted_matches_pre_migration_shape() {
        assert_old_shape(
            event(
                v1::ThreadChange {
                    change: Some(ThreadChangeCase::Posted(Box::default())),
                },
                None,
            ),
            r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":"posted","message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
        );
    }

    #[test]
    fn task_created_matches_pre_migration_shape() {
        let (task, _) = claimed_task();
        assert_old_shape(
            event(
                v1::ThreadChange {
                    change: Some(ThreadChangeCase::TaskCreated(Box::default())),
                },
                Some(task),
            ),
            r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":"task_created","message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":{"status":{"state":"claimed","lease":{"holder":"ada","epoch":1,"expires_at_ms":5010}},"attempts":1,"workload_only":false,"assignee":null,"needs":[],"completed_needs":[]},"receipt":null}"#,
        );
    }

    #[test]
    fn task_claimed_matches_pre_migration_shape() {
        let (task, claimed) = claimed_task();
        assert_old_shape(
            event(
                v1::ThreadChange {
                    change: Some(ThreadChangeCase::Task(Box::new(v1::TaskChange {
                        event: claimed.into(),
                    }))),
                },
                Some(task),
            ),
            r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"task":{"event":"claimed","lease":{"holder":"ada","epoch":1,"expires_at_ms":5010}}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":{"status":{"state":"claimed","lease":{"holder":"ada","epoch":1,"expires_at_ms":5010}},"attempts":1,"workload_only":false,"assignee":null,"needs":[],"completed_needs":[]},"receipt":null}"#,
        );
    }

    #[test]
    fn collaboration_matches_pre_migration_shape() {
        assert_old_shape(
            event(
                v1::ThreadChange {
                    change: Some(ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
                        action: v1::ConversationAction {
                            action: Some(ConversationActionCase::AddReaction(Box::new(
                                v1::ConversationAddReaction {
                                    message: "msg-1".into(),
                                    content: "+1".into(),
                                },
                            ))),
                        }
                        .into(),
                    }))),
                },
                None,
            ),
            r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"collaboration":{"add_reaction":{"message":"msg-1","content":"+1"}}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
        );
    }

    #[test]
    fn lock_matches_pre_migration_shape() {
        assert_old_shape(
            event(
                v1::ThreadChange {
                    change: Some(ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
                        action: v1::ConversationAction {
                            action: Some(ConversationActionCase::Lock(Box::new(v1::ConversationLock {
                                reason: Some("ship".into()),
                            }))),
                        }
                        .into(),
                    }))),
                },
                None,
            ),
            r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"collaboration":{"lock":{"reason":"ship"}}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
        );
    }

    #[test]
    fn ready_task_event_matches_pre_migration_shape() {
        assert_old_shape(
            event(
                v1::ThreadChange {
                    change: Some(ThreadChangeCase::Task(Box::new(v1::TaskChange {
                        event: v1::TaskEvent {
                            event: Some(TaskEventCase::Ready(Box::default())),
                        }
                        .into(),
                    }))),
                },
                None,
            ),
            r#"{"thread_id":"thr-1","channel":"dev","actor":"ada","actor_is_workload":false,"actor_profile":{"name":"Ada","avatar":null},"change":{"task":{"event":"ready"}},"message":{"id":"msg-1","author":"ada","no_sync":false,"revision":1,"content":{"markdown":"hello","blocks":[]},"labels":{"project":"board"},"mentions":["grace"]},"root_labels":{"root":"yes"},"task":null,"receipt":null}"#,
        );
    }
}
