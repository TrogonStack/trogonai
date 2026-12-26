//! Read-only schedule timing over the same principal-scoped NATS binding as commands.

use std::sync::Arc;

use async_nats::{Client, Subscriber, client::PublishErrorKind, jetstream::kv};
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Any;
use futures::{StreamExt, future::BoxFuture};
use trogon_decider_nats_server::{
    QueryDispatcher, QueryEndpoint, QueryEndpointError, QueryHandler, QueryReply, QueryRequest, SubjectPrefix,
    TenantPosition,
};
use trogon_decider_runtime::CommandPrincipal;
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_proto::scheduler::schedules::queries_v1::{
    GetScheduleRequest, GetScheduleResponse, ListSchedulesRequest, ListSchedulesResponse, ScheduleSummary,
};

use crate::{
    GetSchedule, Schedule, ScheduleEventSchedule, ScheduleId, ScheduleOwner, SchedulerError, get_schedule_for_owner,
    list_schedules_for_owner,
};

/// Failures binding a query endpoint or sending its reply.
#[derive(Debug, thiserror::Error)]
pub enum QueryHostError {
    #[error(transparent)]
    Endpoint(#[from] QueryEndpointError),
    #[error("failed to subscribe to schedule queries: {0}")]
    Subscribe(#[from] async_nats::SubscribeError),
    #[error("failed to answer schedule query: {0}")]
    Publish(#[from] async_nats::PublishError),
}

/// Owner-scoped GetSchedule and ListSchedules requests over the KV read model.
pub struct ScheduleQueryHost {
    client: Client,
    get: Subscription,
    list: Subscription,
}

impl ScheduleQueryHost {
    /// Subscribe to both methods under the command host's prefix.
    /// The tenant account must restrict each caller's publish permissions to
    /// its own `{prefix}.{kind}.{id}.ScheduleQueryService` methods.
    pub async fn subscribe(client: Client, prefix: SubjectPrefix, bucket: kv::Store) -> Result<Self, QueryHostError> {
        let get = Subscription::bind(&client, prefix.clone(), bucket.clone(), Method::Get).await?;
        let list = Subscription::bind(&client, prefix, bucket, Method::List).await?;
        Ok(Self { client, get, list })
    }

    /// Answer requests until either subscription closes or a reply fails.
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
    async fn bind(
        client: &Client,
        prefix: SubjectPrefix,
        bucket: kv::Store,
        method: Method,
    ) -> Result<Self, QueryHostError> {
        let name = match method {
            Method::Get => "GetSchedule",
            Method::List => "ListSchedules",
        };
        let endpoint = QueryEndpoint::new(prefix, TenantPosition::Absent, "ScheduleQueryService", name)?;
        let messages = client
            .queue_subscribe(endpoint.subscription().to_owned(), "scheduler".into())
            .await?;
        let dispatcher = QueryDispatcher::new(Arc::new(Handler {
            endpoint,
            bucket,
            method,
        }));
        Ok(Self { messages, dispatcher })
    }

    async fn serve(mut self, client: &Client) -> Result<(), QueryHostError> {
        while let Some(message) = self.messages.next().await {
            let Some(inbox) = message.reply else { continue };
            let reply = self
                .dispatcher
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
                    "SCHEDULE_REPLY_TOO_LARGE",
                    "schedule reply exceeds the NATS payload limit",
                );
                client
                    .publish_with_headers(inbox, reply.headers(), reply.into_body().into())
                    .await?;
            }
        }
        Ok(())
    }
}

enum Method {
    Get,
    List,
}

struct Handler {
    endpoint: QueryEndpoint,
    bucket: kv::Store,
    method: Method,
}

impl QueryHandler for Handler {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        Box::pin(async move {
            let owner = ScheduleOwner::from_principal(principal);
            match self.method {
                Method::Get => {
                    let input = match GetScheduleRequest::decode_from_slice(request.payload()) {
                        Ok(input) => input,
                        Err(error) => return QueryReply::invalid_request(&error),
                    };
                    let id = match ScheduleId::parse(&input.schedule_id) {
                        Ok(id) => id,
                        Err(error) => return QueryReply::invalid_request(&error),
                    };
                    match get_schedule_for_owner(&self.bucket, owner, GetSchedule::new(id)).await {
                        Ok(Some(row)) => QueryReply::response(&GetScheduleResponse {
                            schedule: MessageField::some(summary(row)),
                            ..GetScheduleResponse::default()
                        }),
                        Ok(None) => refusal(Code::NOT_FOUND, "SCHEDULE_NOT_FOUND", "schedule not found"),
                        Err(error) => unavailable(error),
                    }
                }
                Method::List => {
                    if let Err(error) = ListSchedulesRequest::decode_from_slice(request.payload()) {
                        return QueryReply::invalid_request(&error);
                    }
                    match list_schedules_for_owner(&self.bucket, owner).await {
                        Ok(rows) => QueryReply::response(&ListSchedulesResponse {
                            schedules: rows.into_iter().map(summary).collect(),
                        }),
                        Err(error) => unavailable(error),
                    }
                }
            }
        })
    }
}

fn summary(row: Schedule) -> ScheduleSummary {
    ScheduleSummary {
        enabled: row.is_enabled(),
        schedule_id: row.id,
        completed: row.completed,
        next_occurrence_at: row.next_occurrence_at.as_ref().map(timestamp_from_datetime).into(),
        last_occurrence_at: row.last_occurrence_at.as_ref().map(timestamp_from_datetime).into(),
        every_starts_at: match &row.schedule {
            ScheduleEventSchedule::Every { starts_at, .. } => starts_at.as_ref().map(timestamp_from_datetime).into(),
            _ => Default::default(),
        },
        ..ScheduleSummary::default()
    }
}

fn unavailable(error: SchedulerError) -> QueryReply {
    tracing::warn!(%error, "failed to read schedule projection");
    refusal(
        Code::UNAVAILABLE,
        "STORAGE_UNAVAILABLE",
        "schedule projection unavailable",
    )
}

fn refusal(code: Code, reason: &str, message: &str) -> QueryReply {
    let info = ErrorInfo {
        reason: reason.to_owned(),
        domain: "scheduler.schedules".to_owned(),
        ..ErrorInfo::default()
    };
    QueryReply::from_status(Status {
        code: code as i32,
        message: message.to_owned(),
        details: vec![Any::pack(&info, <ErrorInfo as buffa::MessageName>::TYPE_URL)],
    })
}
