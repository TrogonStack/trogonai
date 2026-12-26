use super::*;
use chrono::{SubsecRound, TimeDelta, Utc};
use trogon_decider_runtime::CommandExecution;
use trogon_scheduler::query_host::{ScheduleQueryHost, ScheduleReadModel};
use trogon_scheduler::{PauseSchedule, RecordScheduleOccurrence, ScheduleNextOccurrence, Store};
#[cfg(feature = "postgres")]
use trogon_scheduler::{PostgresSchedulesProjection, PostgresUrl, SchedulesProjector};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::scheduler::schedules::queries_v1::{
    GetScheduleRequest, GetScheduleResponse, ListSchedulesRequest, ListSchedulesResponse,
};

#[cfg(feature = "postgres")]
#[path = "../support/postgres.rs"]
mod postgres;

const GET: &str = "t3code.scheduler.v1.agent.alice.ScheduleQueryService.GetSchedule";
const LIST: &str = "t3code.scheduler.v1.agent.alice.ScheduleQueryService.ListSchedules";

fn owner(name: &str) -> ScheduleOwner {
    ScheduleOwner::from_principal(&CommandPrincipal::new(
        PrincipalKind::Agent,
        PrincipalId::new(name).unwrap(),
    ))
}

async fn get(client: &Client, schedule_id: String) -> Message {
    let request = GetScheduleRequest { schedule_id };
    client.request(GET, request.encode_to_vec().into()).await.unwrap()
}

/// The read model a scenario runs against. Every scenario has to hold for each of them.
enum Backend {
    NatsKv,
    #[cfg(feature = "postgres")]
    Postgres {
        container:
            Box<testcontainers_modules::testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>>,
        store: PostgresSchedulesProjection,
    },
}

impl Backend {
    #[cfg(feature = "postgres")]
    async fn postgres() -> Self {
        let (container, store) = postgres::start().await;
        Self::Postgres {
            container: Box::new(container),
            store,
        }
    }

    fn read_model(&self, store: &Store) -> ScheduleReadModel {
        match self {
            Self::NatsKv => store.schedules_bucket.clone().into(),
            #[cfg(feature = "postgres")]
            Self::Postgres { store, .. } => store.clone().into(),
        }
    }

    /// Waits until the read model holds every recorded event.
    async fn settle(&self, _client: &Client) {
        match self {
            // The event store projects before a command returns.
            Self::NatsKv => {}
            #[cfg(feature = "postgres")]
            Self::Postgres { store, .. } => SchedulesProjector::new(store.clone())
                .catch_up(&async_nats::jetstream::new(_client.clone()))
                .await
                .unwrap(),
        }
    }

    async fn stop(&self, client: &Client) {
        match self {
            Self::NatsKv => {
                async_nats::jetstream::new(client.clone())
                    .delete_key_value(trogon_scheduler::SCHEDULES_BUCKET)
                    .await
                    .unwrap();
            }
            #[cfg(feature = "postgres")]
            Self::Postgres { container, .. } => container.stop_with_timeout(Some(0)).await.unwrap(),
        }
    }
}

macro_rules! for_each_read_model {
    ($($scenario:ident => $kv:ident, $postgres:ident;)+) => {$(
        #[tokio::test]
        async fn $kv() {
            $scenario(Backend::NatsKv).await;
        }

        #[cfg(feature = "postgres")]
        #[tokio::test]
        async fn $postgres() {
            $scenario(Backend::postgres().await).await;
        }
    )+};
}

for_each_read_model! {
    owners_see_projected_times_and_no_foreign_schedules =>
        kv_queries_show_the_owners_projected_times_and_hide_other_schedules,
        postgres_queries_show_the_owners_projected_times_and_hide_other_schedules;
    owners_read_back_every_definition =>
        kv_queries_return_every_recorded_definition,
        postgres_queries_return_every_recorded_definition;
    an_oversized_list_is_refused =>
        a_kv_list_larger_than_the_nats_payload_limit_does_not_stop_the_query_host,
        a_postgres_list_larger_than_the_nats_payload_limit_does_not_stop_the_query_host;
    an_unreachable_read_model_is_unavailable =>
        queries_are_unavailable_without_the_kv_bucket,
        queries_are_unavailable_without_postgres;
}

async fn owners_see_projected_times_and_no_foreign_schedules(backend: Backend) {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let alice = owner("alice").schedule_id(1);
    let bob = owner("bob").schedule_id(1);
    let commands = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store.clone(),
        |_, _| true,
    )
    .await
    .unwrap();
    let command_task = tokio::spawn(commands.serve());
    let host = ScheduleQueryHost::subscribe(
        client.clone(),
        SubjectPrefix::new("t3code.scheduler.v1").unwrap(),
        backend.read_model(&store),
    )
    .await
    .unwrap();
    let query_task = tokio::spawn(host.serve());
    client.flush().await.unwrap();

    accepted(send(&client, ALICE, &create(&alice.to_string(), "alice.due", None)).await);
    accepted(send(&client, BOB, &create(&bob.to_string(), "bob.due", None)).await);
    // Postgres keeps timestamps to the microsecond.
    let start = Utc::now().trunc_subsecs(6);
    let last = start + TimeDelta::minutes(1);
    CommandExecution::new(&store.event_store, &ScheduleNextOccurrence::new(alice.clone(), start))
        .execute()
        .await
        .unwrap();
    CommandExecution::new(
        &store.event_store,
        &RecordScheduleOccurrence::new(alice.clone(), last, last),
    )
    .execute()
    .await
    .unwrap();

    backend.settle(&client).await;

    let reply = get(&client, alice.to_string()).await;
    let headers = reply.headers.unwrap();
    assert_eq!(
        headers.get(CONTENT_TYPE_HEADER).unwrap().as_str(),
        PROTOBUF_CONTENT_TYPE
    );
    assert!(headers.get(NATS_SERVICE_ERROR_CODE_HEADER).is_none());
    let response = GetScheduleResponse::decode_from_slice(&reply.payload).unwrap();
    let summary = response.schedule.as_option().unwrap();
    assert_eq!(summary.schedule_id, alice.to_string());
    assert!(summary.enabled);
    assert!(!summary.completed);
    assert_eq!(
        summary.last_occurrence_at.as_option(),
        Some(&timestamp_from_datetime(&last))
    );
    assert_eq!(
        summary.next_occurrence_at.as_option(),
        Some(&timestamp_from_datetime(&(last + TimeDelta::minutes(1))))
    );

    let list = ListSchedulesRequest::default().encode_to_vec();
    let reply = client.request(LIST, list.into()).await.unwrap();
    let schedules = ListSchedulesResponse::decode_from_slice(&reply.payload)
        .unwrap()
        .schedules;
    assert_eq!(schedules.as_slice(), std::slice::from_ref(summary));

    let foreign = get(&client, bob.to_string()).await;
    let missing = get(&client, owner("alice").schedule_id(2).to_string()).await;
    assert_eq!(foreign.payload, missing.payload);
    refused(foreign, Code::NOT_FOUND);
    refused(missing, Code::NOT_FOUND);
    refused(get(&client, "invalid".into()).await, Code::INVALID_ARGUMENT);
    refused(get(&client, alice.storage_key()).await, Code::INVALID_ARGUMENT);
    refused(
        client.request(LIST, vec![0xff].into()).await.unwrap(),
        Code::INVALID_ARGUMENT,
    );
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, "application/json");
    refused(
        client
            .request_with_headers(LIST, headers, bytes::Bytes::new())
            .await
            .unwrap(),
        Code::INVALID_ARGUMENT,
    );
    let invalid_subject = "t3code.scheduler.v1.unknown.alice.ScheduleQueryService.GetSchedule";
    refused(
        client.request(invalid_subject, vec![0xff].into()).await.unwrap(),
        Code::UNAUTHENTICATED,
    );

    CommandExecution::new(&store.event_store, &PauseSchedule::new(alice.clone()))
        .execute()
        .await
        .unwrap();
    backend.settle(&client).await;
    let reply = get(&client, alice.to_string()).await;
    let paused = GetScheduleResponse::decode_from_slice(&reply.payload).unwrap();
    let summary = paused.schedule.as_option().unwrap();
    assert!(!summary.enabled);
    assert!(!summary.completed);
    assert!(summary.next_occurrence_at.as_option().is_none());
    assert_eq!(
        summary.last_occurrence_at.as_option(),
        Some(&timestamp_from_datetime(&last))
    );
    command_task.abort();
    query_task.abort();
}

fn definitions() -> Vec<v1::Schedule> {
    let now = Utc::now().trunc_subsecs(6);
    let instant = |minutes| timestamp_from_datetime(&(now + TimeDelta::minutes(minutes)));
    let at = |minutes| MessageField::some(instant(minutes));
    let timezone = || {
        MessageField::some(trogonai_proto::google::r#type::TimeZone {
            id: "America/New_York".to_owned(),
            version: chrono_tz::IANA_TZDB_VERSION.to_owned(),
        })
    };
    vec![
        v1::Schedule {
            kind: Some(v1::schedule::At { at: at(60) }.into()),
            catchup_window: MessageField::some(Duration::from_secs_nanos(600, 7)),
        },
        v1::Schedule {
            kind: Some(
                v1::schedule::Every {
                    every: MessageField::some(Duration::from_secs_nanos(1, 500_000_000)),
                    starts_at: at(30),
                }
                .into(),
            ),
            catchup_window: MessageField::some(Duration::default()),
        },
        v1::Schedule {
            kind: Some(
                v1::schedule::Every {
                    every: MessageField::some(Duration::from_secs_nanos(90, 0)),
                    starts_at: MessageField::none(),
                }
                .into(),
            ),
            catchup_window: MessageField::none(),
        },
        v1::Schedule {
            kind: Some(
                v1::schedule::Cron {
                    expr: "0 0 9 * * *".to_owned(),
                    timezone: timezone(),
                }
                .into(),
            ),
            catchup_window: MessageField::none(),
        },
        v1::Schedule {
            kind: Some(
                v1::schedule::RRule {
                    dtstart: at(10),
                    rrule: "FREQ=DAILY;COUNT=5".to_owned(),
                    timezone: timezone(),
                    rdate: vec![instant(20), instant(25)],
                    exdate: vec![instant(20)],
                }
                .into(),
            ),
            catchup_window: MessageField::none(),
        },
    ]
}

async fn owners_read_back_every_definition(backend: Backend) {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let commands = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store.clone(),
        |_, _| true,
    )
    .await
    .unwrap();
    let command_task = tokio::spawn(commands.serve());
    let host = ScheduleQueryHost::subscribe(
        client.clone(),
        SubjectPrefix::new("t3code.scheduler.v1").unwrap(),
        backend.read_model(&store),
    )
    .await
    .unwrap();
    let query_task = tokio::spawn(host.serve());
    client.flush().await.unwrap();

    let delivery = MessageField::some(v1::Delivery {
        kind: Some(
            v1::delivery::NatsMessage {
                subject: "alice.due".to_owned(),
                ttl: MessageField::some(Duration::from_secs_nanos(90, 500_000_000)),
                source: MessageField::some(Source {
                    kind: Some(
                        LatestFromSubject {
                            subject: "alice.sample".to_owned(),
                        }
                        .into(),
                    ),
                }),
            }
            .into(),
        ),
    });
    let message = MessageField::some(v1::Message {
        content: MessageField::some(Content {
            content_type: "text/plain".to_owned(),
            data: "a payload of caf\u{e9}".as_bytes().to_vec(),
        }),
        headers: ["first value", "second value"]
            .map(|value| v1::Header {
                name: "X-Task".to_owned(),
                value: value.to_owned(),
            })
            .to_vec(),
    });
    let created: Vec<_> = definitions()
        .into_iter()
        .zip(1..)
        .map(|(schedule, number)| v1::CreateSchedule {
            schedule_id: owner("alice").schedule_id(number).to_string(),
            status: MessageField::some(v1::ScheduleStatus {
                kind: Some(v1::schedule_status::Scheduled {}.into()),
            }),
            schedule: MessageField::some(schedule),
            delivery: delivery.clone(),
            message: message.clone(),
        })
        .collect();
    for command in &created {
        accepted(send(&client, ALICE, &request(command.clone())).await);
    }
    backend.settle(&client).await;

    let mut summaries = Vec::new();
    for command in &created {
        let reply = get(&client, command.schedule_id.clone()).await;
        let reply = GetScheduleResponse::decode_from_slice(&reply.payload).unwrap();
        let summary = reply.schedule.into_option().unwrap();
        assert_eq!(summary.schedule, command.schedule);
        assert_eq!(summary.delivery, command.delivery);
        assert_eq!(reply.message, command.message);
        summaries.push(summary);
    }

    let reply = client.request(LIST, bytes::Bytes::new()).await.unwrap();
    for private in ["a payload", "text/plain", "X-Task", "first value"] {
        assert!(
            !reply
                .payload
                .windows(private.len())
                .any(|window| window == private.as_bytes()),
            "a list must not carry {private:?}"
        );
    }
    let mut listed = ListSchedulesResponse::decode_from_slice(&reply.payload)
        .unwrap()
        .schedules;
    listed.sort_by(|left, right| left.schedule_id.cmp(&right.schedule_id));
    assert_eq!(listed, summaries);
    query_task.abort();
    command_task.abort();
}

async fn an_unreachable_read_model_is_unavailable(backend: Backend) {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let host = ScheduleQueryHost::subscribe(
        client.clone(),
        SubjectPrefix::new("t3code.scheduler.v1").unwrap(),
        backend.read_model(&store),
    )
    .await
    .unwrap();
    let query_task = tokio::spawn(host.serve());
    client.flush().await.unwrap();
    backend.stop(&client).await;

    let id = owner("alice").schedule_id(1).to_string();
    let info = refused(get(&client, id).await, Code::UNAVAILABLE);
    assert_eq!(info.reason, "STORAGE_UNAVAILABLE");
    let info = refused(
        client.request(LIST, bytes::Bytes::new()).await.unwrap(),
        Code::UNAVAILABLE,
    );
    assert_eq!(info.reason, "STORAGE_UNAVAILABLE");
    query_task.abort();
}

async fn an_oversized_list_is_refused(backend: Backend) {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let commands = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store.clone(),
        |_, _| true,
    )
    .await
    .unwrap();
    let command_task = tokio::spawn(commands.serve());
    client.flush().await.unwrap();
    let alice = owner("alice");
    for number in 1..=16 {
        let id = alice.schedule_id(number).to_string();
        accepted(send(&client, ALICE, &create(&id, "alice.due", None)).await);
    }

    backend.settle(&client).await;

    // Limit only the query transport. JetStream provisioning needs larger messages.
    let broker = trogon_nats::test_support::CoreTestServer::start_with_config("max_payload: 512").await;
    let caller = async_nats::connect(broker.address()).await.unwrap();
    let host = ScheduleQueryHost::subscribe(
        caller.clone(),
        SubjectPrefix::new("t3code.scheduler.v1").unwrap(),
        backend.read_model(&store),
    )
    .await
    .unwrap();
    let query_task = tokio::spawn(host.serve());
    caller.flush().await.unwrap();
    let reply = caller.request(LIST, bytes::Bytes::new()).await.unwrap();
    let info = refused(reply, Code::RESOURCE_EXHAUSTED);
    assert_eq!(info.reason, "SCHEDULE_REPLY_TOO_LARGE");
    let id = alice.schedule_id(1).to_string();
    let reply = get(&caller, id.clone()).await;
    let row = GetScheduleResponse::decode_from_slice(&reply.payload).unwrap();
    assert_eq!(row.schedule.as_option().unwrap().schedule_id, id);
    query_task.abort();
    command_task.abort();
}
