use super::*;
use crate::issues::{
    catalog::CatalogEvent,
    deletion::{DeletedIssue, DeletedThread},
    suggestions::{
        Action, CloseReason, Confidence, Proposal, State, Suggestion, SuggestionEvent, TransferredSuggestion,
    },
    transfers::{IssueLocation, Transfer, TransferEvent, TransferReceipt},
    work::{LinkedWork, WorkKind, WorkState},
};
use board_domain::{
    Assignments,
    board::Principal,
    issue::FieldValue,
    issue_catalog::{Catalog, CatalogEntry, CatalogKind, Definition, FieldRule},
    issue_form::Upload,
    issue_status::{PreviousReason, StatusChange, StatusDescriptor},
};
use buffa::Message;
use trogon_decider::{EventEncode, Evolve, StateSnapshot};
use trogonai_proto::board::v1 as board_v1;
use trogonai_proto::issues::{IssueBookEventCase, state_v1, v1};

#[derive(Debug, thiserror::Error)]
pub(crate) enum IssueCodecError {
    #[error("missing {0}")]
    Missing(&'static str),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Event(#[from] trogonai_proto::issues::IssueBookEventPayloadError),
}

impl From<IssueCodecError> for IssueError {
    fn from(value: IssueCodecError) -> Self {
        match value {
            IssueCodecError::Missing(field) | IssueCodecError::Invalid(field) => IssueError::Invalid(field),
            IssueCodecError::Event(_) => IssueError::Invalid("issue event codec"),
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
    use board_v1::__buffa::oneof::principal::Kind;

    match required(value.kind.as_ref(), "principal.kind")? {
        Kind::Person(id) => Ok(Principal::Person(
            id.value
                .clone()
                .try_into()
                .map_err(|_| IssueCodecError::Invalid("principal id"))?,
        )),
        Kind::Workload(id) => Ok(Principal::Workload(
            id.value
                .clone()
                .try_into()
                .map_err(|_| IssueCodecError::Invalid("principal id"))?,
        )),
    }
}

fn field_value_to_proto(value: &FieldValue) -> v1::FieldValue {
    use v1::__buffa::oneof::field_value::Value;

    let value = match value {
        FieldValue::Text(text) => Value::Text(text.clone()),
        FieldValue::Number(number) => Value::Number(*number),
        FieldValue::Date(date) => Value::Date(date.clone()),
        FieldValue::SingleSelect(option) => Value::SingleSelect(option.clone()),
        FieldValue::MultiSelect(values) => Value::MultiSelect(Box::new(v1::StringList {
            values: values.iter().cloned().collect(),
        })),
    };
    v1::FieldValue { value: Some(value) }
}

fn field_value_from_proto(value: &v1::FieldValue) -> Result<FieldValue, IssueCodecError> {
    use v1::__buffa::oneof::field_value::Value;

    Ok(match required(value.value.as_ref(), "field value")? {
        Value::Text(text) => FieldValue::Text(text.clone()),
        Value::Number(number) => FieldValue::Number(*number),
        Value::Date(date) => FieldValue::Date(date.clone()),
        Value::SingleSelect(option) => FieldValue::SingleSelect(option.clone()),
        Value::MultiSelect(values) => FieldValue::MultiSelect(values.values.iter().cloned().collect()),
    })
}

fn status_to_proto(value: &IssueStatus) -> v1::IssueStatus {
    use v1::__buffa::oneof::issue_status::Status;

    let status = match value {
        IssueStatus::Backlog => Status::Backlog(Box::default()),
        IssueStatus::Todo => Status::Todo(Box::default()),
        IssueStatus::InProgress => Status::InProgress(Box::default()),
        IssueStatus::InReview => Status::InReview(Box::default()),
        IssueStatus::Done => Status::Done(Box::default()),
        IssueStatus::NotPlanned => Status::NotPlanned(Box::default()),
        IssueStatus::Duplicate { canonical } => Status::Duplicate(Box::new(v1::issue_status::Duplicate {
            canonical: canonical.clone(),
        })),
    };
    v1::IssueStatus { status: Some(status) }
}

fn status_from_proto(value: &v1::IssueStatus) -> Result<IssueStatus, IssueCodecError> {
    use v1::__buffa::oneof::issue_status::Status;

    Ok(match required(value.status.as_ref(), "issue status")? {
        Status::Backlog(_) => IssueStatus::Backlog,
        Status::Todo(_) => IssueStatus::Todo,
        Status::InProgress(_) => IssueStatus::InProgress,
        Status::InReview(_) => IssueStatus::InReview,
        Status::Done(_) => IssueStatus::Done,
        Status::NotPlanned(_) => IssueStatus::NotPlanned,
        Status::Duplicate(duplicate) => IssueStatus::Duplicate {
            canonical: duplicate.canonical.clone(),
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
    Ok(Assignments {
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
    })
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
    }
}

pub(crate) fn issue_from_proto(value: &v1::Issue) -> Result<Issue, IssueCodecError> {
    Ok(Issue {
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

fn status_change_from_proto(value: &v1::StatusChange) -> Result<StatusChange, IssueCodecError> {
    Ok(StatusChange {
        from: value.from.as_option().map(status_descriptor_from_proto),
        to: status_descriptor_from_proto(required(value.to.as_option(), "status change target")?),
        previous_state: value.previous_state.clone(),
        previous_state_reason: value.previous_state_reason.as_option().map(|reason| PreviousReason {
            from: reason.from.clone(),
        }),
    })
}

fn duplicate_change_to_proto(value: &DuplicateChange) -> v1::DuplicateChange {
    v1::DuplicateChange {
        previous: value.previous.clone(),
        current: value.current.clone(),
    }
}

fn duplicate_change_from_proto(value: &v1::DuplicateChange) -> DuplicateChange {
    DuplicateChange {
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
        id: value.id.clone(),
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
        id: value.id.clone(),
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
        source: location_to_proto(&value.source).into(),
        destination: location_to_proto(&value.destination).into(),
        revision: value.revision,
    }
}

fn transfer_receipt_from_proto(value: &v1::TransferReceipt) -> Result<TransferReceipt, IssueCodecError> {
    Ok(TransferReceipt {
        source: location_from_proto(required(value.source.as_option(), "transfer source")?),
        destination: location_from_proto(required(value.destination.as_option(), "transfer destination")?),
        revision: value.revision,
    })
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
    }
}

pub(crate) fn transfer_from_proto(value: &v1::Transfer) -> Result<Transfer, IssueCodecError> {
    Ok(Transfer {
        receipt: transfer_receipt_from_proto(required(value.receipt.as_option(), "transfer receipt")?)?,
        home: value.home.clone(),
        home_number: value.home_number,
        channel: channel_from_proto(required(value.channel.as_option(), "transfer channel")?)?,
        actor: value.actor.clone(),
        key: value.key.clone(),
        expected: value.expected,
    })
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
    use v1::__buffa::oneof::definition::Definition as ProtoDefinition;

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
    use v1::__buffa::oneof::definition::Definition as ProtoDefinition;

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
    use v1::__buffa::oneof::field_rule::Rule;

    let rule = match value {
        FieldRule::Text { max_length } => Rule::Text(Box::new(v1::TextRule {
            max_length: *max_length,
        })),
        FieldRule::Number { minimum, maximum } => Rule::Number(Box::new(v1::NumberRule {
            minimum: *minimum,
            maximum: *maximum,
        })),
        FieldRule::Date => Rule::Date(Box::default()),
        FieldRule::SingleSelect { options } => Rule::SingleSelect(Box::new(v1::OptionsRule {
            options: options.clone(),
        })),
        FieldRule::MultiSelect { options } => Rule::MultiSelect(Box::new(v1::OptionsRule {
            options: options.clone(),
        })),
    };
    v1::FieldRule { rule: Some(rule) }
}

fn field_rule_from_proto(value: &v1::FieldRule) -> Result<FieldRule, IssueCodecError> {
    use v1::__buffa::oneof::field_rule::Rule;

    Ok(match required(value.rule.as_ref(), "field rule")? {
        Rule::Text(value) => FieldRule::Text {
            max_length: value.max_length,
        },
        Rule::Number(value) => FieldRule::Number {
            minimum: value.minimum,
            maximum: value.maximum,
        },
        Rule::Date(_) => FieldRule::Date,
        Rule::SingleSelect(value) => FieldRule::SingleSelect {
            options: value.options.clone(),
        },
        Rule::MultiSelect(value) => FieldRule::MultiSelect {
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
    use v1::__buffa::oneof::close_reason::Reason;

    let reason = match value {
        CloseReason::Completed => Reason::Completed(Box::default()),
        CloseReason::NotPlanned => Reason::NotPlanned(Box::default()),
        CloseReason::Duplicate(id) => Reason::Duplicate(id.clone()),
    };
    v1::CloseReason { reason: Some(reason) }
}

fn close_reason_from_proto(value: &v1::CloseReason) -> Result<CloseReason, IssueCodecError> {
    use v1::__buffa::oneof::close_reason::Reason;

    Ok(match required(value.reason.as_ref(), "close reason")? {
        Reason::Completed(_) => CloseReason::Completed,
        Reason::NotPlanned(_) => CloseReason::NotPlanned,
        Reason::Duplicate(id) => CloseReason::Duplicate(id.clone()),
    })
}

fn action_to_proto(value: &Action) -> v1::SuggestionAction {
    use v1::__buffa::oneof::suggestion_action::Action as ProtoAction;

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
    use v1::__buffa::oneof::suggestion_action::Action as ProtoAction;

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

fn deleted_issue_from_proto(value: &v1::DeletedIssue) -> Result<DeletedIssue, IssueCodecError> {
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
    })
}

impl IssueEvent {
    pub(crate) fn ledger_event(&self) -> Result<LedgerEvent, IssueCodecError> {
        let event = issue_mutation_to_proto(self);
        let case = match self.kind {
            Kind::Created => IssueBookEventCase::Created(Box::new(v1::IssueCreated { event: event.into() })),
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

    pub(crate) fn encode_proto(&self) -> Vec<u8> {
        deleted_issue_to_proto(self).encode_to_vec()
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
                        entry.id.clone(),
                        issue_from_proto(required(entry.issue.as_option(), "issue entry")?)?,
                    ))
                })
                .collect::<Result<_, IssueCodecError>>()?,
            numbers: state
                .numbers
                .iter()
                .map(|entry| (entry.number, entry.id.clone()))
                .collect(),
            deleted: state
                .deleted
                .iter()
                .map(|entry| {
                    Ok((
                        entry.id.clone(),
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
            state,
        })
    }

    fn to_state(&self) -> state_v1::IssueBookState {
        state_v1::IssueBookState {
            issues: self
                .issues
                .iter()
                .map(|(id, issue)| state_v1::IssueEntry {
                    id: id.clone(),
                    issue: issue_to_proto(issue).into(),
                })
                .collect(),
            numbers: self
                .numbers
                .iter()
                .map(|(number, id)| state_v1::NumberEntry {
                    number: *number,
                    id: id.clone(),
                })
                .collect(),
            deleted: self
                .deleted
                .iter()
                .map(|(id, deleted)| state_v1::DeletedIssueEntry {
                    id: id.clone(),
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
        }
    }
}

fn transfers_from_state(state: Option<&state_v1::TransferState>) -> Result<transfers::Transfers, IssueCodecError> {
    let Some(state) = state else {
        return Ok(transfers::Transfers::default());
    };
    Ok(transfers::Transfers {
        aliases: state
            .aliases
            .iter()
            .map(|entry| (entry.number, entry.id.clone()))
            .collect(),
        moved: state
            .moved
            .iter()
            .map(|entry| {
                Ok((
                    entry.id.clone(),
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
    })
}

fn transfers_to_state(value: &transfers::Transfers) -> state_v1::TransferState {
    state_v1::TransferState {
        aliases: value
            .aliases
            .iter()
            .map(|(number, id)| state_v1::AliasEntry {
                number: *number,
                id: id.clone(),
            })
            .collect(),
        moved: value
            .moved
            .iter()
            .map(|(id, transfer)| state_v1::TransferEntry {
                id: id.clone(),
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
    }
}

fn suggestions_from_state(
    state: Option<&state_v1::SuggestionState>,
) -> Result<suggestions::Suggestions, IssueCodecError> {
    let Some(state) = state else {
        return Ok(suggestions::Suggestions::default());
    };
    Ok(suggestions::Suggestions {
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
                            Ok((
                                suggestion.id.clone(),
                                suggestion_from_proto(required(
                                    suggestion.suggestion.as_option(),
                                    "suggestion entry",
                                )?)?,
                            ))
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
                                    .map(|entry| {
                                        let receipt = required(entry.receipt.as_option(), "suggestion receipt entry")?;
                                        Ok((
                                            entry.key.clone(),
                                            (
                                                receipt_from_proto(required(
                                                    receipt.receipt.as_option(),
                                                    "suggestion receipt",
                                                )?)?,
                                                suggestion_from_proto(required(
                                                    receipt.suggestion.as_option(),
                                                    "suggestion receipt suggestion",
                                                )?)?,
                                            ),
                                        ))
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

fn suggestions_to_state(value: &suggestions::Suggestions) -> state_v1::SuggestionState {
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

impl StateSnapshot for Book {
    type Payload = state_v1::IssueBookState;
}

impl AsRef<state_v1::IssueBookState> for Book {
    fn as_ref(&self) -> &state_v1::IssueBookState {
        &self.state
    }
}

impl From<state_v1::IssueBookState> for Book {
    fn from(state: state_v1::IssueBookState) -> Self {
        let mut book = Self::from_state(state.clone()).unwrap_or_default();
        book.state = state;
        book
    }
}

fn apply_issue(book: &mut Book, mutation: &v1::IssueMutation, kind: Kind) -> Result<(), IssueError> {
    let event = issue_mutation_from_proto(mutation, kind)?;
    let issue = &event.issue;
    if book.deleted.contains_key(&issue.id) {
        return Ok(());
    }
    if let Some(work) = &event.work {
        book.work
            .entry(work.task_id.clone())
            .or_default()
            .insert(issue.id.clone(), *work.clone());
    }
    if !issue.is_open() {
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
                self.issues.remove(&tombstone.id);
                self.suggestions.remove(&tombstone.id);
                for links in self.work.values_mut() {
                    links.remove(&tombstone.id);
                }
                self.deleted.insert(tombstone.id.clone(), tombstone);
            }
            Some(IssueBookEventCase::SuggestionChanged(event)) => {
                self.suggestions.apply(&suggestion_event_from_proto(required(
                    event.event.as_option(),
                    "suggestion event",
                )?)?);
            }
            Some(IssueBookEventCase::SuggestionTransferred(event)) => {
                transferred_suggestion_from_proto(required(event.suggestion.as_option(), "suggestion transfer")?)?
                    .apply(&mut self.suggestions);
            }
            Some(IssueBookEventCase::TransferredOut(event)) => {
                TransferEvent::Departed(transfer_from_proto(required(
                    event.transfer.as_option(),
                    "transfer out",
                )?)?)
                .apply(&mut self);
            }
            Some(IssueBookEventCase::TransferredIn(event)) => {
                TransferEvent::Arrived {
                    transfer: transfer_from_proto(required(event.transfer.as_option(), "transfer in")?)?,
                    issue: Box::new(issue_from_proto(required(
                        event.issue.as_option(),
                        "transferred issue",
                    )?)?),
                }
                .apply(&mut self);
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
            Some(IssueBookEventCase::Created(event)) => apply_issue(
                &mut self,
                required(event.event.as_option(), "created event")?,
                Kind::Created,
            )?,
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
