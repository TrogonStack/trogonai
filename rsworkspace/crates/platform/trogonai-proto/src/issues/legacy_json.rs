use super::{IssueBookEventCase, v1};
use crate::r#gen::trogonai::board::board::v1 as board_v1;
use records::*;
mod records;
use v1::__buffa::oneof::close_reason::Reason as CloseReasonKind;
use v1::__buffa::oneof::definition::Definition as ProtoDefinition;
use v1::__buffa::oneof::field_rule::Rule as FieldRuleKind;
use v1::__buffa::oneof::field_value::Value as FieldValueKind;
use v1::__buffa::oneof::issue_status::Status as IssueStatusKind;
use v1::__buffa::oneof::suggestion_action::Action as ProtoAction;

fn channel_to_proto(value: &str) -> board_v1::ChannelPath {
    board_v1::ChannelPath {
        value: value.to_owned(),
    }
}

fn principal_to_proto(value: &Principal) -> board_v1::Principal {
    let kind = match value {
        Principal::Person(id) => board_v1::__buffa::oneof::principal::Kind::Person(Box::new(board_v1::PrincipalId {
            value: id.as_str().to_owned(),
        })),
        Principal::Workload(id) => {
            board_v1::__buffa::oneof::principal::Kind::Workload(Box::new(board_v1::PrincipalId {
                value: id.as_str().to_owned(),
            }))
        }
    };
    board_v1::Principal { kind: Some(kind) }
}

fn field_value_to_proto(value: &FieldValue) -> v1::FieldValue {
    let value = match value {
        FieldValue::Text(text) => FieldValueKind::Text(text.clone()),
        FieldValue::Number(number) => FieldValueKind::Number(*number),
        FieldValue::Date(date) => FieldValueKind::Date(date.clone()),
        FieldValue::SingleSelect(option) => FieldValueKind::SingleSelect(option.clone()),
        FieldValue::MultiSelect(values) => FieldValueKind::MultiSelect(Box::new(v1::StringList {
            values: values.iter().cloned().collect(),
        })),
    };
    v1::FieldValue { value: Some(value) }
}

fn status_to_proto(value: &IssueStatus) -> v1::IssueStatus {
    let status = match value {
        IssueStatus::Backlog => IssueStatusKind::Backlog(Box::default()),
        IssueStatus::Todo => IssueStatusKind::Todo(Box::default()),
        IssueStatus::InProgress => IssueStatusKind::InProgress(Box::default()),
        IssueStatus::InReview => IssueStatusKind::InReview(Box::default()),
        IssueStatus::Done => IssueStatusKind::Done(Box::default()),
        IssueStatus::NotPlanned => IssueStatusKind::NotPlanned(Box::default()),
        IssueStatus::Duplicate { canonical } => IssueStatusKind::Duplicate(Box::new(v1::issue_status::Duplicate {
            canonical: canonical.clone(),
        })),
    };
    v1::IssueStatus { status: Some(status) }
}

fn attachment_to_proto(value: &Attachment) -> v1::Attachment {
    v1::Attachment {
        number: value.number,
        name: value.name.clone(),
        size: value.size,
    }
}

fn assignments_to_proto(value: &Assignments) -> v1::Assignments {
    v1::Assignments {
        issue_type: value.issue_type.clone(),
        fields: value
            .fields
            .iter()
            .map(|(name, value)| v1::FieldEntry {
                name: name.clone(),
                value: field_value_to_proto(value).into(),
            })
            .collect(),
    }
}

fn issue_data_to_proto(value: &NewIssue) -> v1::IssueData {
    v1::IssueData {
        tenant: assignments_to_proto(&value.tenant).into(),
        channel: channel_to_proto(&value.channel).into(),
        title: value.title.clone(),
        body: value.body.clone(),
        status: status_to_proto(&value.status).into(),
        assignees: value.assignees.iter().cloned().collect(),
        labels: value.labels.iter().cloned().collect(),
        issue_type: value.issue_type.clone(),
        milestone: value.milestone.clone(),
        fields: value
            .fields
            .iter()
            .map(|(name, value)| v1::FieldEntry {
                name: name.clone(),
                value: field_value_to_proto(value).into(),
            })
            .collect(),
    }
}

fn issue_to_proto(value: &Issue) -> v1::Issue {
    v1::Issue {
        silent_mentions: value.silent_mentions.iter().cloned().collect(),
        attachments: value.attachments.iter().map(attachment_to_proto).collect(),
        attachment_origin: value.attachment_origin.clone(),
        id: value.id.clone(),
        number: value.number,
        revision: value.revision,
        pinned: value.pinned,
        author: value.author.clone(),
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        reopened_at_ms: value.reopened_at_ms,
        data: issue_data_to_proto(&value.data).into(),
    }
}

fn status_descriptor_to_proto(value: &StatusDescriptor) -> v1::StatusDescriptor {
    v1::StatusDescriptor {
        id: value.id,
        name: value.name.clone(),
        category: value.category.clone(),
    }
}

fn status_change_to_proto(value: &StatusChange) -> v1::StatusChange {
    v1::StatusChange {
        from: value.from.as_ref().map(status_descriptor_to_proto).into(),
        to: status_descriptor_to_proto(&value.to).into(),
        previous_state: value.previous_state.clone(),
        previous_state_reason: value
            .previous_state_reason
            .as_ref()
            .map(|reason| v1::PreviousReason {
                from: reason.from.clone(),
            })
            .into(),
    }
}

fn duplicate_change_to_proto(value: &DuplicateChange) -> v1::DuplicateChange {
    v1::DuplicateChange {
        previous: value.previous.clone(),
        current: value.current.clone(),
    }
}

fn upload_to_proto(value: &Upload) -> v1::Upload {
    v1::Upload {
        name: value.name.clone(),
        content: value.content.clone(),
    }
}

fn receipt_to_proto(value: &Receipt) -> v1::Receipt {
    v1::Receipt {
        key: value.key.clone(),
        fingerprint: value.fingerprint.to_vec(),
    }
}

fn work_kind_to_proto(value: WorkKind) -> v1::WorkKind {
    match value {
        WorkKind::Execution => v1::WorkKind::Execution,
        WorkKind::Review => v1::WorkKind::Review,
    }
}

fn work_state_to_proto(value: WorkState) -> v1::WorkState {
    match value {
        WorkState::Active => v1::WorkState::Active,
        WorkState::Completed => v1::WorkState::Completed,
        WorkState::Accepted => v1::WorkState::Accepted,
        WorkState::Closed => v1::WorkState::Closed,
        WorkState::Failed => v1::WorkState::Failed,
        WorkState::Canceled => v1::WorkState::Canceled,
        WorkState::Superseded => v1::WorkState::Superseded,
    }
}

fn linked_work_to_proto(value: &LinkedWork) -> v1::LinkedWork {
    v1::LinkedWork {
        issue_id: value.issue_id.clone(),
        task_id: value.task_id.clone(),
        kind: work_kind_to_proto(value.kind).into(),
        closes_issue: value.closes_issue,
        assignee: principal_to_proto(&value.assignee).into(),
        assignee_actor: value.assignee_actor.clone(),
        state: work_state_to_proto(value.state).into(),
        requested_by: value.requested_by.clone(),
        issue_revision: value.issue_revision,
        completed_epoch: value.completed_epoch,
    }
}

fn location_to_proto(value: &IssueLocation) -> v1::IssueLocation {
    v1::IssueLocation {
        board: value.board.clone(),
        id: value.id.clone(),
        number: value.number,
    }
}

fn transfer_receipt_to_proto(value: &TransferReceipt, transfer_id: String) -> v1::TransferReceipt {
    v1::TransferReceipt {
        transfer_id,
        source: location_to_proto(&value.source).into(),
        destination: location_to_proto(&value.destination).into(),
        revision: value.revision,
    }
}

fn transfer_to_proto(value: &Transfer) -> v1::Transfer {
    v1::Transfer {
        receipt: transfer_receipt_to_proto(&value.receipt, transfer_id(value)).into(),
        home: value.home.clone(),
        home_number: value.home_number,
        channel: channel_to_proto(&value.channel).into(),
        actor: value.actor.clone(),
        key: value.key.clone(),
        expected: value.expected,
    }
}

fn definition_to_proto(value: &Definition) -> v1::Definition {
    let definition = match value {
        Definition::Label { color } => ProtoDefinition::Label(Box::new(v1::LabelDefinition { color: color.clone() })),
        Definition::IssueType { color } => {
            ProtoDefinition::IssueType(Box::new(v1::IssueTypeDefinition { color: color.clone() }))
        }
        Definition::Milestone { closed, due_on } => ProtoDefinition::Milestone(Box::new(v1::MilestoneDefinition {
            closed: *closed,
            due_on: due_on.clone(),
        })),
        Definition::Field(rule) => ProtoDefinition::Field(Box::new(v1::FieldDefinition {
            rule: field_rule_to_proto(rule).into(),
        })),
    };
    v1::Definition {
        definition: Some(definition),
    }
}

fn field_rule_to_proto(value: &FieldRule) -> v1::FieldRule {
    let rule = match value {
        FieldRule::Text { max_length } => FieldRuleKind::Text(Box::new(v1::TextRule {
            max_length: *max_length,
        })),
        FieldRule::Number { minimum, maximum } => FieldRuleKind::Number(Box::new(v1::NumberRule {
            minimum: *minimum,
            maximum: *maximum,
        })),
        FieldRule::Date => FieldRuleKind::Date(Box::default()),
        FieldRule::SingleSelect { options } => FieldRuleKind::SingleSelect(Box::new(v1::OptionsRule {
            options: options.clone(),
        })),
        FieldRule::MultiSelect { options } => FieldRuleKind::MultiSelect(Box::new(v1::OptionsRule {
            options: options.clone(),
        })),
    };
    v1::FieldRule { rule: Some(rule) }
}

fn catalog_entry_to_proto(value: &CatalogEntry) -> v1::CatalogEntry {
    v1::CatalogEntry {
        id: value.id.clone(),
        name: value.name.clone(),
        description: value.description.clone(),
        definition: definition_to_proto(&value.definition).into(),
        revision: value.revision,
    }
}

fn suggestion_state_to_proto(value: State) -> v1::SuggestionState {
    match value {
        State::Pending => v1::SuggestionState::Pending,
        State::Approved => v1::SuggestionState::Approved,
        State::Applied => v1::SuggestionState::Applied,
        State::Dismissed => v1::SuggestionState::Dismissed,
        State::Replaced => v1::SuggestionState::Replaced,
        State::Invalidated => v1::SuggestionState::Invalidated,
    }
}

fn confidence_to_proto(value: Confidence) -> v1::SuggestionConfidence {
    match value {
        Confidence::Low => v1::SuggestionConfidence::Low,
        Confidence::Medium => v1::SuggestionConfidence::Medium,
        Confidence::High => v1::SuggestionConfidence::High,
    }
}

fn close_reason_to_proto(value: &CloseReason) -> v1::CloseReason {
    let reason = match value {
        CloseReason::Completed => CloseReasonKind::Completed(Box::default()),
        CloseReason::NotPlanned => CloseReasonKind::NotPlanned(Box::default()),
        CloseReason::Duplicate(id) => CloseReasonKind::Duplicate(id.clone()),
    };
    v1::CloseReason { reason: Some(reason) }
}

fn action_to_proto(value: &Action) -> v1::SuggestionAction {
    let action = match value {
        Action::SetType(name) => ProtoAction::SetType(Box::new(v1::suggestion_action::SetType { name: name.clone() })),
        Action::AddLabel(label) => {
            ProtoAction::AddLabel(Box::new(v1::suggestion_action::AddLabel { label: label.clone() }))
        }
        Action::AddField { name, value } => ProtoAction::AddField(Box::new(v1::suggestion_action::AddField {
            name: name.clone(),
            value: field_value_to_proto(value).into(),
        })),
        Action::AddAssignee(id) => {
            ProtoAction::AddAssignee(Box::new(v1::suggestion_action::AddAssignee { id: id.clone() }))
        }
        Action::CloseIssue(reason) => ProtoAction::CloseIssue(Box::new(v1::suggestion_action::CloseIssue {
            reason: close_reason_to_proto(reason).into(),
        })),
    };
    v1::SuggestionAction { action: Some(action) }
}

fn proposal_to_proto(value: &Proposal) -> v1::Proposal {
    v1::Proposal {
        action: action_to_proto(&value.action).into(),
        confidence: value.confidence.map(confidence_to_proto).map(Into::into),
        rationale: value.rationale.clone(),
    }
}

fn suggestion_to_proto(value: &Suggestion) -> v1::Suggestion {
    v1::Suggestion {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        actor_id: value.actor_id.clone(),
        proposal: proposal_to_proto(&value.proposal).into(),
        created_at_ms: value.created_at_ms,
        state: suggestion_state_to_proto(value.state).into(),
        resolved_by: value.resolved_by.clone(),
        resolved_at_ms: value.resolved_at_ms,
        issue_event_revision: value.issue_event_revision,
    }
}

fn suggestion_event_to_proto(value: &SuggestionEvent) -> v1::SuggestionEvent {
    v1::SuggestionEvent {
        suggestion: suggestion_to_proto(&value.suggestion).into(),
        receipt: value.receipt.as_ref().map(receipt_to_proto).into(),
    }
}

fn transferred_suggestion_to_proto(value: &TransferredSuggestion) -> v1::TransferredSuggestion {
    v1::TransferredSuggestion {
        suggestion: suggestion_to_proto(&value.item).into(),
        retry: value
            .retry
            .as_ref()
            .map(|(actor, receipt)| v1::SuggestionRetry {
                actor: actor.clone(),
                receipt: receipt_to_proto(receipt).into(),
            })
            .into(),
    }
}

fn deleted_issue_to_proto(value: &DeletedIssue) -> v1::DeletedIssue {
    v1::DeletedIssue {
        id: value.id.clone(),
        number: value.number,
        revision: value.revision,
        channel: channel_to_proto(&value.channel).into(),
        actor: value.actor.clone(),
        principal: principal_to_proto(&value.principal).into(),
        deleted_at_ms: value.deleted_at_ms,
    }
}

fn issue_mutation_to_proto(event: &IssueEvent) -> v1::IssueMutation {
    v1::IssueMutation {
        status_change: event.status_change.as_ref().map(status_change_to_proto).into(),
        work: event.work.as_deref().map(linked_work_to_proto).into(),
        approval: event.approval.as_deref().map(suggestion_event_to_proto).into(),
        duplicate_change: event.duplicate_change.as_ref().map(duplicate_change_to_proto).into(),
        uploads: event.uploads.iter().map(upload_to_proto).collect(),
        issue: issue_to_proto(&event.issue).into(),
        actor: event.actor.clone(),
        receipt: event.receipt.as_ref().map(receipt_to_proto).into(),
    }
}
fn transfer_id(value: &Transfer) -> String {
    super::transfer_identity_digest(
        &value.receipt.source.board,
        &value.receipt.source.id,
        value.receipt.source.number,
        &value.receipt.destination.board,
        &value.actor,
        &value.key,
        value.expected,
    )
}

pub(super) fn decode(tag: &str, bytes: &[u8]) -> Result<Option<v1::IssueBookEvent>, serde_json::Error> {
    let case = match tag {
        "issue.created" | "issue.updated" | "issue.closed" | "issue.reopened" | "issue.status_changed" => {
            let record: IssueEvent = serde_json::from_slice(bytes)?;
            let event = issue_mutation_to_proto(&record).into();
            match record.kind {
                Kind::Created => IssueBookEventCase::Created(Box::new(v1::IssueCreated {
                    event,
                    root_attempt_id: None,
                })),
                Kind::Updated => IssueBookEventCase::Updated(Box::new(v1::IssueUpdated { event })),
                Kind::Closed => IssueBookEventCase::Closed(Box::new(v1::IssueClosed { event })),
                Kind::Reopened => IssueBookEventCase::Reopened(Box::new(v1::IssueReopened { event })),
                Kind::StatusChanged => IssueBookEventCase::StatusChanged(Box::new(v1::IssueStatusChanged { event })),
            }
        }
        "issue.deleted" => IssueBookEventCase::Deleted(Box::new(v1::IssueDeleted {
            deleted: deleted_issue_to_proto(&serde_json::from_slice(bytes)?).into(),
        })),
        "issue.suggestion_changed" => IssueBookEventCase::SuggestionChanged(Box::new(v1::SuggestionChanged {
            event: suggestion_event_to_proto(&serde_json::from_slice(bytes)?).into(),
        })),
        "issue.suggestion_transferred" | "issue.transferred_in" | "issue.transferred_out" => {
            match serde_json::from_slice::<TransferEvent>(bytes)? {
                TransferEvent::Suggestion(record) => {
                    IssueBookEventCase::SuggestionTransferred(Box::new(v1::SuggestionTransferred {
                        suggestion: transferred_suggestion_to_proto(&record).into(),
                    }))
                }
                TransferEvent::Departed(record) => {
                    IssueBookEventCase::TransferredOut(Box::new(v1::IssueTransferredOut {
                        legacy_atomic: true,
                        transfer: transfer_to_proto(&record).into(),
                    }))
                }
                TransferEvent::Arrived { transfer, issue } => {
                    IssueBookEventCase::TransferredIn(Box::new(v1::IssueTransferredIn {
                        legacy_atomic: true,
                        transfer: transfer_to_proto(&transfer).into(),
                        issue: issue_to_proto(&issue).into(),
                    }))
                }
            }
        }
        "issue.metadata_changed" => {
            let record: CatalogEvent = serde_json::from_slice(bytes)?;
            IssueBookEventCase::MetadataChanged(Box::new(v1::IssueMetadataChanged {
                event: v1::CatalogEvent {
                    actor: record.actor,
                    id: record.id,
                    revision: record.revision,
                    at_ms: record.at_ms,
                    entry: record.entry.as_ref().map(catalog_entry_to_proto).into(),
                }
                .into(),
            }))
        }
        _ => return Ok(None),
    };
    Ok(Some(v1::IssueBookEvent { event: Some(case) }))
}

pub fn decode_legacy_owner(bytes: &[u8]) -> Result<v1::Transfer, serde_json::Error> {
    serde_json::from_slice(bytes).map(|record| transfer_to_proto(&record))
}

pub fn decode_legacy_tombstone(bytes: &[u8]) -> Result<v1::DeletedIssue, serde_json::Error> {
    serde_json::from_slice(bytes).map(|record| deleted_issue_to_proto(&record))
}
