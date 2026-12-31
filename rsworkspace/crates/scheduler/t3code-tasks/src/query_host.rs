//! Owner-scoped task reads over the same principal-scoped binding as commands.

use std::sync::Arc;

use async_nats::{Client, Message, Subscriber, client::PublishErrorKind};
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Any;
use futures::{StreamExt as _, TryStreamExt as _, future::BoxFuture};
use trogon_decider_nats_server::{
    QueryDispatcher, QueryEndpoint, QueryEndpointError, QueryHandler, QueryReply, QueryRequest, SubjectPrefix,
    TenantPosition,
};
use trogon_decider_runtime::CommandPrincipal;
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_t3code_tasks_proto::GetTaskRequestTask;
use trogonai_t3code_tasks_proto::queries_v1alpha1::{
    GetTaskRequest, GetTaskResponse, ListTasksRequest, ListTasksResponse, TaskSummary, TaskView,
};

use crate::commands::TaskRefusalError;
use crate::commands::domain::{TaskId, TaskKey, TaskStreamId};
use crate::commands::state::TaskStateView;
use crate::constants::{ERROR_DOMAIN, GET_TASK, LIST_TASKS, PREFIX, QUERY_CONCURRENCY, QUERY_SERVICE, QUEUE_GROUP};
use crate::projection::{Tasks, row_state};
use crate::reply_subject::safe_reply;

#[derive(Debug, thiserror::Error)]
pub enum QueryHostError {
    #[error(transparent)]
    Prefix(#[from] trogon_nats::SubjectTokenViolationError),
    #[error(transparent)]
    Endpoint(#[from] QueryEndpointError),
    #[error("failed to subscribe to task queries: {0}")]
    Subscribe(#[from] async_nats::SubscribeError),
    #[error("failed to answer task query: {0}")]
    Publish(#[from] async_nats::PublishError),
}

/// GetTask and ListTasks under the command host's prefix.
pub struct TaskQueryHost {
    client: Client,
    get: Subscription,
    list: Subscription,
}

impl TaskQueryHost {
    pub async fn subscribe(client: Client, tasks: Tasks) -> Result<Self, QueryHostError> {
        let get = Subscription::bind(&client, tasks.clone(), Method::Get).await?;
        let list = Subscription::bind(&client, tasks, Method::List).await?;
        Ok(Self { client, get, list })
    }

    pub async fn serve(self) -> Result<(), QueryHostError> {
        tokio::select! {
            result = self.get.serve(&self.client) => result,
            result = self.list.serve(&self.client) => result,
        }
    }
}

struct Subscription {
    messages: Subscriber,
    dispatcher: QueryDispatcher,
}

impl Subscription {
    async fn bind(client: &Client, tasks: Tasks, method: Method) -> Result<Self, QueryHostError> {
        let name = match method {
            Method::Get => GET_TASK,
            Method::List => LIST_TASKS,
        };
        let endpoint = QueryEndpoint::new(SubjectPrefix::new(PREFIX)?, TenantPosition::Absent, QUERY_SERVICE, name)?;
        let messages = client
            .queue_subscribe(endpoint.subscription().to_owned(), QUEUE_GROUP.into())
            .await?;
        let dispatcher = QueryDispatcher::new(Arc::new(Handler {
            endpoint,
            tasks,
            method,
        }));
        Ok(Self { messages, dispatcher })
    }

    async fn serve(self, client: &Client) -> Result<(), QueryHostError> {
        let dispatcher = &self.dispatcher;
        self.messages
            .map(Ok)
            .try_for_each_concurrent(QUERY_CONCURRENCY, |message| answer(client, dispatcher, message))
            .await
    }
}

async fn answer(client: &Client, dispatcher: &QueryDispatcher, message: Message) -> Result<(), QueryHostError> {
    let Some(inbox) = safe_reply(message.reply) else {
        return Ok(());
    };
    let reply = dispatcher
        .dispatch(message.subject.as_str(), &message.payload, message.headers.as_ref())
        .await;
    if let Err(error) = client
        .publish_with_headers(inbox.clone(), reply.headers(), reply.into_body().into())
        .await
    {
        if error.kind() != PublishErrorKind::MaxPayloadExceeded {
            return Err(error.into());
        }
        let reply = refusal(
            Code::RESOURCE_EXHAUSTED,
            "TASK_REPLY_TOO_LARGE",
            "task reply exceeds the NATS payload limit",
        );
        client
            .publish_with_headers(inbox, reply.headers(), reply.into_body().into())
            .await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Method {
    Get,
    List,
}

struct Handler {
    endpoint: QueryEndpoint,
    tasks: Tasks,
    method: Method,
}

impl QueryHandler for Handler {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        Box::pin(async move {
            match self.method {
                Method::Get => self.get(principal, request.payload()).await,
                Method::List => self.list(principal, request.payload()).await,
            }
        })
    }
}

impl Handler {
    async fn get(&self, principal: &CommandPrincipal, payload: &[u8]) -> QueryReply {
        let input = match GetTaskRequest::decode_from_slice(payload) {
            Ok(input) => input,
            Err(error) => return QueryReply::invalid_request(&error),
        };
        let task = match &input.task {
            Some(GetTaskRequestTask::TaskId(id)) => match TaskId::parse(id) {
                Ok(task) => task,
                Err(error) => return QueryReply::invalid_request(&error),
            },
            // Only one rule has ever assigned ids, so the key still leads to its task.
            Some(GetTaskRequestTask::TaskKey(key)) => match TaskKey::parse(key) {
                Ok(key) => key.task_id(),
                Err(error) => return QueryReply::invalid_request(&error),
            },
            None => return QueryReply::invalid_request(&std::io::Error::other("no task is named")),
        };
        let key = TaskStreamId::new(principal.clone(), task);
        let row = match self.tasks.refresh(&key).await {
            Ok(row) => row,
            Err(error) => return unavailable(error),
        };
        let revision = row.revision;
        match row_state(row) {
            Ok(state) if state.is_present() => QueryReply::response(&GetTaskResponse {
                task: MessageField::some(view(&key, &state, revision)),
            }),
            // Another owner's task, a removed one and a missing one answer the same.
            Ok(_) => refusal(
                Code::NOT_FOUND,
                TaskRefusalError::NotFound.reason_code(),
                "task not found",
            ),
            Err(error) => unavailable(error),
        }
    }

    async fn list(&self, principal: &CommandPrincipal, payload: &[u8]) -> QueryReply {
        if let Err(error) = ListTasksRequest::decode_from_slice(payload) {
            return QueryReply::invalid_request(&error);
        }
        match self.tasks.list(principal).await {
            Ok(rows) => QueryReply::response(&ListTasksResponse {
                tasks: rows
                    .into_iter()
                    .map(|(key, state, revision)| summary(view(&key, &state, revision)))
                    .collect(),
            }),
            Err(error) => unavailable(error),
        }
    }
}

fn view(key: &TaskStreamId, state: &TaskStateView, revision: u64) -> TaskView {
    TaskView {
        identity: state.identity.clone(),
        definition: state.definition.clone(),
        enabled: state.enabled(),
        schedule_id: key.schedule_id(state.timer_revision()).to_string(),
        timer_status: state.timer_status.clone(),
        active_run: state.active_run.clone(),
        last_run: state.last_run.clone(),
        run_count: state.run_count(),
        revision,
    }
}

fn summary(task: TaskView) -> TaskSummary {
    let definition = task.definition.as_option().cloned().unwrap_or_default();
    TaskSummary {
        identity: task.identity,
        title: definition.title,
        project_id: definition.project_id,
        thread_id: definition.thread_id,
        trigger: definition.trigger,
        enabled: task.enabled,
        schedule_id: task.schedule_id,
        timer_status: task.timer_status,
        active_run: task.active_run,
        last_run: task.last_run,
        run_count: task.run_count,
        revision: task.revision,
    }
}

fn unavailable(error: impl std::error::Error) -> QueryReply {
    tracing::warn!(%error, "failed to read the task read model");
    refusal(Code::UNAVAILABLE, "STORAGE_UNAVAILABLE", "task read model unavailable")
}

fn refusal(code: Code, reason: &str, message: &str) -> QueryReply {
    let info = ErrorInfo {
        reason: reason.to_owned(),
        domain: ERROR_DOMAIN.to_owned(),
        ..ErrorInfo::default()
    };
    QueryReply::from_status(Status {
        code: code as i32,
        message: message.to_owned(),
        details: vec![Any::pack(&info, ErrorInfo::TYPE_URL)],
    })
}
