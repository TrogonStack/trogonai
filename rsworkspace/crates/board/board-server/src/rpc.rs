use api::change_task_request::Action as ChangeTaskAction;
use api::grantee::Target as GranteeTarget;
use api::mutate_board_request::Action as MutateBoardAction;
use api::write_message_request::Action as WriteMessageAction;
use board_domain::artifact::ArtifactError;
use board_domain::gateway_ingress::GatewayIngressError;
use board_domain::issue::IssueError;
use board_domain::schedule::ScheduleError;
use board_domain::schedule::{ScheduleSpec, ScheduleStatus, ScheduleTarget};
use board_domain::task::TaskExt;
use board_domain::triage::TriageError;
use board_domain::watcher::{Target, Watcher};
use board_domain::workflow::WorkflowError;
use board_runtime::schema::SchemaError;
use board_runtime::tasks::{PlanNeed, PlanTask};
use t::TaskCommand as Cmd;
mod agents;
mod collaboration;
mod connector_sources;
mod constants;
mod enqueue;
mod gateway_ingress;
mod github_automation;
mod inbox;
mod insights;
mod issue_artifacts;
mod issue_catalog;
mod issue_comments;
mod issue_relationships;
mod issues;
mod projects;
mod task_lists;
mod tenant_definitions;
#[cfg(test)]
mod tests;
mod views;
mod workflow;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use crate::Gateway;
use board_client::trogonai::board::v1alpha1 as api;
use board_domain::{board as b, filter::LabelFilter, task as t, thread as th};
use board_runtime::{
    access::{AccessError, WriteReceipt, can_edit_message, can_label_message},
    feed::{Cursor, EventFilter, Feed, FeedEvent, FeedPayload, RecentFeedPage, RecentMessageFilter},
    tasks::{ClaimNext, TaskQueue},
};
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult, ServiceStream};
use trogonai_board_threads_proto::threads::{ConversationActionCase, TaskStatusCase};

type RpcResult<T> = Result<T, ConnectError>;

fn task_error_code(e: &t::TaskError) -> ErrorCode {
    match e {
        t::TaskError::InvalidDuration
        | t::TaskError::InvalidActor
        | t::TaskError::InvalidReason
        | t::TaskError::InvalidSession
        | t::TaskError::InvalidPermission
        | t::TaskError::InvalidDependencies => ErrorCode::InvalidArgument,
        t::TaskError::InvalidState
        | t::TaskError::StaleLease
        | t::TaskError::ClaimHeld
        | t::TaskError::ClaimAssigned
        | t::TaskError::ClaimWaiting
        | t::TaskError::ClaimBlocked
        | t::TaskError::ClaimFinished
        | t::TaskError::PermissionPending
        | t::TaskError::PermissionMismatch
        | t::TaskError::PermissionOption
        | t::TaskError::TooManyAttempts => ErrorCode::FailedPrecondition,
    }
}

fn invalid(message: impl ToString) -> ConnectError {
    ConnectError::new(ErrorCode::InvalidArgument, message.to_string())
}
fn can_read_board_itself(board: &b::Board, access: &b::AccessContext) -> bool {
    board.resolve_board(access).permissions.contains(&b::Permission::Read)
}
fn can_read(board: &b::Board, access: &b::AccessContext, path: &b::ChannelPath) -> bool {
    board.resolve(access, path).permissions.contains(&b::Permission::Read)
}
/// The channels the caller can read.
fn readable_channels<'a>(
    board: &'a b::Board,
    access: &'a b::AccessContext,
) -> impl Iterator<Item = &'a b::ChannelPath> + 'a {
    board
        .channels()
        .iter()
        .filter(move |path| can_read(board, access, path))
}
fn missing(message: &'static str) -> ConnectError {
    ConnectError::new(ErrorCode::NotFound, message)
}
fn denied() -> ConnectError {
    ConnectError::new(ErrorCode::PermissionDenied, "permission denied")
}

pub(crate) fn service_error(error: anyhow::Error) -> ConnectError {
    for cause in error.chain() {
        if let Some(e) = cause.downcast_ref::<board_runtime::SupervisionWritesDisabledError>() {
            return ConnectError::new(ErrorCode::FailedPrecondition, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_runtime::issues::cloning::ClosedSource>() {
            return ConnectError::new(ErrorCode::FailedPrecondition, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_runtime::issues::transfers::TransferError>() {
            return ConnectError::new(ErrorCode::FailedPrecondition, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_domain::artifact::ArtifactError>() {
            let code = match e {
                ArtifactError::Invalid(_) => ErrorCode::InvalidArgument,
                ArtifactError::Missing => ErrorCode::NotFound,
                ArtifactError::TransferFenceConflict => ErrorCode::FailedPrecondition,
                ArtifactError::AlreadyFenced => ErrorCode::AlreadyExists,
                ArtifactError::RevisionConflict => ErrorCode::Aborted,
                ArtifactError::KeyConflict => ErrorCode::AlreadyExists,
                ArtifactError::Applied { .. } => ErrorCode::Internal,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(error @ board_runtime::issues::RootError::Taken) =
            cause.downcast_ref::<board_runtime::issues::RootError>()
        {
            return ConnectError::new(ErrorCode::AlreadyExists, error.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_domain::issue::IssueError>() {
            let code = match e {
                IssueError::Invalid(_) => ErrorCode::InvalidArgument,
                IssueError::Missing => ErrorCode::NotFound,
                // The lock is visible to the ledger before the caller's channel grant is checked.
                IssueError::TransferLocked { .. } => {
                    return ConnectError::new(ErrorCode::NotFound, IssueError::Missing.to_string());
                }
                IssueError::RevisionConflict | IssueError::AdmissionCancelled => ErrorCode::Aborted,
                IssueError::KeyConflict => ErrorCode::AlreadyExists,
                IssueError::DuplicateCycle => ErrorCode::FailedPrecondition,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<t::TaskError>() {
            let code = task_error_code(e);
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<WorkflowError>() {
            let code = match e {
                WorkflowError::StepNotFound => ErrorCode::NotFound,
                WorkflowError::StepExists | WorkflowError::DuplicateName => ErrorCode::AlreadyExists,
                WorkflowError::RevisionConflict | WorkflowError::ReferenceCountMismatch { .. } => ErrorCode::Aborted,
                WorkflowError::ReplacementRequired { .. } => ErrorCode::FailedPrecondition,
                _ => ErrorCode::InvalidArgument,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<TriageError>() {
            let code = match e {
                TriageError::Missing => ErrorCode::NotFound,
                TriageError::RevisionConflict | TriageError::AlreadyDecided => ErrorCode::Aborted,
                TriageError::Invalid(_) => ErrorCode::InvalidArgument,
                TriageError::Denied => ErrorCode::PermissionDenied,
                TriageError::Issue(IssueError::Invalid(_)) => ErrorCode::InvalidArgument,
                TriageError::Issue(IssueError::Missing) => ErrorCode::NotFound,
                TriageError::Issue(IssueError::RevisionConflict | IssueError::AdmissionCancelled) => ErrorCode::Aborted,
                TriageError::Issue(IssueError::KeyConflict) => ErrorCode::AlreadyExists,
                TriageError::Issue(IssueError::DuplicateCycle) => ErrorCode::FailedPrecondition,
                TriageError::Issue(IssueError::TransferLocked { .. }) => ErrorCode::NotFound,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(error) = cause.downcast_ref::<board_runtime::attachments::AttachmentError>() {
            if matches!(error, board_runtime::attachments::AttachmentError::Missing) {
                return ConnectError::new(ErrorCode::NotFound, error.to_string());
            }
            return invalid(error);
        }
        if let Some(e) = cause.downcast_ref::<board_runtime::InvalidRequest>() {
            return invalid(e);
        }
        if let Some(e) = cause.downcast_ref::<GatewayIngressError>() {
            let code = match e {
                GatewayIngressError::InvalidIntegration
                | GatewayIngressError::InvalidLocation
                | GatewayIngressError::InvalidBoard => ErrorCode::InvalidArgument,
                GatewayIngressError::AlreadyBound => ErrorCode::AlreadyExists,
                GatewayIngressError::NotBound | GatewayIngressError::NotRecorded => ErrorCode::NotFound,
                GatewayIngressError::WrongBoard
                | GatewayIngressError::AlreadyResolved
                | GatewayIngressError::Expired
                | GatewayIngressError::NotReplayable
                | GatewayIngressError::RecordedEventMissing => ErrorCode::FailedPrecondition,
                GatewayIngressError::ReplayAttemptConflict => ErrorCode::Aborted,
                GatewayIngressError::StreamMismatch
                | GatewayIngressError::AlreadyRecorded
                | GatewayIngressError::NothingExpired
                | GatewayIngressError::AlreadyLocated
                | GatewayIngressError::InvalidEvent => ErrorCode::Internal,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_runtime::gateway_ingress::GatewayIntegrationNotConsumedError>() {
            return ConnectError::new(ErrorCode::FailedPrecondition, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_runtime::github_automation::GitHubAutomationError>() {
            let code = match e {
                board_runtime::github_automation::GitHubAutomationError::RuleConflict
                | board_runtime::github_automation::GitHubAutomationError::LinkConflict => ErrorCode::Aborted,
                board_runtime::github_automation::GitHubAutomationError::RuleMissing
                | board_runtime::github_automation::GitHubAutomationError::LinkMissing
                | board_runtime::github_automation::GitHubAutomationError::OperationMissing
                | board_runtime::github_automation::GitHubAutomationError::NotificationMissing => ErrorCode::NotFound,
                board_runtime::github_automation::GitHubAutomationError::AlreadyApplied => {
                    ErrorCode::FailedPrecondition
                }
                board_runtime::github_automation::GitHubAutomationError::Invalid(_) => ErrorCode::InvalidArgument,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_domain::schedule::ScheduleError>() {
            let code = match e {
                ScheduleError::InvalidTiming | ScheduleError::IdMismatch => ErrorCode::InvalidArgument,
                ScheduleError::Exists => ErrorCode::AlreadyExists,
                ScheduleError::Missing => ErrorCode::NotFound,
                ScheduleError::Inactive | ScheduleError::InFlight => ErrorCode::FailedPrecondition,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(token) = cause.downcast_ref::<ConnectError>() {
            return token.clone();
        }
        if matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied)) {
            return denied();
        }
        if let Some(e) = cause.downcast_ref::<board_runtime::schema::SchemaError>() {
            let code = match e {
                SchemaError::InvalidReference | SchemaError::InvalidDefinition | SchemaError::BlockMismatch { .. } => {
                    ErrorCode::InvalidArgument
                }
                SchemaError::NotRegistered => ErrorCode::NotFound,
                SchemaError::DefinitionConflict => ErrorCode::AlreadyExists,
                SchemaError::Contended => ErrorCode::Aborted,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<th::ThreadError>() {
            let code = match e {
                th::ThreadError::Task(error) => task_error_code(error),
                th::ThreadError::TransferFenced | th::ThreadError::Enrolled => ErrorCode::FailedPrecondition,
                th::ThreadError::Locked | th::ThreadError::WorkloadRequired => ErrorCode::PermissionDenied,
                th::ThreadError::NoMessage | th::ThreadError::NoTask | th::ThreadError::NoThread => ErrorCode::NotFound,
                th::ThreadError::ThreadExists | th::ThreadError::MessageExists | th::ThreadError::KeyConflict => {
                    ErrorCode::AlreadyExists
                }
                th::ThreadError::Invalid(_) => ErrorCode::InvalidArgument,
                th::ThreadError::RevisionConflict
                | th::ThreadError::ReplyConflict
                | th::ThreadError::LabelConflict(_) => ErrorCode::Aborted,
                _ => ErrorCode::FailedPrecondition,
            };
            return ConnectError::new(code, e.to_string());
        }
        if let Some(e) = cause.downcast_ref::<board_domain::inbox::InboxError>() {
            let code = match e {
                board_domain::inbox::InboxError::Missing => ErrorCode::NotFound,
                board_domain::inbox::InboxError::RevisionConflict => ErrorCode::Aborted,
                board_domain::inbox::InboxError::Invalid(_) => ErrorCode::InvalidArgument,
                _ => ErrorCode::FailedPrecondition,
            };
            return ConnectError::new(code, e.to_string());
        }
        let board_error = cause
            .downcast_ref::<b::BoardError>()
            .or_else(|| match cause.downcast_ref::<AccessError>() {
                Some(AccessError::Board(
                    error @ (b::BoardError::InvalidConnectorSyncKey
                    | b::BoardError::ConnectorSyncChannelMissing
                    | b::BoardError::ConnectorSyncConflict
                    | b::BoardError::ConnectorSourceConflict
                    | b::BoardError::ConnectorSourceOptInMissing),
                )) => Some(error),
                _ => None,
            });
        if let Some(b::BoardError::AuthorizationChangePending(change_id)) = board_error {
            let detail = api::PendingAuthorizationChange {
                change_id: *change_id,
                ..Default::default()
            };
            return ConnectError::new(ErrorCode::FailedPrecondition, "authorization change pending").with_detail(
                connectrpc::ErrorDetail::from_message(
                    <api::PendingAuthorizationChange as buffa::MessageName>::FULL_NAME,
                    &detail,
                ),
            );
        }
        if let Some(e) = board_error {
            let code = match e {
                b::BoardError::BoardMissing
                | b::BoardError::GrantMissing
                | b::BoardError::ConnectorSyncChannelMissing => ErrorCode::NotFound,
                b::BoardError::BoardExists
                | b::BoardError::ChannelExists
                | b::BoardError::GrantExists
                | b::BoardError::ConnectorSyncConflict
                | b::BoardError::ConnectorSourceConflict => ErrorCode::AlreadyExists,
                b::BoardError::ConnectorSourceOptInMissing => ErrorCode::FailedPrecondition,
                _ => ErrorCode::InvalidArgument,
            };
            return ConnectError::new(code, e.to_string());
        }
    }
    ConnectError::new(ErrorCode::Internal, "Board operation failed")
}

fn tenant_access(caller: &board_runtime::access::Caller, permission: b::Permission) -> RpcResult<()> {
    if !caller.access.role_cap.contains(&permission)
        || caller
            .access
            .delegated_cap
            .as_ref()
            .is_some_and(|cap| !cap.contains(&permission))
    {
        return Err(denied());
    }
    Ok(())
}
fn permission(input: buffa::EnumValue<api::Permission>) -> RpcResult<b::Permission> {
    match input.as_known() {
        Some(api::Permission::Read) => Ok(b::Permission::Read),
        Some(api::Permission::Post) => Ok(b::Permission::Post),
        Some(api::Permission::Label) => Ok(b::Permission::Label),
        Some(api::Permission::Manage) => Ok(b::Permission::Manage),
        Some(api::Permission::React) => Ok(b::Permission::React),
        _ => Err(invalid("unknown permission")),
    }
}
fn permission_out(value: b::Permission) -> buffa::EnumValue<api::Permission> {
    match value {
        b::Permission::Read => api::Permission::Read,
        b::Permission::Post => api::Permission::Post,
        b::Permission::Label => api::Permission::Label,
        b::Permission::Manage => api::Permission::Manage,
        b::Permission::React => api::Permission::React,
    }
    .into()
}

fn grant(g: api::Grant) -> RpcResult<b::Grant> {
    let grantee = match g
        .grantee
        .into_option()
        .and_then(|g| g.target)
        .ok_or_else(|| invalid("grant target is required"))?
    {
        GranteeTarget::Person(id) => b::Grantee::Individual(b::Principal::Person(id.try_into().map_err(invalid)?)),
        GranteeTarget::Workload(id) => b::Grantee::Individual(b::Principal::Workload(id.try_into().map_err(invalid)?)),
        GranteeTarget::Group(name) => b::Grantee::Group(name),
        GranteeTarget::AllPeople(_) => b::Grantee::AllPeople,
        GranteeTarget::AllWorkloads(_) => b::Grantee::AllWorkloads,
        GranteeTarget::Everyone(_) => b::Grantee::Everyone,
    };
    Ok(b::Grant {
        id: g.id,
        pattern: g.pattern.try_into().map_err(invalid)?,
        grantee,
        permissions: g.permissions.into_iter().map(permission).collect::<Result<_, _>>()?,
    })
}

fn content(input: Option<api::Content>) -> RpcResult<th::Content> {
    let content = input.ok_or_else(|| invalid("content is required"))?;
    if !content.attachment_ids.is_empty() || !content.attachments.is_empty() {
        return Err(invalid(
            "attachment descriptors are read-only and upload IDs require a message write",
        ));
    }
    let blocks = content
        .blocks
        .into_iter()
        .map(|block| {
            let data = block
                .data
                .into_option()
                .ok_or_else(|| invalid("block data is required"))?;
            Ok(th::Block {
                schema: block.schema,
                data_json: serde_json::to_string(&data).map_err(invalid)?,
            })
        })
        .collect::<RpcResult<_>>()?;
    Ok(th::Content {
        markdown: content.markdown,
        blocks,
        ..Default::default()
    })
}
struct NativeMessageWrite {
    action: th::ThreadAction,
    attachment_ids: Vec<String>,
}

impl From<th::ThreadAction> for NativeMessageWrite {
    fn from(action: th::ThreadAction) -> Self {
        Self {
            action,
            attachment_ids: Vec::new(),
        }
    }
}

fn take_attachment_ids(content: Option<&mut api::Content>) -> Vec<String> {
    content
        .map(|content| std::mem::take(&mut content.attachment_ids))
        .unwrap_or_default()
}

fn message_action(mut input: api::write_message_request::Action) -> RpcResult<NativeMessageWrite> {
    let attachment_ids = match &mut input {
        WriteMessageAction::Post(post) => take_attachment_ids(post.content.as_option_mut()),
        WriteMessageAction::Reply(reply) => take_attachment_ids(reply.content.as_option_mut()),
        WriteMessageAction::Edit(edit) => take_attachment_ids(edit.content.as_option_mut()),
        _ => Vec::new(),
    };
    let action = match input {
        WriteMessageAction::Post(p) => th::ThreadAction::Post {
            channel: p.channel,
            content: content(p.content.into_option())?,
            labels: p.labels.into_iter().collect(),
        },
        WriteMessageAction::Reply(p) => th::ThreadAction::Reply {
            no_sync: Some(false),
            reply_to: None,
            id: p.message_id,
            after: p.after_message_id,
            content: content(p.content.into_option())?,
            labels: p.labels.into_iter().collect(),
        },
        WriteMessageAction::Edit(p) => th::ThreadAction::Edit {
            id: p.message_id,
            if_revision: p.if_revision,
            content: content(p.content.into_option())?,
        },
        WriteMessageAction::Delete(p) => th::ThreadAction::Delete {
            id: p.message_id,
            if_revision: p.if_revision,
        },
        WriteMessageAction::Labels(p) => th::ThreadAction::Labels {
            id: p.message_id,
            changes: p
                .changes
                .into_iter()
                .map(|c| {
                    let condition = match c.condition.ok_or_else(|| invalid("label condition is required"))? {
                        api::label_change::Condition::Any(_) => th::LabelCondition::Any,
                        api::label_change::Condition::Absent(_) => th::LabelCondition::Absent,
                        api::label_change::Condition::Equals(value) => th::LabelCondition::Equal(value),
                    };
                    Ok(th::LabelChange {
                        key: c.key,
                        condition,
                        value: c.value,
                    })
                })
                .collect::<RpcResult<_>>()?,
        },
    };
    Ok(NativeMessageWrite { action, attachment_ids })
}
fn task_thread(id: &str) -> RpcResult<String> {
    b::task_thread_id(id).ok_or_else(|| invalid("invalid task ID"))
}

fn task_id(thread: &str) -> RpcResult<String> {
    b::thread_task_id(thread).ok_or_else(|| invalid("invalid task discussion ID"))
}

fn task_write_out(receipt: WriteReceipt) -> RpcResult<api::WriteResponse> {
    let mut response = write_out(receipt);
    response.task_id = Some(task_id(&response.thread_id)?);
    Ok(response)
}

fn task_action(input: api::change_task_request::Action) -> RpcResult<NativeMessageWrite> {
    let command = match input {
        ChangeTaskAction::Create(c) => {
            let mut post = c.post.into_option().ok_or_else(|| invalid("task post is required"))?;
            let attachment_ids = take_attachment_ids(post.content.as_option_mut());
            let action = th::ThreadAction::CreateTask {
                assignee: c.assignee,
                channel: post.channel,
                content: content(post.content.into_option())?,
                labels: post.labels.into_iter().collect(),
                needs: c.needs.iter().map(|id| task_thread(id)).collect::<RpcResult<_>>()?,
            };
            return Ok(NativeMessageWrite { action, attachment_ids });
        }
        ChangeTaskAction::Claim(c) => Cmd::Claim { lease_ms: c.lease_ms },
        ChangeTaskAction::Renew(c) => Cmd::Renew {
            epoch: c.epoch,
            lease_ms: c.lease_ms,
        },
        ChangeTaskAction::Complete(c) => Cmd::Complete { epoch: c.epoch },
        ChangeTaskAction::CompleteWithReply(c) => Cmd::CompleteWithReply {
            epoch: c.epoch,
            id: String::new(),
            markdown: c.markdown,
        },
        ChangeTaskAction::AcceptReview(c) => Cmd::FinishReview {
            epoch: c.epoch,
            accepted: true,
        },
        ChangeTaskAction::CloseReview(c) => Cmd::FinishReview {
            epoch: c.epoch,
            accepted: false,
        },
        ChangeTaskAction::Fail(c) => Cmd::Fail {
            epoch: c.epoch,
            reason: c.reason,
        },
        ChangeTaskAction::RecordSession(c) => Cmd::RecordSession {
            epoch: c.epoch,
            session: c.session,
        },
        ChangeTaskAction::RequestPermission(c) => Cmd::RequestPermission {
            request_id: c.request_id,
            expires_at_ms: c.expires_at_ms,
            epoch: c.epoch,
            session: c.session,
            tool_call: c.tool_call,
            operation: (!c.operation.trim().is_empty()).then_some(c.operation),
            options: c
                .options
                .into_iter()
                .map(|option| t::v1::TaskPermissionOption {
                    option_id: option.option_id,
                    label: option.label,
                    kind: option.kind,
                })
                .collect(),
        },
        ChangeTaskAction::AnswerPermission(c) => Cmd::AnswerPermission {
            request_id: c.request_id,
            epoch: c.epoch,
            session: c.session,
            tool_call: c.tool_call,
            option_id: c.option_id,
            cancelled: c.cancelled,
        },
        ChangeTaskAction::ClearPermission(c) => Cmd::ClearPermission {
            request_id: c.request_id,
            epoch: c.epoch,
            session: c.session,
            tool_call: c.tool_call,
        },
        ChangeTaskAction::RecordLiveRun(c) => Cmd::RecordLiveRun {
            epoch: c.epoch,
            session: c.session,
            live_run: c
                .live_run
                .into_option()
                .ok_or_else(|| invalid("live_run is required"))
                .map(|live_run| t::v1::TaskLiveRun {
                    checkout: (!live_run.checkout.is_empty()).then_some(live_run.checkout),
                    machine: Some(live_run.machine),
                    agent: Some(live_run.agent),
                    liveness: Some(live_run.liveness),
                    terminal: Some(live_run.terminal),
                    diff: Some(live_run.diff),
                    result: Some(live_run.result),
                })?,
        },
        ChangeTaskAction::ClearLiveRun(c) => Cmd::ClearLiveRun {
            epoch: c.epoch,
            session: c.session,
        },
        ChangeTaskAction::Release(c) => Cmd::Release { epoch: c.epoch },
        ChangeTaskAction::Block(c) => Cmd::Block {
            epoch: c.epoch,
            reason: c.reason,
        },
        ChangeTaskAction::Unblock(_) => Cmd::Unblock,
        ChangeTaskAction::Reopen(_) => Cmd::Reopen,
        ChangeTaskAction::Cancel(_) => Cmd::Cancel,
        ChangeTaskAction::Assign(c) => Cmd::Assign { assignee: c.assignee },
        ChangeTaskAction::Needs(c) => Cmd::SetNeeds {
            needs: c.needs.iter().map(|id| task_thread(id)).collect::<RpcResult<_>>()?,
            completed: BTreeSet::new(),
        },
    };
    Ok(th::ThreadAction::Task { command, now_ms: 0 }.into())
}

fn content_out(content: &th::Content) -> RpcResult<api::Content> {
    let blocks = content
        .blocks
        .iter()
        .map(|block| {
            let value = serde_json::from_str(&block.data_json).map_err(invalid)?;
            Ok(api::Block {
                schema: block.schema.clone(),
                data: buffa::MessageField::some(value),
                ..Default::default()
            })
        })
        .collect::<RpcResult<_>>()?;
    Ok(api::Content {
        markdown: content.markdown.clone(),
        blocks,
        attachments: content
            .attachments
            .iter()
            .map(|file| api::MessageAttachment {
                id: file.id.clone(),
                name: file.name.clone(),
                media_type: file.content_type.clone(),
                size: file.size,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    })
}
fn schedule_spec(s: api::ScheduleSpec) -> RpcResult<board_domain::schedule::ScheduleSpec> {
    let target = match s.target.ok_or_else(|| invalid("schedule target required"))? {
        api::schedule_spec::Target::Channel(path) => ScheduleTarget::Post {
            channel: path.parse().map_err(invalid)?,
        },
        api::schedule_spec::Target::ThreadId(thread) => ScheduleTarget::Reply { thread },
    };
    let spec = ScheduleSpec {
        first_at_ms: s.first_at_ms,
        every_ms: s
            .every_ms
            .map(|n| std::num::NonZeroU64::new(n).ok_or_else(|| invalid("interval must be positive")))
            .transpose()?,
        times: s
            .times
            .map(|n| std::num::NonZeroU32::new(n).ok_or_else(|| invalid("times must be positive")))
            .transpose()?,
        until_ms: s.until_ms,
        target,
        content: content(s.content.into_option())?,
        labels: s.labels.into_iter().collect(),
    };
    spec.validate().map_err(invalid)?;
    Ok(spec)
}
fn schedule_out(view: board_domain::schedule::ScheduleView) -> RpcResult<api::Schedule> {
    let s = view.spec;
    let target = match s.target {
        ScheduleTarget::Post { channel } => api::schedule_spec::Target::Channel(channel.into()),
        ScheduleTarget::Reply { thread } => api::schedule_spec::Target::ThreadId(thread),
    };
    let spec = api::ScheduleSpec {
        first_at_ms: s.first_at_ms,
        every_ms: s.every_ms.map(|v| v.get()),
        times: s.times.map(|v| v.get()),
        until_ms: s.until_ms,
        target: Some(target),
        content: buffa::MessageField::some(content_out(&s.content)?),
        labels: s.labels.into_iter().collect(),
        ..Default::default()
    };
    let (state, due_at_ms) = match view.status {
        ScheduleStatus::Pending { due_at_ms } => (api::schedule::State::Pending, Some(due_at_ms)),
        ScheduleStatus::Delivering { due_at_ms } => (api::schedule::State::Delivering, Some(due_at_ms)),
        ScheduleStatus::Finished => (api::schedule::State::Finished, None),
        ScheduleStatus::Canceled => (api::schedule::State::Canceled, None),
        ScheduleStatus::AccessRevoked => (api::schedule::State::AccessRevoked, None),
    };
    let principal: String = match view.owner.principal {
        b::Principal::Person(id) | b::Principal::Workload(id) => id.into(),
    };
    let actor = match view.owner.profile {
        Some(p) => format!("{principal}+{p}"),
        None => principal,
    };
    Ok(api::Schedule {
        id: view.id,
        channel: view.channel.into(),
        spec: buffa::MessageField::some(spec),
        delivered: view.delivered,
        state: state.into(),
        due_at_ms,
        actor,
        ..Default::default()
    })
}
fn message_out(input: &th::Message) -> RpcResult<api::Message> {
    let content = input.content.as_option().map(content_out).transpose()?;
    Ok(api::Message {
        id: input.id.clone(),
        author: input.author.clone(),
        revision: input.revision,
        content: content.into(),
        labels: input
            .labels
            .as_option()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect(),
        mentions: input
            .mentions
            .as_option()
            .map_or_else(Vec::new, |mentions| mentions.values.clone()),
        ..Default::default()
    })
}
fn message_with_reactions(
    message: &th::Message,
    reactions: Option<&BTreeMap<String, BTreeSet<String>>>,
    actor: &str,
) -> RpcResult<api::Message> {
    let mut message = message_out(message)?;
    for (emoji, actors) in reactions.into_iter().flatten() {
        message.reactions.push(api::MessageReaction {
            emoji: emoji.clone(),
            count: u32::try_from(actors.len()).map_err(|_| invalid("reaction count overflow"))?,
            viewer_reacted: actors.contains(actor),
            ..Default::default()
        });
    }
    Ok(message)
}

fn thread_reactions(conversation: &th::Conversation, message: &str) -> BTreeMap<String, BTreeSet<String>> {
    conversation
        .reactions
        .iter()
        .find(|saved| saved.message_id == message)
        .map(|saved| {
            saved
                .reactions
                .iter()
                .map(|reaction| {
                    (
                        reaction.content.clone(),
                        reaction
                            .actors
                            .as_option()
                            .map(|actors| actors.values.iter().cloned().collect())
                            .unwrap_or_default(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}
fn lease_out(lease: &t::Lease) -> api::Lease {
    api::Lease {
        epoch: lease.epoch,
        holder: lease.holder.clone(),
        expires_at_ms: lease.expires_at_ms,
        ..Default::default()
    }
}
pub(crate) fn task_out(thread: &str, task: &t::Task) -> RpcResult<api::Task> {
    let (lease, reason) = match task.status().case() {
        Some(TaskStatusCase::Claimed(claimed)) => (claimed.lease.as_option().map(lease_out), None),
        Some(TaskStatusCase::Failed(failed)) => (None, Some(failed.reason.clone())),
        Some(TaskStatusCase::Blocked(blocked)) => (None, Some(blocked.reason.clone())),
        _ => (None, None),
    };
    Ok(api::Task {
        id: task_id(thread)?,
        thread_id: thread.to_owned(),
        state: task.status().as_str().into(),
        attempts: task.attempts(),
        assignee: task.assignee().map(str::to_owned),
        needs: task.needs().iter().map(|id| task_id(id)).collect::<RpcResult<_>>()?,
        lease: lease.into(),
        reason,
        session: task.session.clone(),
        permission: task.permission.as_option().map(task_permission_out).into(),
        live_run: task.live_run().map(task_live_run_out).into(),
        ..Default::default()
    })
}
fn task_permission_out(permission: &t::v1::TaskPermission) -> api::TaskPermission {
    api::TaskPermission {
        request_id: permission.request_id.clone().unwrap_or_default(),
        expires_at_ms: permission.expires_at_ms.unwrap_or_default(),
        epoch: permission.epoch,
        session: permission.session.clone(),
        tool_call: permission.tool_call.clone(),
        operation: permission.operation.clone().unwrap_or_default(),
        options: permission
            .options
            .iter()
            .map(|option| api::TaskPermissionOption {
                option_id: option.option_id.clone(),
                label: option.label.clone(),
                kind: option.kind.clone(),
                ..Default::default()
            })
            .collect(),
        response_option_id: permission.response_option_id.clone().unwrap_or_default(),
        response_cancelled: permission.response_cancelled.unwrap_or(false),
        ..Default::default()
    }
}
fn task_live_run_out(live_run: &t::v1::TaskLiveRun) -> api::TaskLiveRun {
    api::TaskLiveRun {
        checkout: live_run.checkout.clone().unwrap_or_default(),
        machine: live_run.machine.clone().unwrap_or_default(),
        agent: live_run.agent.clone().unwrap_or_default(),
        liveness: live_run.liveness.clone().unwrap_or_default(),
        terminal: live_run.terminal.clone().unwrap_or_default(),
        diff: live_run.diff.clone().unwrap_or_default(),
        result: live_run.result.clone().unwrap_or_default(),
        ..Default::default()
    }
}
fn write_out(receipt: WriteReceipt) -> api::WriteResponse {
    api::WriteResponse {
        thread_id: receipt.thread_id,
        message_id: receipt.message_id,
        revision: receipt.revision,
        lease: receipt.lease.as_ref().map(lease_out).into(),
        cursor: receipt.cursor.0,
        ..Default::default()
    }
}
fn filter(input: Option<api::Filter>) -> RpcResult<EventFilter> {
    let p = input.unwrap_or_default();
    if p.subtree && p.channel.is_none() {
        return Err(invalid("subtree needs a channel"));
    }
    let channel = p
        .channel
        .map(|s| {
            let path = s.parse::<b::ChannelPath>().map_err(invalid)?;
            Ok::<_, ConnectError>(if p.subtree {
                b::ChannelPattern::Subtree(path)
            } else {
                b::ChannelPattern::Exact(path)
            })
        })
        .transpose()?;
    Ok(EventFilter {
        channel,
        thread: p.thread_id,
        labels: p.labels.into_iter().collect(),
        mention: p.mention,
        author: p.author,
        text: p.text,
        kinds: p.kinds.into_iter().collect(),
        include_bookkeeping: p.include_bookkeeping,
        task_states: p.task_states.into_iter().collect(),
    })
}
fn filter_out(f: &EventFilter) -> api::Filter {
    let (channel, subtree) = match &f.channel {
        Some(b::ChannelPattern::Exact(path)) => (Some(path.as_str().into()), false),
        Some(b::ChannelPattern::Subtree(path)) => (Some(path.as_str().into()), true),
        _ => (None, false),
    };
    api::Filter {
        thread_id: f.thread.clone(),
        channel,
        subtree,
        labels: f.labels.clone().into_iter().collect(),
        mention: f.mention.clone(),
        author: f.author.clone(),
        text: f.text.clone(),
        include_bookkeeping: f.include_bookkeeping,
        kinds: f.kinds.iter().cloned().collect(),
        task_states: f.task_states.iter().cloned().collect(),
        ..Default::default()
    }
}
fn watcher(input: api::Watcher, caller: &board_runtime::access::Caller) -> RpcResult<board_domain::watcher::Watcher> {
    let target = match input.target.ok_or_else(|| invalid("watcher target required"))? {
        api::watcher::Target::NatsSubject(s) => Target::Nats(s),
        api::watcher::Target::HttpUrl(s) => Target::Http(s.parse().map_err(invalid)?),
    };
    let w = Watcher {
        id: input.id,
        filter: filter(input.filter.into_option())?,
        target,
        owner: caller.owner(),
    };
    w.validate().map_err(invalid)?;
    Ok(w)
}
fn watcher_out(w: &board_domain::watcher::Watcher) -> api::Watcher {
    let target = match &w.target {
        Target::Nats(s) => api::watcher::Target::NatsSubject(s.clone()),
        Target::Http(url) => api::watcher::Target::HttpUrl(url.to_string()),
    };
    api::Watcher {
        id: w.id.clone(),
        filter: buffa::MessageField::some(filter_out(&w.filter)),
        target: Some(target),
        ..Default::default()
    }
}
fn status_descriptor(value: board_domain::issue_status::StatusDescriptor) -> api::IssueStatusDescriptor {
    api::IssueStatusDescriptor {
        id: value.id,
        name: value.name,
        category: value.category,
        ..Default::default()
    }
}

fn workflow_step_status(value: board_domain::issue_status::StatusStepDescriptor) -> api::WorkflowStepStatus {
    api::WorkflowStepStatus {
        id: value.id,
        name: value.name,
        base_status: board_domain::workflow_step::WorkflowBaseStatus::from_id(value.base_status)
            .map(workflow::base_status_out)
            .unwrap_or(api::IssueStatus::Unspecified)
            .into(),
        category: value.category,
        position: value.position,
        ..Default::default()
    }
}
fn event_out(board: &str, input: FeedEvent) -> RpcResult<api::Event> {
    let mut out = api::Event {
        cursor: input.cursor.0,
        board_id: board.into(),
        actor: input.actor.unwrap_or_default(),
        ..Default::default()
    };
    match input.event {
        FeedPayload::Artifact {
            issue_id,
            channel,
            number,
            revision,
            kind,
        } => {
            out.thread_id = b::issue_thread_id(&issue_id);
            out.issue_id = Some(issue_id);
            out.channel = Some(channel.into());
            out.artifact_number = Some(number);
            out.artifact_revision = Some(revision);
            out.kind = kind;
        }
        FeedPayload::DuplicateRelationship {
            thread,
            channel,
            source_issue_id,
            canonical_issue_id,
            kind,
        } => {
            out.kind = kind;
            out.issue_id = b::thread_issue_id(&thread);
            out.thread_id = Some(thread);
            out.channel = Some(channel.into());
            out.relationship = Some(api::IssueRelationshipEvent {
                issue_id: source_issue_id,
                related_issue_id: canonical_issue_id,
                ..Default::default()
            })
            .into();
        }
        FeedPayload::IssueRelationship {
            thread,
            channel,
            change,
        } => {
            let (id, related) = change.endpoints();
            let mut detail = api::IssueRelationshipEvent {
                issue_id: id.into(),
                related_issue_id: related.into(),
                ..Default::default()
            };
            out.kind = change.kind().into();
            if let Some(board_domain::issue_relationships::RelationshipEventCase::ChildPlaced(event)) = change.event {
                detail.before_issue_id = event.before_issue_id;
                detail.previous_parent_issue_id = event.previous_parent_issue_id;
            }
            out.relationship = Some(detail).into();
            out.channel = Some(channel.into());
            out.issue_id = b::thread_issue_id(&thread);
            out.thread_id = Some(thread);
        }
        FeedPayload::IssueMetadata { .. } => {
            out.kind = "issue.metadata_changed".into();
        }
        FeedPayload::Issue {
            id,
            channel,
            kind,
            number,
            revision,
            status_change,
            current_status,
            ..
        } => {
            out.current_issue_status = current_status.map(status_descriptor).into();
            out.issue_status_change = status_change
                .map(|change| api::IssueStatusChange {
                    from: change.from.map(status_descriptor).into(),
                    to: Some(status_descriptor(change.to)).into(),
                    previous_state: change.previous_state,
                    previous_state_reason: change
                        .previous_state_reason
                        .map(|reason| api::PreviousIssueStateReason {
                            from: reason.from,
                            ..Default::default()
                        })
                        .into(),
                    from_step: change.from_step.map(workflow_step_status).into(),
                    to_step: change.to_step.map(workflow_step_status).into(),
                    ..Default::default()
                })
                .into();
            out.issue_number = Some(number);
            out.issue_revision = Some(revision);
            out.channel = Some(channel.into());
            out.kind = kind;
            out.thread_id = b::issue_thread_id(&id);
            out.issue_id = Some(id);
        }
        FeedPayload::Schedule { id, channel, kind } => {
            out.channel = Some(channel.into());
            out.kind = kind;
            out.schedule_id = Some(id);
        }
        FeedPayload::Thread(e) => {
            out.kind = e.change().map_or("", |change| change.kind()).into();
            match e
                .change()
                .and_then(|change| change.collaboration_action())
                .and_then(|action| action.action.as_ref())
            {
                Some(ConversationActionCase::AddReaction(reaction)) => {
                    out.reaction_emoji = Some(reaction.content.clone());
                }
                Some(ConversationActionCase::RemoveReaction(reaction)) => {
                    out.reaction_emoji = Some(reaction.content.clone());
                }
                _ => {}
            }
            out.message = buffa::MessageField::some(message_out(
                e.message()
                    .ok_or_else(|| invalid("thread event is missing its message"))?,
            )?);
            out.effective_labels = e.effective_labels().into_iter().collect();
            out.actor = e.actor.clone();
            out.thread_id = Some(e.thread_id.clone());
            out.channel = Some(e.channel.clone());
            out.task = e.task().map(|task| task_out(&e.thread_id, task)).transpose()?.into();
        }
        FeedPayload::Board(e) => {
            out.kind = e.kind().into();
            if let Some(b::BoardEventCase::ChannelCreated(event)) = e.event {
                out.channel = event
                    .path
                    .as_option()
                    .and_then(|path| b::ChannelPath::try_from(path).ok())
                    .map(|path| path.as_str().to_owned());
            }
        }
    }
    Ok(out)
}

impl Gateway {
    async fn write_from_context(
        &self,
        ctx: &RequestContext,
        board: &str,
        caller: &board_runtime::access::Caller,
        thread: &str,
        key: Option<String>,
        action: impl Into<NativeMessageWrite>,
    ) -> RpcResult<WriteReceipt> {
        Box::pin(self.try_write_from_context(ctx, board, caller, thread, key, action))
            .await?
            .ok_or_else(|| service_error(th::ThreadError::NoChange.into()))
    }

    async fn try_write_from_context(
        &self,
        ctx: &RequestContext,
        board: &str,
        caller: &board_runtime::access::Caller,
        thread: &str,
        key: Option<String>,
        input: impl Into<NativeMessageWrite>,
    ) -> RpcResult<Option<WriteReceipt>> {
        let NativeMessageWrite { action, attachment_ids } = input.into();
        let watcher = ctx
            .headers()
            .get("board-watcher")
            .map(|v| v.to_str())
            .transpose()
            .map_err(|_| invalid("invalid watcher metadata"))?;
        let header_key = ctx
            .headers()
            .get("idempotency-key")
            .map(|v| v.to_str())
            .transpose()
            .map_err(|_| invalid("invalid idempotency metadata"))?;
        if matches!((&key,header_key),(Some(body),Some(header)) if body!=header) {
            return Err(invalid("idempotency keys differ"));
        }
        let key = key.or_else(|| header_key.map(str::to_owned));
        let thread = if matches!(
            &action,
            th::ThreadAction::Post { .. } | th::ThreadAction::CreateTask { .. }
        ) {
            thread.to_owned()
        } else {
            Box::pin(self.store.resolve_thread_id(board, &caller.access, thread))
                .await
                .map_err(service_error)?
        };
        let result = match watcher {
            Some(id) => {
                if !attachment_ids.is_empty() {
                    return Err(invalid("watcher writes do not accept upload IDs"));
                }
                self.store
                    .write_watcher_message(board, caller, id, &thread, key, action)
                    .await
            }
            None => {
                self.store
                    .write_message_with_attachments(board, caller, &thread, key, action, attachment_ids)
                    .await
            }
        };
        match result {
            Ok(receipt) => Ok(Some(receipt)),
            Err(error)
                if error.chain().any(|cause| {
                    matches!(cause.downcast_ref::<th::ThreadError>(), Some(th::ThreadError::NoChange))
                }) =>
            {
                Ok(None)
            }
            Err(error) => Err(service_error(error)),
        }
    }
}

include!(concat!(env!("OUT_DIR"), "/observed_service.rs"));

impl Gateway {
    async fn handle_narrow_handle(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::NarrowHandleRequest>,
    ) -> ServiceResult<api::NarrowHandleResponse> {
        let p = input.to_owned_message();
        let can = p.can.into_iter().map(permission).collect::<RpcResult<_>>()?;
        let (access_token, expires_at) = self
            .narrow_handle_credential(&ctx, &p.board_id, &p.profile, can, p.ttl_seconds)
            .await?;
        Response::ok(api::NarrowHandleResponse {
            access_token,
            expires_at,
            ..Default::default()
        })
    }
    async fn handle_mutate_board(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::MutateBoardRequest>,
    ) -> ServiceResult<api::MutateBoardResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let action = match p.action.ok_or_else(|| invalid("board action is required"))? {
            MutateBoardAction::RegisterWatcher(w) => b::BoardAction::RegisterWatcher(Box::new(watcher(*w, &caller)?)),
            MutateBoardAction::RevokeWatcherId(id) => b::BoardAction::RevokeWatcher { id },
            MutateBoardAction::CreateName(name) => b::BoardAction::Create { name },
            MutateBoardAction::CreateChannel(path) => b::BoardAction::CreateChannel {
                path: path.try_into().map_err(invalid)?,
            },
            MutateBoardAction::Grant(g) => b::BoardAction::Grant(grant(*g)?),
            MutateBoardAction::RevokeGrantId(grant_id) => b::BoardAction::Revoke { grant_id },
            MutateBoardAction::SetConnectorSource(change) => {
                self.connector_source_change(&p.board_id, &caller, *change).await?
            }
            MutateBoardAction::SetConnectorSync(change) => {
                let channel = change.channel.parse::<b::ChannelPath>().map_err(invalid)?;
                let state = self.store.board_state(&p.board_id).await.map_err(service_error)?;
                if !caller.manages_connector_sync(&state, &channel) {
                    return Err(denied());
                }
                if !b::ConnectorSyncGrant::valid_key(&change.key) {
                    return Err(invalid(b::BoardError::InvalidConnectorSyncKey));
                }
                let workload_id: b::PrincipalId = change.workload_id.clone().try_into().map_err(invalid)?;
                if change.enabled {
                    let connector = self
                        .auth
                        .assignment_identity(&self.store, &p.board_id, &change.workload_id)
                        .await?;
                    if !connector.is_some_and(|identity| {
                        identity.access.principal == b::Principal::Workload(workload_id.clone())
                    }) {
                        return Err(invalid("connector requires a verified workload"));
                    }
                }
                b::BoardAction::SetConnectorSync(b::ConnectorSyncGrant {
                    channel,
                    workload_id,
                    key: change.key,
                    enabled: change.enabled,
                })
            }
        };
        let result = self
            .store
            .mutate_board(&p.board_id, &caller, action)
            .await
            .map_err(service_error)?;
        Response::ok(api::MutateBoardResponse {
            cursor: Cursor::from_position(&p.board_id, result.stream_position).0,
            ..Default::default()
        })
    }
    async fn handle_create_schedule(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CreateScheduleRequest>,
    ) -> ServiceResult<api::Schedule> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let mut spec = p.spec.into_option().ok_or_else(|| invalid("schedule spec required"))?;
        let attachment_ids = take_attachment_ids(spec.content.as_option_mut());
        let spec = schedule_spec(spec)?;
        let schedules = Box::pin(board_runtime::schedules::Schedules::open(&self.store))
            .await
            .map_err(service_error)?;
        let view = schedules
            .create_with_attachments(&p.board_id, &p.schedule_id, &caller, spec, attachment_ids)
            .await
            .map_err(service_error)?;
        Response::ok(schedule_out(view)?)
    }
    async fn handle_cancel_schedule(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CancelScheduleRequest>,
    ) -> ServiceResult<api::Schedule> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let schedules = Box::pin(board_runtime::schedules::Schedules::open(&self.store))
            .await
            .map_err(service_error)?;
        Response::ok(schedule_out(
            schedules
                .cancel(&p.board_id, &p.schedule_id, &caller)
                .await
                .map_err(service_error)?,
        )?)
    }
    async fn handle_get_schedule(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetScheduleRequest>,
    ) -> ServiceResult<api::Schedule> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let schedules = Box::pin(board_runtime::schedules::Schedules::open(&self.store))
            .await
            .map_err(service_error)?;
        Response::ok(schedule_out(
            schedules
                .get(&p.board_id, &p.schedule_id, &caller)
                .await
                .map_err(service_error)?,
        )?)
    }
    async fn handle_list_schedules(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListSchedulesRequest>,
    ) -> ServiceResult<api::ListSchedulesResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let service = Box::pin(board_runtime::schedules::Schedules::open(&self.store))
            .await
            .map_err(service_error)?;
        let results = service
            .list(&p.board_id, &caller, if p.limit == 0 { 100 } else { p.limit as usize })
            .await
            .map_err(service_error)?;
        let schedules = results.into_iter().map(schedule_out).collect::<RpcResult<_>>()?;
        Response::ok(api::ListSchedulesResponse {
            schedules,
            ..Default::default()
        })
    }
    async fn handle_register_schema(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::RegisterSchemaRequest>,
    ) -> ServiceResult<api::Schema> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, "").await?;
        tenant_access(&caller, b::Permission::Manage)?;
        let value = p
            .definition
            .into_option()
            .ok_or_else(|| invalid("schema definition required"))?;
        self.store
            .schemas
            .register(&p.reference, serde_json::to_value(&value).map_err(invalid)?)
            .await
            .map_err(service_error)?;
        Response::ok(api::Schema {
            reference: p.reference,
            definition: buffa::MessageField::some(value),
            ..Default::default()
        })
    }
    async fn handle_get_schema(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetSchemaRequest>,
    ) -> ServiceResult<api::Schema> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, "").await?;
        tenant_access(&caller, b::Permission::Read)?;
        let value = self.store.schemas.get(&p.reference).await.map_err(service_error)?;
        Response::ok(api::Schema {
            reference: p.reference,
            definition: buffa::MessageField::some(serde_json::from_value(value).map_err(invalid)?),
            ..Default::default()
        })
    }
    async fn handle_list_actors(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListActorsRequest>,
    ) -> ServiceResult<api::ListActorsResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let lookups = board_runtime::lookup::Lookups::open(&self.store)
            .await
            .map_err(service_error)?;
        let actors = lookups
            .actors(
                &p.board_id,
                &caller.access,
                p.handle.as_deref(),
                if p.limit == 0 { 100 } else { p.limit as usize },
            )
            .await
            .map_err(service_error)?;
        Response::ok(api::ListActorsResponse {
            actors,
            ..Default::default()
        })
    }
    async fn handle_list_watchers(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListWatchersRequest>,
    ) -> ServiceResult<api::ListWatchersResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let board = self.store.board_state(&p.board_id).await.map_err(service_error)?;
        if !board
            .resolve_board(&caller.access)
            .permissions
            .contains(&b::Permission::Manage)
        {
            return Err(denied());
        }
        let watchers = board.watchers().values().map(watcher_out).collect();
        Response::ok(api::ListWatchersResponse {
            watchers,
            ..Default::default()
        })
    }
    async fn handle_list_boards(
        &self,
        ctx: RequestContext,
        _: ServiceRequest<'_, api::ListBoardsRequest>,
    ) -> ServiceResult<api::ListBoardsResponse> {
        // Authenticate before the board IDs are looked up, as the other tenant-wide reads do.
        self.caller(&ctx, "").await?;
        let mut boards = Vec::new();
        for id in self.store.tenant_board_ids().await.map_err(service_error)? {
            // A board the caller has no role on is left out, not an error.
            let caller = match self.caller(&ctx, &id).await {
                Ok(caller) => caller,
                Err(e)
                    if matches!(
                        e.code,
                        ErrorCode::PermissionDenied | ErrorCode::Unauthenticated | ErrorCode::NotFound
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            let board = self.store.board_state(&id).await.map_err(service_error)?;
            let Some(name) = board.name() else { continue };
            if readable_channels(&board, &caller.access).next().is_some()
                || can_read_board_itself(&board, &caller.access)
            {
                boards.push(api::BoardSummary {
                    name: name.into(),
                    id,
                    ..Default::default()
                });
            }
        }
        boards.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Response::ok(api::ListBoardsResponse {
            boards,
            ..Default::default()
        })
    }
    async fn handle_get_board(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetBoardRequest>,
    ) -> ServiceResult<api::Board> {
        let request = input.to_owned_message();
        let id = request.board_id;
        let caller = self.caller(&ctx, &id).await?;
        let board = self.store.board_state(&id).await.map_err(service_error)?;
        let channels: Vec<_> = readable_channels(&board, &caller.access)
            .map(|s| s.as_str().to_owned())
            .collect();
        if channels.is_empty() && !can_read_board_itself(&board, &caller.access) {
            return Err(denied());
        }
        let mut response = api::Board {
            name: board.name().ok_or_else(|| missing("board not found"))?.into(),
            id,
            channels,
            connector_sources: connector_sources::visible(&board, &caller.access),
            ..Default::default()
        };
        if request.include_activity.unwrap_or_default() {
            let activity = Box::pin(Feed::new(&self.store).channel_activity(
                &response.id,
                &caller.access,
                &response.channels,
                || async { Ok(self.caller(&ctx, &response.id).await?.access) },
            ))
            .await
            .map_err(service_error)?;
            response.channel_activity = activity.into_iter().collect();
            response.viewer_actor = caller.actor();
        }
        Response::ok(response)
    }
    async fn handle_explain_access(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ExplainAccessRequest>,
    ) -> ServiceResult<api::AccessDecision> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let path = p.channel.parse::<b::ChannelPath>().map_err(invalid)?;
        let (decision, can_sync) = if let Some(key) = p.connector_key {
            if !b::ConnectorSyncGrant::valid_key(&key) {
                return Err(invalid(b::BoardError::InvalidConnectorSyncKey));
            }
            let state = self.store.board_state(&p.board_id).await.map_err(service_error)?;
            (
                state.resolve(&caller.access, &path),
                Some(caller.can_sync(&state, &path, &key)),
            )
        } else {
            (
                self.store
                    .channel_access(&p.board_id, &caller.access, &path)
                    .await
                    .map_err(service_error)?,
                None,
            )
        };
        Response::ok(api::AccessDecision {
            can_sync,
            deciding_pattern: decision.pattern.map(Into::into),
            deciding_grant_ids: decision.grant_ids,
            permissions: decision.permissions.into_iter().map(permission_out).collect(),
            ..Default::default()
        })
    }
    async fn handle_write_message(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::WriteMessageRequest>,
    ) -> ServiceResult<api::WriteResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let action = message_action(p.action.ok_or_else(|| invalid("message action is required"))?)?;
        let receipt = self
            .write_from_context(&ctx, &p.board_id, &caller, &p.thread_id, p.idempotency_key, action)
            .await?;
        Response::ok(write_out(receipt))
    }
    async fn handle_change_message_reaction(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ChangeMessageReactionRequest>,
    ) -> ServiceResult<api::Message> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let thread = Box::pin(self.store.resolve_thread_id(&p.board_id, &caller.access, &p.thread_id))
            .await
            .map_err(service_error)?;
        let action = th::ThreadAction::React {
            message: p.message_id.clone(),
            emoji: p.emoji.try_into().map_err(invalid)?,
            remove: p.remove,
        };
        Box::pin(self.try_write_from_context(&ctx, &p.board_id, &caller, &thread, p.idempotency_key, action)).await?;
        let state = self
            .store
            .read_thread(&p.board_id, &caller, &thread)
            .await
            .map_err(service_error)?;
        let message = state
            .message(&p.message_id)
            .filter(|message| !message.is_deleted())
            .ok_or_else(|| missing("message not found"))?;
        let reactions = thread_reactions(state.conversation(), &message.id);
        Response::ok(message_with_reactions(message, Some(&reactions), &caller.actor())?)
    }
    async fn handle_list_threads(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListThreadsRequest>,
    ) -> ServiceResult<api::ListThreadsResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let lookups = board_runtime::lookup::Lookups::open(&self.store)
            .await
            .map_err(service_error)?;
        let channel = match p.channel.as_str() {
            "" => b::ChannelPattern::Everywhere,
            pattern => b::ChannelPattern::try_from(pattern.to_owned()).map_err(invalid)?,
        };
        let labels = p
            .label
            .iter()
            .map(|term| LabelFilter::parse_native(term))
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let threads = lookups
            .search_threads_with_labels(
                &p.board_id,
                &caller.access,
                &channel,
                p.text.as_deref(),
                &labels,
                if p.limit == 0 { 50 } else { p.limit as usize },
            )
            .await
            .map_err(service_error)?;
        let actor = caller.actor();
        let threads = threads
            .into_iter()
            .map(|s| {
                Ok(api::ThreadSummary {
                    thread_id: s.thread,
                    channel: s.channel.as_str().to_owned(),
                    root: buffa::MessageField::some(message_with_reactions(&s.root, Some(&s.root_reactions), &actor)?),
                    message_count: s.message_count as u64,
                    ..Default::default()
                })
            })
            .collect::<RpcResult<_>>()?;
        Response::ok(api::ListThreadsResponse {
            threads,
            ..Default::default()
        })
    }
    async fn handle_get_thread(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetThreadRequest>,
    ) -> ServiceResult<api::Thread> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let mut p = p;
        p.thread_id = Box::pin(self.store.resolve_thread_id(&p.board_id, &caller.access, &p.thread_id))
            .await
            .map_err(service_error)?;
        let (state, permissions) = self
            .store
            .read_thread_with_permissions(&p.board_id, &caller, &p.thread_id)
            .await
            .map_err(service_error)?;
        let actor = caller.actor();
        let locked = state.conversation().locked;
        let can_label = can_label_message(&permissions, locked);
        let messages = state
            .message_order
            .iter()
            .map(|id| {
                state
                    .message(id)
                    .ok_or_else(|| ConnectError::new(ErrorCode::Internal, "inconsistent message order"))
                    .and_then(|message| {
                        let reactions = thread_reactions(state.conversation(), id);
                        let mut out = message_with_reactions(message, Some(&reactions), &actor)?;
                        if !message.is_deleted() {
                            out.can_edit = can_edit_message(&permissions, locked, &actor, Some(&message.author));
                            out.can_label = can_label;
                        }
                        Ok(out)
                    })
            })
            .collect::<RpcResult<_>>()?;
        let task_access = if p.include_task_access {
            self.store
                .native_task_access(&p.board_id, &caller, &state, &permissions)
                .await
                .map_err(service_error)?
                .map(|access| api::TaskLeaseAccess {
                    can_claim: access.can_claim,
                    can_manage_lease: access.can_manage_lease,
                    can_assign: access.can_assign,
                    can_edit_needs: access.can_edit_needs,
                    can_complete: access.can_complete,
                    can_block: access.can_block,
                    can_unblock: access.can_unblock,
                    can_reopen: access.can_reopen,
                    can_cancel: access.can_cancel,
                    can_answer_permission: access.can_answer_permission,
                    ..Default::default()
                })
        } else {
            None
        };
        Response::ok(api::Thread {
            thread_id: p.thread_id.clone(),
            channel: state
                .channel
                .as_deref()
                .ok_or_else(|| missing("thread not found"))?
                .to_owned(),
            messages,
            task: state
                .task()
                .map(|task| task_out(&p.thread_id, task))
                .transpose()?
                .into(),
            task_access: task_access.into(),
            ..Default::default()
        })
    }
    async fn handle_change_task(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ChangeTaskRequest>,
    ) -> ServiceResult<api::WriteResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let action = task_action(p.action.ok_or_else(|| invalid("task action is required"))?)?;
        let thread = if p.task_id.is_empty() && matches!(action.action, th::ThreadAction::CreateTask { .. }) {
            String::new()
        } else {
            task_thread(&p.task_id)?
        };
        let receipt = self
            .write_from_context(&ctx, &p.board_id, &caller, &thread, p.idempotency_key, action)
            .await?;
        Response::ok(task_write_out(receipt)?)
    }
    async fn handle_create_plan(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CreatePlanRequest>,
    ) -> ServiceResult<api::CreatePlanResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let tasks = p
            .tasks
            .into_iter()
            .map(|t| {
                let needs = t
                    .needs
                    .into_iter()
                    .map(|n| {
                        match n
                            .reference
                            .ok_or_else(|| invalid("missing plan dependency reference"))?
                        {
                            api::plan_need::Reference::Key(k) => Ok(PlanNeed::Key(k)),
                            api::plan_need::Reference::TaskId(id) => Ok(PlanNeed::ThreadId(task_thread(&id)?)),
                        }
                    })
                    .collect::<RpcResult<_>>()?;
                Ok(PlanTask {
                    key: t.key,
                    text: t.text,
                    labels: t.labels.into_iter().collect(),
                    needs,
                    assignee: t.assignee,
                })
            })
            .collect::<RpcResult<Vec<_>>>()?;
        let queue = TaskQueue::open(&self.store).await.map_err(service_error)?;
        let thread_ids = queue
            .create_plan(&p.board_id, &caller, &p.channel, &p.idempotency_key, tasks)
            .await
            .map_err(service_error)?;
        Response::ok(api::CreatePlanResponse {
            task_ids: thread_ids.iter().map(|id| task_id(id)).collect::<RpcResult<_>>()?,
            ..Default::default()
        })
    }
    async fn handle_claim_next(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ClaimNextRequest>,
    ) -> ServiceResult<api::ClaimNextResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        p.channel.parse::<b::ChannelPath>().map_err(invalid)?;
        if p.lease_ms == 0 {
            return Err(invalid(
                "leaseMs is required: how long the claim's lease lasts, in milliseconds",
            ));
        }
        let req = ClaimNext {
            actor: caller.actor(),
            channel: p.channel,
            labels: p.labels.into_iter().collect(),
            lease_ms: p.lease_ms,
            wait_ms: p.wait_ms,
            idempotency_key: p.idempotency_key.unwrap_or_else(|| ulid::Ulid::generate().to_string()),
        };
        let queue = TaskQueue::open(&self.store).await.map_err(service_error)?;
        let mut out = api::ClaimNextResponse::default();
        if let Some((id, _state)) = queue
            .claim_next_checked(&p.board_id, &req, || async {
                let refreshed = self.caller(&ctx, &p.board_id).await?;
                anyhow::ensure!(refreshed.actor() == req.actor, denied());
                Ok(refreshed)
            })
            .await
            .map_err(service_error)?
        {
            let receipt = self
                .store
                .claim_receipt(&p.board_id, &id, &req.actor, &req.idempotency_key)
                .await
                .map_err(service_error)?;
            let refreshed = self.caller(&ctx, &p.board_id).await?;
            if refreshed.actor() != req.actor {
                return Err(denied());
            }
            let rights = self
                .store
                .board_state(&p.board_id)
                .await
                .map_err(service_error)?
                .resolve(&refreshed.access, &req.channel.parse().map_err(invalid)?);
            if !rights.allows_reply() {
                return Err(denied());
            }
            out.lease = receipt.lease.as_ref().map(lease_out).into();
            out.claimed = buffa::MessageField::some(task_write_out(receipt)?);
        }
        Response::ok(out)
    }
    async fn handle_read_events(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReadEventsRequest>,
    ) -> ServiceResult<api::ReadEventsResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let selector = filter(p.filter.into_option())?;
        let after = p.after.map(Cursor);
        if p.recent && after.is_some() {
            return Err(invalid("recent cannot be combined with after"));
        }
        let message_filter = p.message_filter.into_option();
        if !p.recent && message_filter.is_some() {
            return Err(invalid("messageFilter requires recent"));
        }
        let message_filter = message_filter
            .map(|message_filter| -> RpcResult<_> {
                let labels = message_filter
                    .label
                    .iter()
                    .map(|term| LabelFilter::parse_native(term))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(invalid)?;
                Ok(RecentMessageFilter::new(message_filter.text.as_deref(), labels))
            })
            .transpose()?;
        let feed = Feed::new(&self.store);
        let limit = if p.limit == 0 { 50 } else { p.limit as usize };
        let authenticate = || async { Ok(self.caller(&ctx, &p.board_id).await?.access) };
        let remote = issue_relationships::RequestCallers(self, &ctx);
        let events = if p.recent {
            Box::pin(feed.read_recent_scoped(
                &p.board_id,
                &caller.access,
                &selector,
                RecentFeedPage {
                    limit,
                    message_filter: message_filter.as_ref(),
                },
                authenticate,
                Some(&remote),
            ))
            .await
        } else {
            Box::pin(feed.read_scoped(
                &p.board_id,
                &caller.access,
                board_runtime::feed::FeedPage {
                    after: after.as_ref(),
                    limit,
                },
                &selector,
                authenticate,
                Some(&remote),
            ))
            .await
        }
        .map_err(service_error)?;
        let events = events
            .into_iter()
            .map(|e| event_out(&p.board_id, e))
            .collect::<RpcResult<Vec<_>>>()?;
        let cursor = events
            .last()
            .map(|e| e.cursor.clone())
            .or_else(|| after.map(|c| c.0))
            .unwrap_or_default();
        Response::ok(api::ReadEventsResponse {
            events,
            cursor,
            ..Default::default()
        })
    }
    async fn handle_wait(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::WaitRequest>,
    ) -> ServiceResult<api::WaitResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let selector = filter(p.filter.into_option())?;
        let after = p.after.map(Cursor);
        if after.is_some() && p.after_message_id.is_some() {
            return Err(invalid("choose either a cursor or a message anchor"));
        }
        let mut selector = selector;
        let after = if let Some(message) = p.after_message_id {
            let anchor = board_runtime::lookup::Lookups::open(&self.store)
                .await
                .map_err(service_error)?
                .message(&p.board_id, &caller.access, &message)
                .await
                .map_err(service_error)?
                .ok_or_else(|| missing("message not found"))?;
            if let Some(id) = &selector.thread {
                let requested = Box::pin(self.store.resolve_thread_id(&p.board_id, &caller.access, id))
                    .await
                    .map_err(service_error)?;
                if requested != anchor.thread {
                    return Err(invalid("message is outside requested thread"));
                }
            }
            selector.thread = Some(anchor.thread);
            Some(anchor.cursor)
        } else {
            after
        };
        let mut tail = Feed::new(&self.store)
            .tail_scoped(&p.board_id, &caller.access, after.as_ref(), &selector)
            .await
            .map_err(service_error)?;
        let event = match tokio::time::timeout(
            Duration::from_millis(p.timeout_ms),
            tail.next_scoped(
                || async { Ok(self.caller(&ctx, &p.board_id).await?.access) },
                Some(&issue_relationships::RequestCallers(self, &ctx)),
            ),
        )
        .await
        {
            Ok(item) => Some(item.map_err(service_error)?),
            Err(_) => None,
        };
        let event = event.map(|e| event_out(&p.board_id, e)).transpose()?;
        let cursor = event
            .as_ref()
            .map(|e| e.cursor.clone())
            .or_else(|| after.map(|c| c.0))
            .unwrap_or_default();
        Response::ok(api::WaitResponse {
            event: event.into(),
            cursor,
            ..Default::default()
        })
    }
    async fn handle_tail(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::TailRequest>,
    ) -> ServiceResult<ServiceStream<api::Event>> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let selector = filter(p.filter.into_option())?;
        let after = p.after.map(Cursor);
        let gateway = self.clone();
        let board = p.board_id;
        let mut tail = Feed::new(&gateway.store)
            .tail_scoped(&board, &caller.access, after.as_ref(), &selector)
            .await
            .map_err(service_error)?;
        let stream = async_stream::try_stream! {
            loop {
                let result = tail.next_scoped(||async{Ok(gateway.caller(&ctx,&board).await?.access)}, Some(&issue_relationships::RequestCallers(&gateway, &ctx)))
                    .await.map_err(service_error).and_then(|event| event_out(&board, event));
                if let Err(error) = &result {
                    crate::telemetry::tail_error(error);
                }
                yield result?;
            }
        };
        Response::ok(Box::pin(stream))
    }
}
