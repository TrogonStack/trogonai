pub(super) mod triage;

use super::*;
use board_domain::{
    Assignments,
    issue_catalog::FieldRule,
    issue_status::{PreviousReason, StatusChange, StatusDescriptor, StatusStepDescriptor},
    workflow_step::WorkflowStepId,
};
use board_v1::__buffa::oneof::principal::Kind as PrincipalKind;
use buffa::Message;
use trogon_decider::{EventEncode, Evolve, StateSnapshot, Terminal};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::v1 as board_v1;
use trogonai_proto::issues::state_v1::issue_root_attempt_entry::Phase;
use trogonai_proto::issues::{IssueBookEventCase, IssueBookStateSnapshotPayloadError, state_v1, v1};
use v1::__buffa::oneof::close_reason::Reason as CloseReasonKind;
use v1::__buffa::oneof::definition::Definition as ProtoDefinition;
use v1::__buffa::oneof::field_rule::Rule as FieldRuleKind;
use v1::__buffa::oneof::field_value::Value as FieldValueKind;
use v1::__buffa::oneof::issue_status::Status as IssueStatusKind;
use v1::__buffa::oneof::suggestion_action::Action as ProtoAction;

#[derive(Debug, thiserror::Error)]
pub(crate) enum IssueCodecError {
    #[error("missing {0}")]
    Missing(&'static str),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Event(#[from] trogonai_proto::issues::IssueBookEventPayloadError),
    #[error(transparent)]
    Workflow(#[from] board_domain::workflow::WorkflowError),
}

impl From<IssueCodecError> for IssueError {
    fn from(value: IssueCodecError) -> Self {
        match value {
            IssueCodecError::Missing(field) | IssueCodecError::Invalid(field) => IssueError::Invalid(field),
            IssueCodecError::Event(_) => IssueError::Invalid("issue event codec"),
            IssueCodecError::Workflow(_) => IssueError::Invalid("workflow event codec"),
        }
    }
}

fn required<'a, T>(value: Option<&'a T>, field: &'static str) -> Result<&'a T, IssueCodecError> {
    value.ok_or(IssueCodecError::Missing(field))
}

fn channel_to_proto(value: &ChannelPath) -> board_v1::ChannelPath {
    board_v1::ChannelPath {
        value: value.as_str().to_owned(),
    }
}

fn channel_from_proto(value: &board_v1::ChannelPath) -> Result<ChannelPath, IssueCodecError> {
    value
        .value
        .clone()
        .try_into()
        .map_err(|_| IssueCodecError::Invalid("channel path"))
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

fn principal_from_proto(value: &board_v1::Principal) -> Result<Principal, IssueCodecError> {
    match required(value.kind.as_ref(), "principal.kind")? {
        PrincipalKind::Person(id) => Ok(Principal::Person(
            id.value
                .clone()
                .try_into()
                .map_err(|_| IssueCodecError::Invalid("principal id"))?,
        )),
        PrincipalKind::Workload(id) => Ok(Principal::Workload(
            id.value
                .clone()
                .try_into()
                .map_err(|_| IssueCodecError::Invalid("principal id"))?,
        )),
    }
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

fn field_value_from_proto(value: &v1::FieldValue) -> Result<FieldValue, IssueCodecError> {
    Ok(match required(value.value.as_ref(), "field value")? {
        FieldValueKind::Text(text) => FieldValue::Text(text.clone()),
        FieldValueKind::Number(number) => FieldValue::Number(*number),
        FieldValueKind::Date(date) => FieldValue::Date(date.clone()),
        FieldValueKind::SingleSelect(option) => FieldValue::SingleSelect(option.clone()),
        FieldValueKind::MultiSelect(values) => FieldValue::MultiSelect(values.values.iter().cloned().collect()),
    })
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
            canonical_issue_id: canonical.clone(),
        })),
    };
    v1::IssueStatus { status: Some(status) }
}

fn status_from_proto(value: &v1::IssueStatus) -> Result<IssueStatus, IssueCodecError> {
    Ok(match required(value.status.as_ref(), "issue status")? {
        IssueStatusKind::Backlog(_) => IssueStatus::Backlog,
        IssueStatusKind::Todo(_) => IssueStatus::Todo,
        IssueStatusKind::InProgress(_) => IssueStatus::InProgress,
        IssueStatusKind::InReview(_) => IssueStatus::InReview,
        IssueStatusKind::Done(_) => IssueStatus::Done,
        IssueStatusKind::NotPlanned(_) => IssueStatus::NotPlanned,
        IssueStatusKind::Duplicate(duplicate) => IssueStatus::Duplicate {
            canonical: duplicate.canonical_issue_id.clone(),
        },
    })
}

fn attachment_to_proto(value: &board_domain::issue::Attachment) -> v1::Attachment {
    v1::Attachment {
        number: value.number,
        name: value.name.clone(),
        size: value.size,
    }
}

fn attachment_from_proto(value: &v1::Attachment) -> board_domain::issue::Attachment {
    board_domain::issue::Attachment {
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

fn assignments_from_proto(value: &v1::Assignments) -> Result<Assignments, IssueCodecError> {
    let assignments = Assignments {
        issue_type: value.issue_type.clone(),
        fields: value
            .fields
            .iter()
            .map(|entry| {
                Ok((
                    entry.name.clone(),
                    field_value_from_proto(required(entry.value.as_option(), "field entry")?)?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
        ..Default::default()
    };
    if !assignments.valid_ids() {
        return Err(IssueCodecError::Invalid("tenant assignment ID"));
    }
    Ok(assignments)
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

fn issue_data_from_proto(value: &v1::IssueData) -> Result<NewIssue, IssueCodecError> {
    Ok(NewIssue {
        tenant: assignments_from_proto(required(value.tenant.as_option(), "issue tenant")?)?,
        channel: channel_from_proto(required(value.channel.as_option(), "issue channel")?)?,
        title: value.title.clone(),
        body: value.body.clone(),
        status: status_from_proto(required(value.status.as_option(), "issue status")?)?,
        assignees: value.assignees.iter().cloned().collect(),
        labels: value.labels.iter().cloned().collect(),
        issue_type: value.issue_type.clone(),
        milestone: value.milestone.clone(),
        fields: value
            .fields
            .iter()
            .map(|entry| {
                Ok((
                    entry.name.clone(),
                    field_value_from_proto(required(entry.value.as_option(), "field entry")?)?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
    })
}

pub(crate) fn issue_to_proto(value: &Issue) -> v1::Issue {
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
        workflow_step_id: value.workflow_step_id.as_ref().map(ToString::to_string),
        started_at_ms: value.started_at_ms,
    }
}

pub(crate) fn issue_from_proto(value: &v1::Issue) -> Result<Issue, IssueCodecError> {
    Ok(Issue {
        thread_id: board_domain::board::issue_thread_id(&value.id).ok_or(IssueCodecError::Invalid("issue ID"))?,
        silent_mentions: value.silent_mentions.iter().cloned().collect(),
        attachments: value.attachments.iter().map(attachment_from_proto).collect(),
        attachment_origin: value.attachment_origin.clone(),
        id: value.id.clone(),
        number: value.number,
        revision: value.revision,
        pinned: value.pinned,
        author: value.author.clone(),
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        reopened_at_ms: value.reopened_at_ms,
        data: issue_data_from_proto(required(value.data.as_option(), "issue data")?)?,
        workflow_step_id: value
            .workflow_step_id
            .as_ref()
            .map(|id| WorkflowStepId::parse(id.clone()).map_err(|_| IssueCodecError::Invalid("workflow step id")))
            .transpose()?,
        started_at_ms: value.started_at_ms,
    })
}

fn status_descriptor_to_proto(value: &StatusDescriptor) -> v1::StatusDescriptor {
    v1::StatusDescriptor {
        id: value.id,
        name: value.name.clone(),
        category: value.category.clone(),
    }
}

fn status_descriptor_from_proto(value: &v1::StatusDescriptor) -> StatusDescriptor {
    StatusDescriptor {
        id: value.id,
        name: value.name.clone(),
        category: value.category.clone(),
    }
}

fn status_change_to_proto(value: &StatusChange) -> v1::StatusChange {
    v1::StatusChange {
        from: value.from.as_ref().map(status_descriptor_to_proto).into(),
        to: status_descriptor_to_proto(&value.to).into(),
        from_step: value.from_step.as_ref().map(status_step_to_proto).into(),
        to_step: value.to_step.as_ref().map(status_step_to_proto).into(),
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

fn status_step_to_proto(value: &StatusStepDescriptor) -> v1::StatusStepDescriptor {
    v1::StatusStepDescriptor {
        id: value.id.clone(),
        name: value.name.clone(),
        base_status: value.base_status,
        category: value.category.clone(),
        position: value.position,
    }
}

fn status_step_from_proto(value: &v1::StatusStepDescriptor) -> Result<StatusStepDescriptor, IssueCodecError> {
    WorkflowStepId::parse(&value.id).map_err(|_| IssueCodecError::Invalid("workflow step id"))?;
    Ok(StatusStepDescriptor {
        id: value.id.clone(),
        name: value.name.clone(),
        base_status: value.base_status,
        category: value.category.clone(),
        position: value.position,
    })
}

fn status_change_from_proto(value: &v1::StatusChange) -> Result<StatusChange, IssueCodecError> {
    Ok(StatusChange {
        from: value.from.as_option().map(status_descriptor_from_proto),
        to: status_descriptor_from_proto(required(value.to.as_option(), "status change target")?),
        from_step: value.from_step.as_option().map(status_step_from_proto).transpose()?,
        to_step: value.to_step.as_option().map(status_step_from_proto).transpose()?,
        previous_state: value.previous_state.clone(),
        previous_state_reason: value.previous_state_reason.as_option().map(|reason| PreviousReason {
            from: reason.from.clone(),
        }),
    })
}

fn duplicate_change_to_proto(value: &DuplicateChange) -> v1::DuplicateChange {
    v1::DuplicateChange {
        previous_issue_id: value.previous.clone(),
        current_issue_id: value.current.clone(),
    }
}

fn duplicate_change_from_proto(value: &v1::DuplicateChange) -> DuplicateChange {
    DuplicateChange {
        previous: value.previous_issue_id.clone(),
        current: value.current_issue_id.clone(),
    }
}

fn upload_to_proto(value: &Upload) -> v1::Upload {
    v1::Upload {
        name: value.name.clone(),
        content: value.content.clone(),
    }
}

fn upload_from_proto(value: &v1::Upload) -> Upload {
    Upload {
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

fn receipt_from_proto(value: &v1::Receipt) -> Result<Receipt, IssueCodecError> {
    Ok(Receipt {
        key: value.key.clone(),
        fingerprint: value
            .fingerprint
            .as_slice()
            .try_into()
            .map_err(|_| IssueCodecError::Invalid("receipt fingerprint"))?,
    })
}

fn applied_to_proto(value: &Applied) -> v1::Applied {
    v1::Applied {
        fingerprint: value.fingerprint.to_vec(),
        issue_id: value.id.clone(),
        revision: value.revision,
    }
}

fn applied_from_proto(value: &v1::Applied) -> Result<Applied, IssueCodecError> {
    Ok(Applied {
        fingerprint: value
            .fingerprint
            .as_slice()
            .try_into()
            .map_err(|_| IssueCodecError::Invalid("applied fingerprint"))?,
        id: value.issue_id.clone(),
        revision: value.revision,
    })
}

fn work_kind_to_proto(value: WorkKind) -> v1::WorkKind {
    match value {
        WorkKind::Execution => v1::WorkKind::Execution,
        WorkKind::Review => v1::WorkKind::Review,
    }
}

fn work_kind_from_proto(value: &buffa::EnumValue<v1::WorkKind>) -> Result<WorkKind, IssueCodecError> {
    match value.as_known() {
        Some(v1::WorkKind::Execution) => Ok(WorkKind::Execution),
        Some(v1::WorkKind::Review) => Ok(WorkKind::Review),
        _ => Err(IssueCodecError::Invalid("work kind")),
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

fn work_state_from_proto(value: &buffa::EnumValue<v1::WorkState>) -> Result<WorkState, IssueCodecError> {
    match value.as_known() {
        Some(v1::WorkState::Active) => Ok(WorkState::Active),
        Some(v1::WorkState::Completed) => Ok(WorkState::Completed),
        Some(v1::WorkState::Accepted) => Ok(WorkState::Accepted),
        Some(v1::WorkState::Closed) => Ok(WorkState::Closed),
        Some(v1::WorkState::Failed) => Ok(WorkState::Failed),
        Some(v1::WorkState::Canceled) => Ok(WorkState::Canceled),
        Some(v1::WorkState::Superseded) => Ok(WorkState::Superseded),
        _ => Err(IssueCodecError::Invalid("work state")),
    }
}

pub(crate) fn linked_work_to_proto(value: &LinkedWork) -> v1::LinkedWork {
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

pub(crate) fn linked_work_from_proto(value: &v1::LinkedWork) -> Result<LinkedWork, IssueCodecError> {
    if !board_domain::board::valid_issue_id(&value.issue_id) || !board_domain::board::valid_task_id(&value.task_id) {
        return Err(IssueCodecError::Invalid("work link IDs"));
    }
    Ok(LinkedWork {
        issue_id: value.issue_id.clone(),
        task_id: value.task_id.clone(),
        kind: work_kind_from_proto(&value.kind)?,
        closes_issue: value.closes_issue,
        assignee: principal_from_proto(required(value.assignee.as_option(), "work assignee")?)?,
        assignee_actor: value.assignee_actor.clone(),
        state: work_state_from_proto(&value.state)?,
        requested_by: value.requested_by.clone(),
        issue_revision: value.issue_revision,
        completed_epoch: value.completed_epoch,
    })
}

fn location_to_proto(value: &IssueLocation) -> v1::IssueLocation {
    v1::IssueLocation {
        board: value.board.clone(),
        id: value.id.clone(),
        number: value.number,
    }
}

fn location_from_proto(value: &v1::IssueLocation) -> IssueLocation {
    IssueLocation {
        board: value.board.clone(),
        id: value.id.clone(),
        number: value.number,
    }
}

fn transfer_receipt_to_proto(value: &TransferReceipt) -> v1::TransferReceipt {
    v1::TransferReceipt {
        transfer_id: value.transfer_id.to_string(),
        source: location_to_proto(&value.source).into(),
        destination: location_to_proto(&value.destination).into(),
        revision: value.revision,
    }
}

fn transfer_receipt_from_proto(value: &v1::TransferReceipt) -> Result<TransferReceipt, IssueCodecError> {
    Ok(TransferReceipt {
        transfer_id: transfer_id_from_proto(&value.transfer_id)?,
        source: location_from_proto(required(value.source.as_option(), "transfer source")?),
        destination: location_from_proto(required(value.destination.as_option(), "transfer destination")?),
        revision: value.revision,
    })
}

fn transfer_id_from_proto(value: &str) -> Result<TransferId, IssueCodecError> {
    TransferId::parse(value).map_err(|_| IssueCodecError::Invalid("transfer id"))
}

fn transfer_identity_to_proto(value: &TransferIdentity) -> v1::TransferIdentity {
    v1::TransferIdentity {
        source: location_to_proto(&value.source).into(),
        destination_board: value.destination_board.clone(),
        actor: value.actor.clone(),
        key: value.key.clone(),
        expected: value.expected,
    }
}

fn transfer_identity_from_proto(value: &v1::TransferIdentity) -> Result<TransferIdentity, IssueCodecError> {
    TransferIdentity::new(
        location_from_proto(required(value.source.as_option(), "transfer identity source")?),
        value.destination_board.clone(),
        value.actor.clone(),
        value.key.clone(),
        value.expected,
    )
    .map_err(|_| IssueCodecError::Invalid("transfer identity"))
}

pub(super) fn transfer_lock_to_proto(value: &TransferLock) -> v1::TransferLock {
    v1::TransferLock {
        transfer_id: value.id.to_string(),
        identity: transfer_identity_to_proto(&value.identity).into(),
        issue: issue_to_proto(&value.issue).into(),
        home: value.home.clone(),
        home_number: value.home_number,
        deadline_ms: value.deadline_ms,
        destination_step_id: value.destination_step_id.clone(),
    }
}

pub(super) fn transfer_lock_from_proto(value: &v1::TransferLock) -> Result<TransferLock, IssueCodecError> {
    let id = transfer_id_from_proto(&value.transfer_id)?;
    let lock = TransferLock::new(
        transfer_identity_from_proto(required(value.identity.as_option(), "transfer lock identity")?)?,
        issue_from_proto(required(value.issue.as_option(), "transfer lock issue")?)?,
        value.home.clone(),
        value.home_number,
        value.deadline_ms,
    )
    .map_err(|_| IssueCodecError::Invalid("transfer lock"))?
    .with_destination_step(value.destination_step_id.clone())
    .map_err(|_| IssueCodecError::Invalid("transfer destination step"))?;
    if lock.id != id {
        return Err(IssueCodecError::Invalid("transfer lock id"));
    }
    Ok(lock)
}

fn transfer_arrival_to_proto(value: &TransferArrival) -> v1::TransferArrival {
    v1::TransferArrival {
        transfer: transfer_to_proto(&value.transfer).into(),
        issue: issue_to_proto(&value.issue).into(),
    }
}

fn transfer_arrival_from_proto(value: &v1::TransferArrival) -> Result<TransferArrival, IssueCodecError> {
    TransferArrival::new(
        transfer_from_proto(required(value.transfer.as_option(), "transfer arrival transfer")?)?,
        issue_from_proto(required(value.issue.as_option(), "transfer arrival issue")?)?,
    )
    .map_err(|_| IssueCodecError::Invalid("transfer arrival"))
}

pub(super) fn transfer_rejection_to_proto(value: &TransferRejection) -> v1::TransferRejection {
    v1::TransferRejection {
        transfer_id: value.id.to_string(),
        identity: transfer_identity_to_proto(&value.identity).into(),
        reason: value.reason.clone(),
        deadline_evidence: value
            .deadline_evidence
            .as_ref()
            .map(|e| v1::TransferDeadlineEvidence {
                deadline_ms: e.deadline_ms,
                observed_at_ms: e.observed_at_ms,
            })
            .into(),
    }
}

fn transfer_rejection_from_proto(value: &v1::TransferRejection) -> Result<TransferRejection, IssueCodecError> {
    let id = transfer_id_from_proto(&value.transfer_id)?;
    let mut rejection = TransferRejection::new(
        transfer_identity_from_proto(required(value.identity.as_option(), "transfer rejection identity")?)?,
        value.reason.clone(),
    )
    .map_err(|_| IssueCodecError::Invalid("transfer rejection"))?;
    rejection.deadline_evidence =
        value
            .deadline_evidence
            .as_option()
            .map(|e| board_domain::issue_book::TransferDeadlineEvidence {
                deadline_ms: e.deadline_ms,
                observed_at_ms: e.observed_at_ms,
            });
    rejection
        .validate()
        .map_err(|_| IssueCodecError::Invalid("transfer rejection deadline evidence"))?;
    if rejection.id != id {
        return Err(IssueCodecError::Invalid("transfer rejection id"));
    }
    Ok(rejection)
}

pub(super) fn transfer_decision_to_proto(value: &TransferDecision) -> v1::TransferDecision {
    let decision = match value {
        TransferDecision::Accepted(arrival) => {
            v1::__buffa::oneof::transfer_decision::Decision::Accepted(Box::new(transfer_arrival_to_proto(arrival)))
        }
        TransferDecision::Rejected(rejection) => {
            v1::__buffa::oneof::transfer_decision::Decision::Rejected(Box::new(transfer_rejection_to_proto(rejection)))
        }
    };
    v1::TransferDecision {
        decision: Some(decision),
    }
}

pub(super) fn transfer_decision_from_proto(value: &v1::TransferDecision) -> Result<TransferDecision, IssueCodecError> {
    match required(value.decision.as_ref(), "transfer decision")? {
        v1::__buffa::oneof::transfer_decision::Decision::Accepted(arrival) => {
            Ok(TransferDecision::Accepted(transfer_arrival_from_proto(arrival)?))
        }
        v1::__buffa::oneof::transfer_decision::Decision::Rejected(rejection) => {
            Ok(TransferDecision::Rejected(transfer_rejection_from_proto(rejection)?))
        }
    }
}

fn transfer_completion_to_proto(value: &TransferCompletion) -> v1::TransferCompletion {
    let completion = match value {
        TransferCompletion::Departed(transfer) => {
            v1::__buffa::oneof::transfer_completion::Completion::Departed(Box::new(transfer_to_proto(transfer)))
        }
        TransferCompletion::Unlocked(rejection) => v1::__buffa::oneof::transfer_completion::Completion::Unlocked(
            Box::new(transfer_rejection_to_proto(rejection)),
        ),
    };
    v1::TransferCompletion {
        completion: Some(completion),
    }
}

fn transfer_completion_from_proto(value: &v1::TransferCompletion) -> Result<TransferCompletion, IssueCodecError> {
    match required(value.completion.as_ref(), "transfer completion")? {
        v1::__buffa::oneof::transfer_completion::Completion::Departed(transfer) => {
            Ok(TransferCompletion::Departed(transfer_from_proto(transfer)?))
        }
        v1::__buffa::oneof::transfer_completion::Completion::Unlocked(rejection) => {
            Ok(TransferCompletion::Unlocked(transfer_rejection_from_proto(rejection)?))
        }
    }
}

pub(crate) fn transfer_to_proto(value: &Transfer) -> v1::Transfer {
    v1::Transfer {
        receipt: transfer_receipt_to_proto(&value.receipt).into(),
        home: value.home.clone(),
        home_number: value.home_number,
        channel: channel_to_proto(&value.channel).into(),
        actor: value.actor.clone(),
        key: value.key.clone(),
        expected: value.expected,
        destination_step_id: value.destination_step_id.clone(),
    }
}

pub(crate) fn transfer_from_proto(value: &v1::Transfer) -> Result<Transfer, IssueCodecError> {
    let transfer = Transfer {
        receipt: transfer_receipt_from_proto(required(value.receipt.as_option(), "transfer receipt")?)?,
        home: value.home.clone(),
        home_number: value.home_number,
        channel: channel_from_proto(required(value.channel.as_option(), "transfer channel")?)?,
        actor: value.actor.clone(),
        key: value.key.clone(),
        expected: value.expected,
        destination_step_id: value.destination_step_id.clone(),
    };
    transfer.validate().map_err(|_| IssueCodecError::Invalid("transfer"))?;
    Ok(transfer)
}

fn catalog_kind_to_proto(value: CatalogKind) -> v1::CatalogKind {
    match value {
        CatalogKind::Label => v1::CatalogKind::Label,
        CatalogKind::IssueType => v1::CatalogKind::IssueType,
        CatalogKind::Milestone => v1::CatalogKind::Milestone,
        CatalogKind::Field => v1::CatalogKind::Field,
    }
}

fn catalog_kind_from_proto(value: &buffa::EnumValue<v1::CatalogKind>) -> Result<CatalogKind, IssueCodecError> {
    match value.as_known() {
        Some(v1::CatalogKind::Label) => Ok(CatalogKind::Label),
        Some(v1::CatalogKind::IssueType) => Ok(CatalogKind::IssueType),
        Some(v1::CatalogKind::Milestone) => Ok(CatalogKind::Milestone),
        Some(v1::CatalogKind::Field) => Ok(CatalogKind::Field),
        _ => Err(IssueCodecError::Invalid("catalog kind")),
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

fn definition_from_proto(value: &v1::Definition) -> Result<Definition, IssueCodecError> {
    Ok(match required(value.definition.as_ref(), "definition")? {
        ProtoDefinition::Label(value) => Definition::Label {
            color: value.color.clone(),
        },
        ProtoDefinition::IssueType(value) => Definition::IssueType {
            color: value.color.clone(),
        },
        ProtoDefinition::Milestone(value) => Definition::Milestone {
            closed: value.closed,
            due_on: value.due_on.clone(),
        },
        ProtoDefinition::Field(value) => Definition::Field(field_rule_from_proto(required(
            value.rule.as_option(),
            "field definition",
        )?)?),
    })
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

fn field_rule_from_proto(value: &v1::FieldRule) -> Result<FieldRule, IssueCodecError> {
    Ok(match required(value.rule.as_ref(), "field rule")? {
        FieldRuleKind::Text(value) => FieldRule::Text {
            max_length: value.max_length,
        },
        FieldRuleKind::Number(value) => FieldRule::Number {
            minimum: value.minimum,
            maximum: value.maximum,
        },
        FieldRuleKind::Date(_) => FieldRule::Date,
        FieldRuleKind::SingleSelect(value) => FieldRule::SingleSelect {
            options: value.options.clone(),
        },
        FieldRuleKind::MultiSelect(value) => FieldRule::MultiSelect {
            options: value.options.clone(),
        },
    })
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

fn catalog_entry_from_proto(value: &v1::CatalogEntry) -> Result<CatalogEntry, IssueCodecError> {
    Ok(CatalogEntry {
        id: value.id.clone(),
        name: value.name.clone(),
        description: value.description.clone(),
        definition: definition_from_proto(required(value.definition.as_option(), "catalog definition")?)?,
        revision: value.revision,
    })
}

fn catalog_to_proto(value: &Catalog) -> v1::Catalog {
    v1::Catalog {
        entries: value
            .entries
            .iter()
            .map(|(id, entry)| v1::CatalogEntryEntry {
                id: id.clone(),
                entry: catalog_entry_to_proto(entry).into(),
            })
            .collect(),
        managed: value
            .managed
            .iter()
            .map(|kind| catalog_kind_to_proto(*kind).into())
            .collect(),
        revisions: value
            .revisions
            .iter()
            .map(|(id, revision)| v1::CatalogRevisionEntry {
                id: id.clone(),
                revision: *revision,
            })
            .collect(),
    }
}

fn catalog_from_proto(value: &v1::Catalog) -> Result<Catalog, IssueCodecError> {
    Ok(Catalog {
        entries: value
            .entries
            .iter()
            .map(|entry| {
                Ok((
                    entry.id.clone(),
                    catalog_entry_from_proto(required(entry.entry.as_option(), "catalog entry")?)?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
        managed: value
            .managed
            .iter()
            .map(catalog_kind_from_proto)
            .collect::<Result<_, _>>()?,
        revisions: value
            .revisions
            .iter()
            .map(|entry| (entry.id.clone(), entry.revision))
            .collect(),
    })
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

fn suggestion_state_from_proto(value: &buffa::EnumValue<v1::SuggestionState>) -> Result<State, IssueCodecError> {
    match value.as_known() {
        Some(v1::SuggestionState::Pending) => Ok(State::Pending),
        Some(v1::SuggestionState::Approved) => Ok(State::Approved),
        Some(v1::SuggestionState::Applied) => Ok(State::Applied),
        Some(v1::SuggestionState::Dismissed) => Ok(State::Dismissed),
        Some(v1::SuggestionState::Replaced) => Ok(State::Replaced),
        Some(v1::SuggestionState::Invalidated) => Ok(State::Invalidated),
        _ => Err(IssueCodecError::Invalid("suggestion state")),
    }
}

fn confidence_to_proto(value: Confidence) -> v1::SuggestionConfidence {
    match value {
        Confidence::Low => v1::SuggestionConfidence::Low,
        Confidence::Medium => v1::SuggestionConfidence::Medium,
        Confidence::High => v1::SuggestionConfidence::High,
    }
}

fn confidence_from_proto(
    value: Option<&buffa::EnumValue<v1::SuggestionConfidence>>,
) -> Result<Option<Confidence>, IssueCodecError> {
    value
        .map(|value| match value.as_known() {
            Some(v1::SuggestionConfidence::Low) => Ok(Confidence::Low),
            Some(v1::SuggestionConfidence::Medium) => Ok(Confidence::Medium),
            Some(v1::SuggestionConfidence::High) => Ok(Confidence::High),
            _ => Err(IssueCodecError::Invalid("suggestion confidence")),
        })
        .transpose()
}

fn close_reason_to_proto(value: &CloseReason) -> v1::CloseReason {
    let reason = match value {
        CloseReason::Completed => CloseReasonKind::Completed(Box::default()),
        CloseReason::NotPlanned => CloseReasonKind::NotPlanned(Box::default()),
        CloseReason::Duplicate(id) => CloseReasonKind::DuplicateOfIssueId(id.clone()),
    };
    v1::CloseReason { reason: Some(reason) }
}

fn close_reason_from_proto(value: &v1::CloseReason) -> Result<CloseReason, IssueCodecError> {
    Ok(match required(value.reason.as_ref(), "close reason")? {
        CloseReasonKind::Completed(_) => CloseReason::Completed,
        CloseReasonKind::NotPlanned(_) => CloseReason::NotPlanned,
        CloseReasonKind::DuplicateOfIssueId(id) => CloseReason::Duplicate(id.clone()),
    })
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

fn action_from_proto(value: &v1::SuggestionAction) -> Result<Action, IssueCodecError> {
    Ok(match required(value.action.as_ref(), "suggestion action")? {
        ProtoAction::SetType(value) => Action::SetType(value.name.clone()),
        ProtoAction::AddLabel(value) => Action::AddLabel(value.label.clone()),
        ProtoAction::AddField(value) => Action::AddField {
            name: value.name.clone(),
            value: field_value_from_proto(required(value.value.as_option(), "suggested field")?)?,
        },
        ProtoAction::AddAssignee(value) => Action::AddAssignee(value.id.clone()),
        ProtoAction::CloseIssue(value) => Action::CloseIssue(close_reason_from_proto(required(
            value.reason.as_option(),
            "close suggestion",
        )?)?),
    })
}

fn proposal_to_proto(value: &Proposal) -> v1::Proposal {
    v1::Proposal {
        action: action_to_proto(&value.action).into(),
        confidence: value.confidence.map(confidence_to_proto).map(Into::into),
        rationale: value.rationale.clone(),
    }
}

fn proposal_from_proto(value: &v1::Proposal) -> Result<Proposal, IssueCodecError> {
    Ok(Proposal {
        action: action_from_proto(required(value.action.as_option(), "proposal action")?)?,
        confidence: confidence_from_proto(value.confidence.as_ref())?,
        rationale: value.rationale.clone(),
    })
}

pub(crate) fn suggestion_to_proto(value: &Suggestion) -> v1::Suggestion {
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

pub(crate) fn suggestion_from_proto(value: &v1::Suggestion) -> Result<Suggestion, IssueCodecError> {
    if !crate::valid_id(&value.id, "sug_") || !board_domain::board::valid_issue_id(&value.issue_id) {
        return Err(IssueCodecError::Invalid("suggestion identity"));
    }
    Ok(Suggestion {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        actor_id: value.actor_id.clone(),
        proposal: proposal_from_proto(required(value.proposal.as_option(), "suggestion proposal")?)?,
        created_at_ms: value.created_at_ms,
        state: suggestion_state_from_proto(&value.state)?,
        resolved_by: value.resolved_by.clone(),
        resolved_at_ms: value.resolved_at_ms,
        issue_event_revision: value.issue_event_revision,
    })
}

pub(crate) fn suggestion_event_to_proto(value: &SuggestionEvent) -> v1::SuggestionEvent {
    v1::SuggestionEvent {
        suggestion: suggestion_to_proto(&value.suggestion).into(),
        receipt: value.receipt.as_ref().map(receipt_to_proto).into(),
    }
}

pub(crate) fn suggestion_event_from_proto(value: &v1::SuggestionEvent) -> Result<SuggestionEvent, IssueCodecError> {
    Ok(SuggestionEvent {
        suggestion: suggestion_from_proto(required(value.suggestion.as_option(), "suggestion event")?)?,
        receipt: value.receipt.as_option().map(receipt_from_proto).transpose()?,
    })
}

pub(crate) fn transferred_suggestion_to_proto(value: &TransferredSuggestion) -> v1::TransferredSuggestion {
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

pub(crate) fn transferred_suggestion_from_proto(
    value: &v1::TransferredSuggestion,
) -> Result<TransferredSuggestion, IssueCodecError> {
    Ok(TransferredSuggestion {
        item: suggestion_from_proto(required(value.suggestion.as_option(), "transferred suggestion")?)?,
        retry: value
            .retry
            .as_option()
            .map(|retry| -> Result<(String, Receipt), IssueCodecError> {
                Ok((
                    retry.actor.clone(),
                    receipt_from_proto(required(retry.receipt.as_option(), "suggestion retry")?)?,
                ))
            })
            .transpose()?,
    })
}

pub(crate) fn deleted_issue_to_proto(value: &DeletedIssue) -> v1::DeletedIssue {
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

pub(super) fn deleted_issue_from_proto(value: &v1::DeletedIssue) -> Result<DeletedIssue, IssueCodecError> {
    Ok(DeletedIssue {
        id: value.id.clone(),
        number: value.number,
        revision: value.revision,
        channel: channel_from_proto(required(value.channel.as_option(), "deleted issue channel")?)?,
        actor: value.actor.clone(),
        principal: principal_from_proto(required(value.principal.as_option(), "deleted issue principal")?)?,
        deleted_at_ms: value.deleted_at_ms,
    })
}

fn deleted_thread_to_proto(value: &DeletedThread) -> v1::IssueLocation {
    v1::IssueLocation {
        board: value.board.clone(),
        id: value.channel.as_str().to_owned(),
        number: 0,
    }
}

pub(crate) fn deleted_thread_from_proto(value: &v1::IssueLocation) -> Result<DeletedThread, IssueCodecError> {
    Ok(DeletedThread {
        board: value.board.clone(),
        channel: value
            .id
            .clone()
            .try_into()
            .map_err(|_| IssueCodecError::Invalid("deleted thread channel"))?,
    })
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
        triage: event.triage.as_ref().map(triage::entry_to_proto).into(),
    }
}

fn issue_mutation_from_proto(value: &v1::IssueMutation, kind: Kind) -> Result<IssueEvent, IssueCodecError> {
    Ok(IssueEvent {
        status_change: value
            .status_change
            .as_option()
            .map(status_change_from_proto)
            .transpose()?,
        work: value
            .work
            .as_option()
            .map(linked_work_from_proto)
            .transpose()?
            .map(Box::new),
        approval: value
            .approval
            .as_option()
            .map(suggestion_event_from_proto)
            .transpose()?
            .map(Box::new),
        duplicate_change: value.duplicate_change.as_option().map(duplicate_change_from_proto),
        uploads: value.uploads.iter().map(upload_from_proto).collect(),
        issue: issue_from_proto(required(value.issue.as_option(), "issue mutation")?)?,
        actor: value.actor.clone(),
        kind,
        receipt: value.receipt.as_option().map(receipt_from_proto).transpose()?,
        triage: value.triage.as_option().map(triage::entry_from_proto).transpose()?,
    })
}

impl IssueEvent {
    pub(crate) fn ledger_event(&self) -> Result<LedgerEvent, IssueCodecError> {
        let event = issue_mutation_to_proto(self);
        let case = match self.kind {
            Kind::Created => IssueBookEventCase::Created(Box::new(v1::IssueCreated {
                event: event.into(),
                root_attempt_id: None,
            })),
            Kind::Updated => IssueBookEventCase::Updated(Box::new(v1::IssueUpdated { event: event.into() })),
            Kind::Closed => IssueBookEventCase::Closed(Box::new(v1::IssueClosed { event: event.into() })),
            Kind::Reopened => IssueBookEventCase::Reopened(Box::new(v1::IssueReopened { event: event.into() })),
            Kind::StatusChanged => {
                IssueBookEventCase::StatusChanged(Box::new(v1::IssueStatusChanged { event: event.into() }))
            }
        };
        Ok(LedgerEvent { event: Some(case) })
    }

    pub(crate) fn encode_ledger(&self) -> Result<Vec<u8>, IssueCodecError> {
        Ok(EventEncode::encode(&self.ledger_event()?)?)
    }
}

impl DeletedIssue {
    pub(crate) fn ledger_event(&self) -> LedgerEvent {
        LedgerEvent {
            event: Some(IssueBookEventCase::Deleted(Box::new(v1::IssueDeleted {
                deleted: deleted_issue_to_proto(self).into(),
            }))),
        }
    }
}

impl DeletedThread {
    pub(crate) fn encode_proto(&self) -> Vec<u8> {
        deleted_thread_to_proto(self).encode_to_vec()
    }
}

impl SuggestionEvent {
    pub(crate) fn ledger_event(&self) -> LedgerEvent {
        LedgerEvent {
            event: Some(IssueBookEventCase::SuggestionChanged(Box::new(v1::SuggestionChanged {
                event: suggestion_event_to_proto(self).into(),
            }))),
        }
    }
}

impl TransferEvent {
    pub(crate) fn ledger_event(&self) -> LedgerEvent {
        let case = match self {
            Self::Suggestion(suggestion) => {
                IssueBookEventCase::SuggestionTransferred(Box::new(v1::SuggestionTransferred {
                    suggestion: transferred_suggestion_to_proto(suggestion).into(),
                }))
            }
            Self::Departed(transfer) => IssueBookEventCase::TransferredOut(Box::new(v1::IssueTransferredOut {
                transfer: transfer_to_proto(transfer).into(),
            })),
            Self::Arrived { transfer, issue } => IssueBookEventCase::TransferredIn(Box::new(v1::IssueTransferredIn {
                transfer: transfer_to_proto(transfer).into(),
                issue: issue_to_proto(issue).into(),
            })),
            Self::Locked(lock) => IssueBookEventCase::TransferLocked(Box::new(v1::IssueTransferLocked {
                lock: transfer_lock_to_proto(lock).into(),
            })),
            Self::Rejected(rejection) => IssueBookEventCase::TransferRejected(Box::new(v1::IssueTransferRejected {
                rejection: transfer_rejection_to_proto(rejection).into(),
            })),
            Self::Unlocked(rejection) => IssueBookEventCase::TransferUnlocked(Box::new(v1::IssueTransferUnlocked {
                rejection: transfer_rejection_to_proto(rejection).into(),
            })),
        };
        LedgerEvent { event: Some(case) }
    }
}

impl CatalogEvent {
    pub(crate) fn ledger_event(&self) -> LedgerEvent {
        LedgerEvent {
            event: Some(IssueBookEventCase::MetadataChanged(Box::new(
                v1::IssueMetadataChanged {
                    event: v1::CatalogEvent {
                        actor: self.actor.clone(),
                        id: self.id.clone(),
                        revision: self.revision,
                        entry: self.entry.as_ref().map(catalog_entry_to_proto).into(),
                        at_ms: self.at_ms,
                    }
                    .into(),
                },
            ))),
        }
    }
}

pub(crate) fn decode_issue(event: &LedgerEvent) -> Result<Option<IssueEvent>, IssueCodecError> {
    let (kind, mutation) = match event.event.as_ref() {
        Some(IssueBookEventCase::Created(event)) => (Kind::Created, event.event.as_option()),
        Some(IssueBookEventCase::Updated(event)) => (Kind::Updated, event.event.as_option()),
        Some(IssueBookEventCase::Closed(event)) => (Kind::Closed, event.event.as_option()),
        Some(IssueBookEventCase::Reopened(event)) => (Kind::Reopened, event.event.as_option()),
        Some(IssueBookEventCase::StatusChanged(event)) => (Kind::StatusChanged, event.event.as_option()),
        _ => return Ok(None),
    };
    Ok(Some(issue_mutation_from_proto(
        required(mutation, "issue event")?,
        kind,
    )?))
}

pub(crate) fn decode_catalog(event: &LedgerEvent) -> Result<Option<CatalogEvent>, IssueCodecError> {
    match event.event.as_ref() {
        Some(IssueBookEventCase::MetadataChanged(event)) => {
            let event = required(event.event.as_option(), "catalog event")?;
            Ok(Some(CatalogEvent {
                actor: event.actor.clone(),
                id: event.id.clone(),
                revision: event.revision,
                entry: event.entry.as_option().map(catalog_entry_from_proto).transpose()?,
                at_ms: event.at_ms,
            }))
        }
        _ => Ok(None),
    }
}

pub(crate) fn decode_transfer(event: &LedgerEvent) -> Result<Option<TransferEvent>, IssueCodecError> {
    Ok(match event.event.as_ref() {
        Some(IssueBookEventCase::SuggestionTransferred(event)) => Some(TransferEvent::Suggestion(Box::new(
            transferred_suggestion_from_proto(required(event.suggestion.as_option(), "suggestion transfer")?)?,
        ))),
        Some(IssueBookEventCase::TransferredOut(event)) => Some(TransferEvent::Departed(transfer_from_proto(
            required(event.transfer.as_option(), "transfer out")?,
        )?)),
        Some(IssueBookEventCase::TransferredIn(event)) => Some(TransferEvent::Arrived {
            transfer: transfer_from_proto(required(event.transfer.as_option(), "transfer in")?)?,
            issue: Box::new(issue_from_proto(required(
                event.issue.as_option(),
                "transferred issue",
            )?)?),
        }),
        Some(IssueBookEventCase::TransferLocked(event)) => Some(TransferEvent::Locked(transfer_lock_from_proto(
            required(event.lock.as_option(), "transfer lock")?,
        )?)),
        Some(IssueBookEventCase::TransferRejected(event)) => Some(TransferEvent::Rejected(
            transfer_rejection_from_proto(required(event.rejection.as_option(), "transfer rejection")?)?,
        )),
        Some(IssueBookEventCase::TransferUnlocked(event)) => Some(TransferEvent::Unlocked(
            transfer_rejection_from_proto(required(event.rejection.as_option(), "transfer unlock")?)?,
        )),
        _ => None,
    })
}

impl Book {
    fn from_state(state: state_v1::IssueBookState) -> Result<Self, IssueCodecError> {
        Ok(Self {
            issues: state
                .issues
                .iter()
                .map(|entry| {
                    Ok((
                        entry.issue_id.clone(),
                        issue_from_proto(required(entry.issue.as_option(), "issue entry")?)?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            numbers: state
                .numbers
                .iter()
                .map(|entry| (entry.number, entry.issue_id.clone()))
                .collect(),
            deleted: state
                .deleted
                .iter()
                .map(|entry| {
                    Ok((
                        entry.issue_id.clone(),
                        deleted_issue_from_proto(required(entry.deleted.as_option(), "deleted entry")?)?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            work: state
                .work
                .iter()
                .map(|entry| {
                    Ok((
                        entry.task_id.clone(),
                        entry
                            .links
                            .iter()
                            .map(|link| {
                                Ok((
                                    link.issue_id.clone(),
                                    linked_work_from_proto(required(link.work.as_option(), "work link")?)?,
                                ))
                            })
                            .collect::<Result<BTreeMap<_, _>, IssueCodecError>>()?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            triage: state
                .triage_entries
                .iter()
                .map(|entry| Ok((entry.id.clone(), triage::entry_from_proto(entry)?)))
                .collect::<Result<_, IssueCodecError>>()?,
            transfers: transfers_from_state(state.transfers.as_option())?,
            suggestions: suggestions_from_state(state.suggestions.as_option())?,
            catalog: state
                .catalog
                .as_option()
                .map(catalog_from_proto)
                .transpose()?
                .unwrap_or_default(),
            receipts: state
                .receipts
                .iter()
                .map(|entry| {
                    Ok((
                        entry.actor.clone(),
                        entry
                            .receipts
                            .iter()
                            .map(|receipt| {
                                Ok((
                                    receipt.key.clone(),
                                    applied_from_proto(required(receipt.applied.as_option(), "applied receipt")?)?,
                                ))
                            })
                            .collect::<Result<BTreeMap<_, _>, IssueCodecError>>()?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            root_attempts: state
                .root_attempts
                .iter()
                .map(|entry| (entry.attempt.attempt_id.clone(), entry.clone()))
                .collect(),
            workflow: state
                .workflow
                .as_option()
                .map(board_domain::workflow::Workflow::try_from)
                .transpose()?
                .unwrap_or_default(),
            state,
        })
    }

    fn to_state(&self) -> state_v1::IssueBookState {
        state_v1::IssueBookState {
            root_attempts: self.root_attempts.values().cloned().collect(),
            issues: self
                .issues
                .iter()
                .map(|(id, issue)| state_v1::IssueEntry {
                    issue_id: id.clone(),
                    issue: issue_to_proto(issue).into(),
                })
                .collect(),
            numbers: self
                .numbers
                .iter()
                .map(|(number, id)| state_v1::NumberEntry {
                    number: *number,
                    issue_id: id.clone(),
                })
                .collect(),
            deleted: self
                .deleted
                .iter()
                .map(|(id, deleted)| state_v1::DeletedIssueEntry {
                    issue_id: id.clone(),
                    deleted: deleted_issue_to_proto(deleted).into(),
                })
                .collect(),
            work: self
                .work
                .iter()
                .map(|(task_id, links)| state_v1::WorkEntry {
                    task_id: task_id.clone(),
                    links: links
                        .iter()
                        .map(|(issue_id, work)| state_v1::WorkLinkEntry {
                            issue_id: issue_id.clone(),
                            work: linked_work_to_proto(work).into(),
                        })
                        .collect(),
                })
                .collect(),
            triage_entries: self.triage.values().map(triage::entry_to_proto).collect(),
            transfers: transfers_to_state(&self.transfers).into(),
            suggestions: suggestions_to_state(&self.suggestions).into(),
            catalog: catalog_to_proto(&self.catalog).into(),
            receipts: self
                .receipts
                .iter()
                .map(|(actor, receipts)| state_v1::ActorReceiptsEntry {
                    actor: actor.clone(),
                    receipts: receipts
                        .iter()
                        .map(|(key, applied)| state_v1::AppliedReceiptEntry {
                            key: key.clone(),
                            applied: applied_to_proto(applied).into(),
                        })
                        .collect(),
                })
                .collect(),
            workflow: Some(proto_workflow(&self.workflow)).into(),
        }
    }
}

fn proto_workflow(workflow: &board_domain::workflow::Workflow) -> v1::Workflow {
    workflow.into()
}

fn transfers_from_state(state: Option<&state_v1::TransferState>) -> Result<Transfers, IssueCodecError> {
    let Some(state) = state else {
        return Ok(Transfers::default());
    };
    Ok(Transfers {
        aliases: state
            .aliases
            .iter()
            .map(|entry| (entry.number, entry.issue_id.clone()))
            .collect(),
        moved: state
            .moved
            .iter()
            .map(|entry| {
                Ok((
                    entry.issue_id.clone(),
                    transfer_from_proto(required(entry.transfer.as_option(), "moved transfer")?)?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
        receipts: state
            .receipts
            .iter()
            .map(|entry| {
                Ok((
                    entry.actor.clone(),
                    entry
                        .receipts
                        .iter()
                        .map(|receipt| {
                            Ok((
                                receipt.key.clone(),
                                transfer_from_proto(required(receipt.transfer.as_option(), "transfer receipt")?)?,
                            ))
                        })
                        .collect::<Result<BTreeMap<_, _>, IssueCodecError>>()?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
        saga: TransferSaga::from_parts(TransferSagaParts {
            locks: state
                .locks
                .iter()
                .map(transfer_lock_from_proto)
                .collect::<Result<_, _>>()?,
            decisions: state
                .decisions
                .iter()
                .map(|entry| {
                    Ok((
                        transfer_id_from_proto(&entry.id)?,
                        transfer_decision_from_proto(required(entry.decision.as_option(), "transfer decision")?)?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            completions: state
                .completions
                .iter()
                .map(|entry| {
                    Ok((
                        transfer_id_from_proto(&entry.id)?,
                        transfer_completion_from_proto(required(entry.completion.as_option(), "transfer completion")?)?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            requests: state
                .requests
                .iter()
                .map(|entry| {
                    Ok((
                        TransferRequestKey {
                            actor: entry.actor.clone(),
                            key: entry.key.clone(),
                        },
                        transfer_id_from_proto(&entry.transfer_id)?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
        })
        .map_err(|_| IssueCodecError::Invalid("transfer saga state"))?,
    })
}

fn transfers_to_state(value: &Transfers) -> state_v1::TransferState {
    let saga = value.saga.to_parts();
    state_v1::TransferState {
        aliases: value
            .aliases
            .iter()
            .map(|(number, id)| state_v1::AliasEntry {
                number: *number,
                issue_id: id.clone(),
            })
            .collect(),
        moved: value
            .moved
            .iter()
            .map(|(id, transfer)| state_v1::TransferEntry {
                issue_id: id.clone(),
                transfer: transfer_to_proto(transfer).into(),
            })
            .collect(),
        receipts: value
            .receipts
            .iter()
            .map(|(actor, receipts)| state_v1::ActorTransfersEntry {
                actor: actor.clone(),
                receipts: receipts
                    .iter()
                    .map(|(key, transfer)| state_v1::TransferReceiptEntry {
                        key: key.clone(),
                        transfer: transfer_to_proto(transfer).into(),
                    })
                    .collect(),
            })
            .collect(),
        locks: saga.locks.iter().map(transfer_lock_to_proto).collect(),
        decisions: saga
            .decisions
            .iter()
            .map(|(id, decision)| state_v1::TransferDecisionEntry {
                id: id.to_string(),
                decision: transfer_decision_to_proto(decision).into(),
            })
            .collect(),
        completions: saga
            .completions
            .iter()
            .map(|(id, completion)| state_v1::TransferCompletionEntry {
                id: id.to_string(),
                completion: transfer_completion_to_proto(completion).into(),
            })
            .collect(),
        requests: saga
            .requests
            .iter()
            .map(|(key, id)| v1::TransferRequestEntry {
                actor: key.actor.clone(),
                key: key.key.clone(),
                transfer_id: id.to_string(),
            })
            .collect(),
    }
}

fn suggestions_from_state(state: Option<&state_v1::SuggestionState>) -> Result<Suggestions, IssueCodecError> {
    let Some(state) = state else {
        return Ok(Suggestions::default());
    };
    Ok(Suggestions {
        by_issue: state
            .by_issue
            .iter()
            .map(|entry| {
                Ok((
                    entry.issue_id.clone(),
                    entry
                        .suggestions
                        .iter()
                        .map(|suggestion| {
                            let item = suggestion_from_proto(required(
                                suggestion.suggestion.as_option(),
                                "suggestion entry",
                            )?)?;
                            if suggestion.id != item.id || entry.issue_id != item.issue_id {
                                return Err(IssueCodecError::Invalid("suggestion index"));
                            }
                            Ok((suggestion.id.clone(), item))
                        })
                        .collect::<Result<BTreeMap<_, _>, IssueCodecError>>()?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
        receipts: state
            .receipts
            .iter()
            .map(|entry| {
                Ok((
                    entry.issue_id.clone(),
                    entry
                        .actors
                        .iter()
                        .map(|actor| {
                            Ok((
                                actor.actor.clone(),
                                actor
                                    .receipts
                                    .iter()
                                    .map(|saved| {
                                        let receipt = required(saved.receipt.as_option(), "suggestion receipt entry")?;
                                        let item = suggestion_from_proto(required(
                                            receipt.suggestion.as_option(),
                                            "suggestion receipt suggestion",
                                        )?)?;
                                        if item.issue_id != entry.issue_id {
                                            return Err(IssueCodecError::Invalid("suggestion receipt issue"));
                                        }
                                        let receipt = receipt_from_proto(required(
                                            receipt.receipt.as_option(),
                                            "suggestion receipt",
                                        )?)?;
                                        Ok((saved.key.clone(), (receipt, item)))
                                    })
                                    .collect::<Result<BTreeMap<_, _>, IssueCodecError>>()?,
                            ))
                        })
                        .collect::<Result<BTreeMap<_, _>, IssueCodecError>>()?,
                ))
            })
            .collect::<Result<_, IssueCodecError>>()?,
    })
}

fn suggestions_to_state(value: &Suggestions) -> state_v1::SuggestionState {
    state_v1::SuggestionState {
        by_issue: value
            .by_issue
            .iter()
            .map(|(issue_id, suggestions)| state_v1::IssueSuggestionsEntry {
                issue_id: issue_id.clone(),
                suggestions: suggestions
                    .iter()
                    .map(|(id, suggestion)| state_v1::SuggestionEntry {
                        id: id.clone(),
                        suggestion: suggestion_to_proto(suggestion).into(),
                    })
                    .collect(),
            })
            .collect(),
        receipts: value
            .receipts
            .iter()
            .map(|(issue_id, actors)| state_v1::IssueSuggestionReceiptsEntry {
                issue_id: issue_id.clone(),
                actors: actors
                    .iter()
                    .map(|(actor, receipts)| state_v1::ActorSuggestionReceiptsEntry {
                        actor: actor.clone(),
                        receipts: receipts
                            .iter()
                            .map(|(key, (receipt, suggestion))| state_v1::SuggestionReceiptEntry {
                                key: key.clone(),
                                receipt: state_v1::SuggestionReceipt {
                                    receipt: receipt_to_proto(receipt).into(),
                                    suggestion: suggestion_to_proto(suggestion).into(),
                                }
                                .into(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

impl AsRef<state_v1::IssueBookState> for Book {
    fn as_ref(&self) -> &state_v1::IssueBookState {
        &self.state
    }
}

impl AsRef<Book> for Book {
    fn as_ref(&self) -> &Book {
        self
    }
}

impl From<state_v1::IssueBookState> for Book {
    fn from(state: state_v1::IssueBookState) -> Self {
        let mut book = Self::from_state(state.clone()).unwrap_or_default();
        book.state = state;
        book
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BookSnapshotDecodeError {
    #[error("issue book snapshot payload is not valid protobuf: {0}")]
    Proto(#[from] IssueBookStateSnapshotPayloadError),
    #[error("issue book snapshot payload is not a valid issue book: {0}")]
    Domain(#[from] IssueCodecError),
}

impl StateSnapshot for Book {
    type Payload = Self;
}

impl SnapshotType for Book {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::IssueBookState as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for Book {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.state.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for Book {
    type Error = BookSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let state = <state_v1::IssueBookState as SnapshotPayloadDecode>::decode(payload)?;
        Ok(Self::from_state(state)?)
    }
}

fn apply_issue(book: &mut Book, mutation: &v1::IssueMutation, kind: Kind) -> Result<(), IssueError> {
    let event = issue_mutation_from_proto(mutation, kind)?;
    let issue = &event.issue;
    if let Some(lock) = book.transfers.saga.lock_for_issue(&issue.id) {
        return Err(IssueError::TransferLocked {
            transfer_id: lock.id.to_string(),
        });
    }
    if book.deleted.contains_key(&issue.id) {
        return Ok(());
    }
    if let Some(work) = &event.work {
        book.work
            .entry(work.task_id.clone())
            .or_default()
            .insert(issue.id.clone(), *work.clone());
    }
    if !issue.is_open() && !crate::github_automation::is_automation_actor(&event.actor) {
        for link in book.work.values_mut().filter_map(|links| links.get_mut(&issue.id)) {
            if link.state == WorkState::Active {
                link.state = WorkState::Superseded;
                link.issue_revision = issue.revision;
            }
        }
    }
    book.suggestions.on_issue(book.issues.get(&issue.id), &event);
    book.numbers.insert(issue.number, issue.id.clone());
    book.issues.insert(issue.id.clone(), issue.clone());
    if let Some(entry) = &event.triage {
        triage::apply_entry(book, entry.clone())?;
    }
    if let Some(receipt) = &event.receipt {
        book.receipts.entry(event.actor.clone()).or_default().insert(
            receipt.key.clone(),
            Applied {
                id: issue.id.clone(),
                revision: issue.revision,
                fingerprint: receipt.fingerprint,
            },
        );
    }
    Ok(())
}

impl Evolve<LedgerEvent> for Book {
    type Error = IssueError;

    fn evolve(mut self, record: &LedgerEvent) -> Result<Self, Self::Error> {
        match record.event.as_ref() {
            Some(IssueBookEventCase::Deleted(event)) => {
                let tombstone = deleted_issue_from_proto(required(event.deleted.as_option(), "deleted event")?)?;
                if let Some(lock) = self.transfers.saga.lock_for_issue(&tombstone.id) {
                    return Err(IssueError::TransferLocked {
                        transfer_id: lock.id.to_string(),
                    });
                }
                self.issues.remove(&tombstone.id);
                self.suggestions.remove(&tombstone.id);
                for links in self.work.values_mut() {
                    links.remove(&tombstone.id);
                }
                self.deleted.insert(tombstone.id.clone(), tombstone);
            }
            Some(IssueBookEventCase::SuggestionChanged(event)) => {
                let event = suggestion_event_from_proto(required(event.event.as_option(), "suggestion event")?)?;
                if let Some(lock) = self.transfers.saga.lock_for_issue(&event.suggestion.issue_id) {
                    return Err(IssueError::TransferLocked {
                        transfer_id: lock.id.to_string(),
                    });
                }
                self.suggestions.apply(&event);
            }
            Some(IssueBookEventCase::TriageChanged(event)) => {
                let entry = triage::entry_from_proto(required(event.entry.as_option(), "triage event")?)?;
                triage::apply_entry(&mut self, entry)?;
            }
            Some(IssueBookEventCase::SuggestionTransferred(event)) => {
                let suggestion =
                    transferred_suggestion_from_proto(required(event.suggestion.as_option(), "suggestion transfer")?)?;
                if let Some(lock) = self.transfers.saga.lock_for_issue(&suggestion.item.issue_id) {
                    return Err(IssueError::TransferLocked {
                        transfer_id: lock.id.to_string(),
                    });
                }
                suggestion.apply(&mut self.suggestions);
            }
            Some(IssueBookEventCase::TransferredOut(event)) => {
                let transfer = transfer_from_proto(required(event.transfer.as_option(), "transfer out")?)?;
                TransferEvent::Departed(transfer).apply(&mut self)?;
            }
            Some(IssueBookEventCase::TransferredIn(event)) => {
                let transfer = transfer_from_proto(required(event.transfer.as_option(), "transfer in")?)?;
                let issue = issue_from_proto(required(event.issue.as_option(), "transferred issue")?)?;
                TransferEvent::Arrived {
                    transfer,
                    issue: Box::new(issue),
                }
                .apply(&mut self)?;
            }
            Some(IssueBookEventCase::TransferLocked(event)) => {
                TransferEvent::Locked(transfer_lock_from_proto(required(
                    event.lock.as_option(),
                    "transfer lock",
                )?)?)
                .apply(&mut self)?;
            }
            Some(IssueBookEventCase::TransferRejected(event)) => {
                TransferEvent::Rejected(transfer_rejection_from_proto(required(
                    event.rejection.as_option(),
                    "transfer rejection",
                )?)?)
                .apply(&mut self)?;
            }
            Some(IssueBookEventCase::TransferUnlocked(event)) => {
                TransferEvent::Unlocked(transfer_rejection_from_proto(required(
                    event.rejection.as_option(),
                    "transfer unlock",
                )?)?)
                .apply(&mut self)?;
            }
            Some(IssueBookEventCase::MetadataChanged(event)) => {
                let event = required(event.event.as_option(), "catalog event")?;
                CatalogEvent {
                    actor: event.actor.clone(),
                    id: event.id.clone(),
                    revision: event.revision,
                    entry: event.entry.as_option().map(catalog_entry_from_proto).transpose()?,
                    at_ms: event.at_ms,
                }
                .apply(&mut self)?;
            }
            Some(IssueBookEventCase::RootAttemptStarted(event)) => {
                let attempt = required(event.attempt.as_option(), "issue root attempt")?;
                if self.root_attempts.contains_key(&attempt.attempt_id) {
                    return Err(IssueError::Invalid("duplicate issue root admission"));
                }
                self.root_attempts.insert(
                    attempt.attempt_id.clone(),
                    state_v1::IssueRootAttemptEntry {
                        attempt: attempt.clone().into(),
                        phase: Phase::Started.into(),
                    },
                );
            }
            Some(IssueBookEventCase::RootAttemptCancelled(event)) => {
                self.apply_root_phase(&event.attempt, &[Phase::Started], Phase::Cancelled)?;
            }
            Some(IssueBookEventCase::RootAttemptFinished(event)) => {
                self.apply_root_phase(&event.attempt, &[Phase::Created, Phase::Cancelled], Phase::Finished)?;
            }
            Some(IssueBookEventCase::WorkflowChanged(event)) => {
                self.apply_workflow_changed(event)?;
            }
            Some(IssueBookEventCase::Created(event)) => {
                if let Some(id) = &event.root_attempt_id {
                    let entry = self
                        .root_attempts
                        .get_mut(id)
                        .ok_or(IssueError::Invalid("issue root attempt missing"))?;
                    if entry.phase != Phase::Started
                        || board_domain::board::thread_issue_id(&entry.attempt.root).as_deref()
                            != Some(event.event.issue.id.as_str())
                    {
                        return Err(IssueError::AdmissionCancelled);
                    }
                    entry.phase = Phase::Created.into();
                }
                apply_issue(
                    &mut self,
                    required(event.event.as_option(), "created event")?,
                    Kind::Created,
                )?;
            }
            Some(IssueBookEventCase::Updated(event)) => apply_issue(
                &mut self,
                required(event.event.as_option(), "updated event")?,
                Kind::Updated,
            )?,
            Some(IssueBookEventCase::Closed(event)) => apply_issue(
                &mut self,
                required(event.event.as_option(), "closed event")?,
                Kind::Closed,
            )?,
            Some(IssueBookEventCase::Reopened(event)) => apply_issue(
                &mut self,
                required(event.event.as_option(), "reopened event")?,
                Kind::Reopened,
            )?,
            Some(IssueBookEventCase::StatusChanged(event)) => apply_issue(
                &mut self,
                required(event.event.as_option(), "status event")?,
                Kind::StatusChanged,
            )?,
            None => {}
        }
        self.state = self.to_state();
        Ok(self)
    }
}

impl Terminal for Book {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        None
    }
}

#[cfg(test)]
mod tests;

impl Book {
    fn apply_root_phase(
        &mut self,
        attempt: &v1::IssueRootAttempt,
        allowed: &[Phase],
        phase: Phase,
    ) -> Result<(), board_domain::issue::IssueError> {
        let entry = self
            .root_attempts
            .get_mut(&attempt.attempt_id)
            .ok_or(board_domain::issue::IssueError::Invalid("unknown root admission"))?;
        if entry.attempt.as_option() != Some(attempt)
            || !entry.phase.as_known().is_some_and(|current| allowed.contains(&current))
        {
            return Err(board_domain::issue::IssueError::Invalid(
                "issue root admission transition",
            ));
        }
        entry.phase = phase.into();
        Ok(())
    }
}
