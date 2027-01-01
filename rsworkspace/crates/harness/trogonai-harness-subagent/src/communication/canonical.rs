//! The wire encoding every byte budget in this record is measured against.

use std::num::NonZeroU32;

use serde_json::{Map, Value};
use trogonai_harness_contracts::{FileApprovalScope, SessionGrant};
use trogonai_harness_permissions::FileApprovalRequest;
use trogonai_harness_types::UnixMillis;

use crate::lifecycle::State;
use crate::notification::NotificationPolicy;
use crate::operation::OperationIdentitySource;

use super::approval::{Approval, ApprovalStatus, RelationshipApproval};
use super::cursor::{ConsumerCursor, RetentionTarget};
use super::delivery::{Delivery, DeliveryPayload, TerminalState, ToolActivity, ToolActivityPhase};
use super::ledger::Ledger;
use super::parent::ParentDeliveryKind;
use super::work::WorkNotification;

mod constants;

use constants::BASE64_ENVELOPE_BYTES;

/// The bytes the record spends holding this text once it is encoded.
pub(super) const fn base64_text_bytes(len: usize) -> usize {
    BASE64_ENVELOPE_BYTES + len.div_ceil(3) * 4
}

/// How long one canonical value is once written out.
fn bytes_of(value: &Value) -> usize {
    value.to_string().len()
}

fn opaque(bytes: &[u8]) -> Value {
    match std::str::from_utf8(bytes) {
        Ok(text) => Value::from(text),
        Err(_) => Value::Array(bytes.iter().map(|byte| Value::from(*byte)).collect()),
    }
}

fn tagged(tag: &str, payload: Value) -> Value {
    let mut object = Map::new();
    object.insert(tag.to_owned(), payload);
    Value::Object(object)
}

/// One session grant, under the names the record stores it by.
fn grant_value(grant: &SessionGrant, pattern: &str) -> Value {
    let mut object = Map::new();
    object.insert("tool_name".to_owned(), Value::from(grant.permission.as_str()));
    object.insert("target_path".to_owned(), Value::from(pattern));
    grant_matching_value(&mut object, grant);
    Value::Object(object)
}

/// What one stored grant costs, its target charged as encoded text.
pub(super) fn permission_grant_charge(grant: &SessionGrant) -> usize {
    bytes_of(&grant_value(grant, "")) + base64_text_bytes(grant.pattern.as_str().len())
}

fn policy_value(policy: &NotificationPolicy) -> Value {
    let mut terminal = Map::new();
    terminal.insert("completed".to_owned(), Value::from(policy.terminal.completed));
    terminal.insert("failed".to_owned(), Value::from(policy.terminal.failed));
    terminal.insert("cancelled".to_owned(), Value::from(policy.terminal.cancelled));
    let mut object = Map::new();
    object.insert("terminal".to_owned(), Value::Object(terminal));
    object.insert(
        "milestones".to_owned(),
        Value::Array(
            policy
                .milestones
                .iter()
                .map(|name| Value::from(name.as_str()))
                .collect(),
        ),
    );
    object.insert(
        "report_interval_ms".to_owned(),
        policy.report_interval_ms.map_or(Value::Null, Value::from),
    );
    object.insert(
        "report_duration_ms".to_owned(),
        policy.report_duration_ms.map_or(Value::Null, Value::from),
    );
    object.insert(
        "stop_conditions".to_owned(),
        Value::Array(
            policy
                .stop_conditions
                .iter()
                .map(|condition| Value::from(condition.label()))
                .collect(),
        ),
    );
    Value::Object(object)
}

/// What one running notification costs, at its widest.
///
/// Timestamps are charged at the longest number they could ever hold and the
/// stopped flag at its longer spelling, so a notification admitted today cannot
/// stop fitting tomorrow just because the clock moved on.
pub(super) fn work_notification_charge(notification: &WorkNotification) -> usize {
    let mut object = Map::new();
    object.insert("work_id".to_owned(), Value::from(notification.work_id.as_str()));
    object.insert("policy".to_owned(), policy_value(&notification.policy));
    object.insert("started_at_ms".to_owned(), Value::from(i64::MIN));
    object.insert("next_due_ms".to_owned(), Value::from(i64::MIN));
    object.insert("stopped".to_owned(), Value::from(false));
    bytes_of(&Value::Object(object))
}

/// What one reader's place in the record costs, at its widest.
pub(super) fn cursor_charge(cursor: &ConsumerCursor) -> usize {
    let mut object = Map::new();
    object.insert("consumer_id".to_owned(), Value::from(cursor.consumer_id.as_str()));
    object.insert("target_id".to_owned(), Value::from(cursor.target_id.as_str()));
    object.insert("projection".to_owned(), Value::from(cursor.projection.label()));
    object.insert("acknowledged_sequence".to_owned(), Value::from(u64::MAX));
    object.insert("partial_message_sequence".to_owned(), Value::from(u64::MAX));
    object.insert("partial_message_offset".to_owned(), Value::from(u64::MAX));
    object.insert("stale".to_owned(), Value::from(false));
    bytes_of(&Value::Object(object))
}

/// What one target's eviction evidence costs, at its widest.
pub(super) fn retention_target_charge(target: &RetentionTarget) -> usize {
    let mut object = Map::new();
    object.insert("target_id".to_owned(), Value::from(target.target_id.as_str()));
    object.insert("human_evicted_through".to_owned(), Value::from(u64::MAX));
    object.insert("parent_turn_evicted_through".to_owned(), Value::from(u64::MAX));
    bytes_of(&Value::Object(object))
}

fn relationship_value(relationship: &RelationshipApproval) -> Value {
    let mut object = Map::new();
    object.insert("action".to_owned(), Value::from(relationship.action().label()));
    object.insert(
        "prospective_parent_id".to_owned(),
        Value::from(relationship.prospective_parent_id().as_str()),
    );
    object.insert(
        "operation_id".to_owned(),
        Value::from(relationship.operation_id().as_str()),
    );
    Value::Object(object)
}

fn file_value(file: &FileApprovalRequest) -> Value {
    let preview = file.preview();
    let summary = preview.summary();
    let mut preview_object = Map::new();
    preview_object.insert("path".to_owned(), Value::from(preview.path().as_str()));
    preview_object.insert(
        "path_basename_start".to_owned(),
        Value::from(preview.path().basename_start()),
    );
    preview_object.insert(
        "path_source_truncated".to_owned(),
        Value::from(preview.path().source_truncated()),
    );
    preview_object.insert(
        "lines".to_owned(),
        Value::Array(
            preview
                .lines()
                .iter()
                .map(|line| {
                    let mut row = Map::new();
                    row.insert("op".to_owned(), Value::from(line.op().as_str()));
                    row.insert("old_line".to_owned(), line.old_line().map_or(Value::Null, Value::from));
                    row.insert("new_line".to_owned(), line.new_line().map_or(Value::Null, Value::from));
                    row.insert("text".to_owned(), Value::from(line.text()));
                    Value::Object(row)
                })
                .collect(),
        ),
    );
    preview_object.insert("additions".to_owned(), Value::from(summary.additions));
    preview_object.insert("deletions".to_owned(), Value::from(summary.deletions));
    preview_object.insert("truncated".to_owned(), Value::from(summary.truncated));

    let mut object = Map::new();
    object.insert("kind".to_owned(), Value::from(file.operation().tag_name()));
    object.insert("intent".to_owned(), Value::from(file.intent().tag_name()));
    object.insert("preview".to_owned(), Value::Object(preview_object));
    object.insert(
        "scope".to_owned(),
        match file.scope() {
            FileApprovalScope::WorkspaceFiles => tagged("workspace_files", Value::Object(Map::new())),
            FileApprovalScope::ExternalTree(path) => tagged("external_tree", Value::from(path.as_str())),
        },
    );
    Value::Object(object)
}

/// What one live approval costs, at its widest.
///
/// The command projection and each grant's target are charged as encoded text
/// rather than as the JSON string they would be inline, because that is how the
/// record stores them. The resolution is charged as if somebody had already
/// answered, so answering it later cannot push the record over its budget.
pub(super) fn approval_charge(approval: &Approval) -> usize {
    let mut object = Map::new();
    object.insert("id".to_owned(), Value::from(approval.id.as_str()));
    object.insert("kind".to_owned(), Value::from(approval.kind().label()));
    object.insert("child_id".to_owned(), Value::from(approval.child_id.as_str()));
    object.insert("root_id".to_owned(), Value::from(approval.root_id.as_str()));
    object.insert(
        "work_id".to_owned(),
        approval
            .subject
            .work_id()
            .map_or(Value::Null, |id| Value::from(id.as_str())),
    );
    object.insert(
        "relationship".to_owned(),
        approval.subject.relationship().map_or(Value::Null, relationship_value),
    );
    object.insert(
        "prepared_fingerprint".to_owned(),
        opaque(approval.prepared_fingerprint.as_bytes()),
    );
    object.insert(
        "identity_fingerprint".to_owned(),
        opaque(approval.identity_fingerprint.as_bytes()),
    );
    object.insert("label".to_owned(), Value::from(approval.label.as_str()));
    if approval.subject.requires_grant_review() {
        object.insert("requires_grant_review".to_owned(), Value::Bool(true));
    }
    object.insert(
        "explanation".to_owned(),
        approval
            .explanation
            .as_ref()
            .map_or(Value::Null, |text| Value::from(text.as_str())),
    );
    object.insert("command".to_owned(), Value::Null);
    object.insert(
        "file".to_owned(),
        approval.subject.file().map_or(Value::Null, file_value),
    );
    object.insert(
        "grants".to_owned(),
        Value::Array(
            approval
                .subject
                .grants()
                .iter()
                .map(|grant| grant_value(grant, ""))
                .collect(),
        ),
    );
    object.insert("status".to_owned(), Value::from(ApprovalStatus::AllowedOnce.label()));
    object.insert(
        "created_at_ms".to_owned(),
        Value::from(approval.created_at_ms.as_millis()),
    );
    object.insert("resolved_at_ms".to_owned(), Value::from(i64::MIN));
    object.insert("resolved_revision".to_owned(), Value::from(u64::MAX));

    let mut bytes = bytes_of(&Value::Object(object));
    if let Some(command) = approval.subject.command() {
        bytes += base64_text_bytes(command.as_str().len());
    }
    if let Some(programs) = approval.subject.repository_git_programs() {
        bytes += bytes_of(&Value::from("repository_git_programs")) + 2;
        bytes += base64_text_bytes(programs.as_str().len());
    }
    for grant in approval.subject.grants() {
        bytes += base64_text_bytes(grant.pattern.as_str().len());
    }
    bytes
}

fn tool_activity_value(activity: &ToolActivity) -> Value {
    let mut object = Map::new();
    object.insert("tool_name".to_owned(), Value::from(activity.tool_name.as_str()));
    object.insert("phase".to_owned(), Value::from(activity.phase.label()));
    Value::Object(object)
}

fn interval_value(state: &str, coalesced_ticks: u32) -> Value {
    let mut object = Map::new();
    object.insert("state".to_owned(), Value::from(state));
    object.insert("coalesced_ticks".to_owned(), Value::from(coalesced_ticks));
    Value::Object(object)
}

/// A delivery's payload, with a message's content substituted.
fn delivery_payload_value(payload: &DeliveryPayload, message_content: Value) -> Value {
    let inner = match payload {
        DeliveryPayload::Message(_) => message_content,
        DeliveryPayload::Milestone(name) => Value::from(name.as_str()),
        DeliveryPayload::Terminal(state) => Value::from(state.label()),
        DeliveryPayload::Interval { state, coalesced_ticks } => interval_value(state.label(), coalesced_ticks.get()),
        DeliveryPayload::Approval(label) => Value::from(label.as_str()),
        DeliveryPayload::ToolActivity(activity) => tool_activity_value(activity),
    };
    tagged(payload.kind().label(), inner)
}

fn delivery_value(delivery: &Delivery, message_content: Value) -> Value {
    let mut object = Map::new();
    object.insert("sequence".to_owned(), Value::from(delivery.sequence));
    object.insert("revision".to_owned(), Value::from(delivery.revision));
    object.insert("id".to_owned(), Value::from(delivery.id.as_str()));
    object.insert("source_id".to_owned(), Value::from(delivery.source_id.as_str()));
    object.insert("target_id".to_owned(), Value::from(delivery.target_id.as_str()));
    object.insert(
        "work_id".to_owned(),
        delivery
            .work_id
            .as_ref()
            .map_or(Value::Null, |id| Value::from(id.as_str())),
    );
    object.insert(
        "operation_id".to_owned(),
        delivery
            .operation_id
            .as_ref()
            .map_or(Value::Null, |id| Value::from(id.as_str())),
    );
    object.insert(
        "timestamp_ms".to_owned(),
        Value::from(delivery.timestamp_ms.as_millis()),
    );
    object.insert(
        "payload".to_owned(),
        delivery_payload_value(&delivery.payload, message_content),
    );
    Value::Object(object)
}

/// What holding one delivery costs the record.
pub(crate) fn delivery_wire_bytes(delivery: &Delivery) -> usize {
    let DeliveryPayload::Message(content) = &delivery.payload else {
        return bytes_of(&delivery_value(delivery, Value::from("")));
    };
    let fixed = bytes_of(&delivery_value(delivery, Value::from("")));
    let overhead = BASE64_ENVELOPE_BYTES - "\"\"".len();
    fixed + overhead + content.as_str().len().div_ceil(3) * 4
}

/// One projection unit as the encoder reads it.
///
/// A borrowed view rather than the part itself so that the search for how much
/// of a message fits can measure a candidate it has not built.
pub(super) struct PartView<'a> {
    /// The sequence of the delivery this came from.
    pub(super) sequence: u64,
    /// The revision that delivery was written at.
    pub(super) revision: u64,
    /// The name of that delivery.
    pub(super) id: &'a str,
    /// The session that produced it.
    pub(super) source_id: &'a str,
    /// The session it is for.
    pub(super) target_id: &'a str,
    /// The unit of work it belongs to, when it belongs to one.
    pub(super) work_id: Option<&'a str>,
    /// The operation that caused it, when one did.
    pub(super) operation_id: Option<&'a str>,
    /// When it happened.
    pub(super) timestamp_ms: UnixMillis,
    /// What the parent is shown.
    pub(super) payload: PayloadView<'a>,
}

/// What one projection unit carries, as the encoder reads it.
pub(super) enum PayloadView<'a> {
    /// Part of what the child said.
    Message {
        /// Where this part begins in the whole message.
        offset: u64,
        /// Where it ends.
        end_offset: u64,
        /// How long the whole message is.
        total_bytes: u64,
        /// Whether there is more after it.
        more: bool,
        /// The part itself.
        content: &'a str,
    },
    /// The milestone the child reached.
    Milestone(&'a str),
    /// The state it stopped in.
    Terminal(TerminalState),
    /// Where it had got to when the clock came round.
    Interval {
        /// What the child was doing.
        state: State,
        /// How many reports were folded into this one.
        coalesced_ticks: NonZeroU32,
    },
    /// What it is asking somebody to allow.
    Approval {
        /// As much of the label as fits.
        label: &'a str,
        /// Whether the rest was left out.
        truncated: bool,
        /// How long the whole label is.
        total_bytes: u64,
    },
    /// The tool it used.
    ToolActivity {
        /// What the child called the tool.
        tool_name: &'a str,
        /// Where the call had got to.
        phase: ToolActivityPhase,
    },
    /// How far eviction ran before the parent got here.
    RetentionGap {
        /// The last sequence that was thrown away.
        evicted_through: u64,
    },
}

impl PayloadView<'_> {
    /// What kind of thing this is.
    const fn kind(&self) -> ParentDeliveryKind {
        match self {
            Self::Message { .. } => ParentDeliveryKind::Message,
            Self::Milestone(_) => ParentDeliveryKind::Milestone,
            Self::Terminal(_) => ParentDeliveryKind::Terminal,
            Self::Interval { .. } => ParentDeliveryKind::Interval,
            Self::Approval { .. } => ParentDeliveryKind::Approval,
            Self::ToolActivity { .. } => ParentDeliveryKind::ToolActivity,
            Self::RetentionGap { .. } => ParentDeliveryKind::RetentionGap,
        }
    }
}

fn parent_payload_value(payload: &PayloadView<'_>, logical_message_id: &str) -> Value {
    let inner = match payload {
        PayloadView::Message {
            offset,
            end_offset,
            total_bytes,
            more,
            content,
        } => {
            let mut object = Map::new();
            object.insert("logical_message_id".to_owned(), Value::from(logical_message_id));
            object.insert("offset".to_owned(), Value::from(*offset));
            object.insert("end_offset".to_owned(), Value::from(*end_offset));
            object.insert("total_bytes".to_owned(), Value::from(*total_bytes));
            object.insert("more".to_owned(), Value::from(*more));
            object.insert("content".to_owned(), Value::from(*content));
            Value::Object(object)
        }
        PayloadView::Milestone(name) => Value::from(*name),
        PayloadView::Terminal(state) => Value::from(state.label()),
        PayloadView::Interval { state, coalesced_ticks } => interval_value(state.label(), coalesced_ticks.get()),
        PayloadView::Approval {
            label,
            truncated,
            total_bytes,
        } => {
            let mut object = Map::new();
            object.insert("label".to_owned(), Value::from(*label));
            object.insert("truncated".to_owned(), Value::from(*truncated));
            object.insert("total_bytes".to_owned(), Value::from(*total_bytes));
            Value::Object(object)
        }
        PayloadView::ToolActivity { tool_name, phase } => {
            let mut object = Map::new();
            object.insert("tool_name".to_owned(), Value::from(*tool_name));
            object.insert("phase".to_owned(), Value::from(phase.label()));
            Value::Object(object)
        }
        PayloadView::RetentionGap { evicted_through } => {
            let mut object = Map::new();
            object.insert("evicted_through".to_owned(), Value::from(*evicted_through));
            Value::Object(object)
        }
    };
    tagged(payload.kind().label(), inner)
}

/// One projection unit, written the way the parent turn is handed it.
pub(super) fn parent_part_json(view: &PartView<'_>) -> String {
    let mut object = Map::new();
    object.insert("sequence".to_owned(), Value::from(view.sequence));
    object.insert("revision".to_owned(), Value::from(view.revision));
    object.insert("id".to_owned(), Value::from(view.id));
    object.insert("source_id".to_owned(), Value::from(view.source_id));
    object.insert("target_id".to_owned(), Value::from(view.target_id));
    object.insert("work_id".to_owned(), view.work_id.map_or(Value::Null, Value::from));
    object.insert(
        "operation_id".to_owned(),
        view.operation_id.map_or(Value::Null, Value::from),
    );
    object.insert("timestamp_ms".to_owned(), Value::from(view.timestamp_ms.as_millis()));
    object.insert("payload".to_owned(), parent_payload_value(&view.payload, view.id));
    Value::Object(object).to_string()
}

/// How text a record stores is written into it.
///
/// The two schemas that keep a record's free text in a base64 envelope keep the
/// same fields under the same names as the one that writes it inline, so the
/// shape is one renderer and this is what it is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextForm {
    /// As the JSON string it already is.
    Inline,
    /// Inside `{"encoding":"base64","data":...}`.
    Base64,
}

fn text_value(text: &str, form: TextForm) -> Value {
    match form {
        TextForm::Inline => Value::from(text),
        TextForm::Base64 => {
            let mut object = Map::new();
            object.insert("encoding".to_owned(), Value::from("base64"));
            object.insert(
                "data".to_owned(),
                Value::from(trogonai_harness_text::base64::encode(text.as_bytes())),
            );
            Value::Object(object)
        }
    }
}

fn wire_delivery_value(delivery: &Delivery, form: TextForm) -> Value {
    let message = match &delivery.payload {
        DeliveryPayload::Message(content) => text_value(content.as_str(), form),
        _ => Value::Null,
    };
    delivery_value(delivery, message)
}

fn cursor_value(cursor: &ConsumerCursor) -> Value {
    let mut object = Map::new();
    object.insert("consumer_id".to_owned(), Value::from(cursor.consumer_id.as_str()));
    object.insert("target_id".to_owned(), Value::from(cursor.target_id.as_str()));
    object.insert("projection".to_owned(), Value::from(cursor.projection.label()));
    object.insert(
        "acknowledged_sequence".to_owned(),
        Value::from(cursor.acknowledged_sequence),
    );
    object.insert(
        "partial_message_sequence".to_owned(),
        Value::from(cursor.partial.map_or(0, |partial| partial.sequence.get())),
    );
    object.insert(
        "partial_message_offset".to_owned(),
        Value::from(cursor.partial.map_or(0, |partial| partial.offset.get())),
    );
    object.insert("stale".to_owned(), Value::from(cursor.stale));
    Value::Object(object)
}

fn retention_target_value(target: &RetentionTarget) -> Value {
    let mut object = Map::new();
    object.insert("target_id".to_owned(), Value::from(target.target_id.as_str()));
    object.insert(
        "human_evicted_through".to_owned(),
        Value::from(target.human_evicted_through),
    );
    object.insert(
        "parent_turn_evicted_through".to_owned(),
        Value::from(target.parent_turn_evicted_through),
    );
    Value::Object(object)
}

fn work_notification_value(notification: &WorkNotification) -> Value {
    let mut object = Map::new();
    object.insert("work_id".to_owned(), Value::from(notification.work_id.as_str()));
    object.insert("policy".to_owned(), policy_value(&notification.policy));
    object.insert(
        "started_at_ms".to_owned(),
        Value::from(notification.started_at_ms.as_millis()),
    );
    object.insert(
        "next_due_ms".to_owned(),
        notification
            .next_due_ms
            .map_or(Value::Null, |due| Value::from(due.as_millis())),
    );
    object.insert("stopped".to_owned(), Value::from(notification.stopped));
    Value::Object(object)
}

#[expect(clippy::expect_used, reason = "a unit enum variant always serializes")]
fn grant_matching_value(object: &mut Map<String, Value>, grant: &SessionGrant) {
    if !grant.target_matching.is_pattern() {
        object.insert(
            "target_matching".to_owned(),
            serde_json::to_value(grant.target_matching).expect("a matching mode serializes"),
        );
    }
}

fn wire_grant_value(grant: &SessionGrant, form: TextForm) -> Value {
    let mut object = Map::new();
    object.insert("tool_name".to_owned(), Value::from(grant.permission.as_str()));
    object.insert("target_path".to_owned(), text_value(grant.pattern.as_str(), form));
    grant_matching_value(&mut object, grant);
    Value::Object(object)
}

fn wire_grants_value(grants: &[SessionGrant], form: TextForm) -> Value {
    Value::Array(grants.iter().map(|grant| wire_grant_value(grant, form)).collect())
}

fn approval_value(approval: &Approval, form: TextForm) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), Value::from(approval.id.as_str()));
    object.insert("kind".to_owned(), Value::from(approval.kind().label()));
    object.insert("child_id".to_owned(), Value::from(approval.child_id.as_str()));
    object.insert("root_id".to_owned(), Value::from(approval.root_id.as_str()));
    object.insert(
        "work_id".to_owned(),
        approval
            .subject
            .work_id()
            .map_or(Value::Null, |id| Value::from(id.as_str())),
    );
    object.insert(
        "relationship".to_owned(),
        approval.subject.relationship().map_or(Value::Null, relationship_value),
    );
    object.insert(
        "prepared_fingerprint".to_owned(),
        opaque(approval.prepared_fingerprint.as_bytes()),
    );
    object.insert(
        "identity_fingerprint".to_owned(),
        opaque(approval.identity_fingerprint.as_bytes()),
    );
    object.insert("label".to_owned(), Value::from(approval.label.as_str()));
    if approval.subject.requires_grant_review() {
        object.insert("requires_grant_review".to_owned(), Value::Bool(true));
    }
    object.insert(
        "explanation".to_owned(),
        approval
            .explanation
            .as_ref()
            .map_or(Value::Null, |text| Value::from(text.as_str())),
    );
    object.insert(
        "command".to_owned(),
        approval
            .subject
            .command()
            .map_or(Value::Null, |command| text_value(command.as_str(), form)),
    );
    // Written only when there is one, so a record without it reads the same
    // to a reader that predates it.
    if let Some(programs) = approval.subject.repository_git_programs() {
        object.insert(
            "repository_git_programs".to_owned(),
            text_value(programs.as_str(), form),
        );
    }
    object.insert(
        "file".to_owned(),
        approval.subject.file().map_or(Value::Null, file_value),
    );
    object.insert("grants".to_owned(), wire_grants_value(approval.subject.grants(), form));
    object.insert("status".to_owned(), Value::from(approval.status().label()));
    object.insert(
        "created_at_ms".to_owned(),
        Value::from(approval.created_at_ms.as_millis()),
    );
    object.insert(
        "resolved_at_ms".to_owned(),
        approval
            .resolution
            .at()
            .map_or(Value::Null, |at| Value::from(at.as_millis())),
    );
    object.insert(
        "resolved_revision".to_owned(),
        approval
            .resolution
            .revision()
            .map_or(Value::Null, |revision| Value::from(revision.get())),
    );
    Value::Object(object)
}

/// The record, written the way one schema version writes it.
///
/// The versions differ only in whether free text is inlined or wrapped, so the two forms are
/// parameters here rather than three parallel shapes.
pub(crate) fn wire_record_json(version: u64, ledger: &Ledger) -> String {
    let (delivery_form, grant_form) = match version {
        6 => (TextForm::Base64, TextForm::Base64),
        5 => (TextForm::Base64, TextForm::Inline),
        _ => (TextForm::Inline, TextForm::Inline),
    };
    let replay = ledger.replay();
    let model = replay.window(OperationIdentitySource::Model);
    let human = replay.window(OperationIdentitySource::Human);

    let mut wire = Map::new();
    wire.insert("session_id".to_owned(), Value::from(ledger.session_id().as_str()));
    wire.insert("capacity_version".to_owned(), Value::from(ledger.capacity_version()));
    wire.insert("generation".to_owned(), Value::from(ledger.generation()));
    wire.insert("next_sequence".to_owned(), Value::from(ledger.next_sequence().get()));
    wire.insert(
        "deliveries".to_owned(),
        Value::Array(
            ledger
                .deliveries()
                .iter()
                .map(|delivery| wire_delivery_value(delivery, delivery_form))
                .collect(),
        ),
    );
    wire.insert(
        "cursors".to_owned(),
        Value::Array(ledger.cursors().iter().map(cursor_value).collect()),
    );
    wire.insert(
        "retention_targets".to_owned(),
        Value::Array(ledger.retention_targets().iter().map(retention_target_value).collect()),
    );
    wire.insert(
        "work_notifications".to_owned(),
        Value::Array(
            ledger
                .work_notifications()
                .iter()
                .map(work_notification_value)
                .collect(),
        ),
    );
    wire.insert(
        "approvals".to_owned(),
        Value::Array(
            ledger
                .approvals()
                .iter()
                .map(|approval| approval_value(approval, grant_form))
                .collect(),
        ),
    );
    wire.insert(
        "parent_turn_evicted_through".to_owned(),
        Value::from(ledger.parent_turn_evicted_through()),
    );
    wire.insert(
        "authority_generation".to_owned(),
        Value::from(ledger.authority_generation()),
    );
    wire.insert(
        "authority_grants".to_owned(),
        wire_grants_value(ledger.authority_grants().grants(), grant_form),
    );
    wire.insert(
        "legacy_operation_replay_closed".to_owned(),
        Value::from(replay.is_closed()),
    );
    wire.insert("model_replay_floor".to_owned(), Value::from(model.floor()));
    wire.insert("human_replay_floor".to_owned(), Value::from(human.floor()));
    wire.insert("model_epoch_high".to_owned(), Value::from(model.high()));
    wire.insert("human_epoch_high".to_owned(), Value::from(human.high()));

    let mut record = Map::new();
    record.insert("schema_version".to_owned(), Value::from(version));
    record.insert("ledger".to_owned(), Value::Object(wire));
    Value::Object(record).to_string()
}
