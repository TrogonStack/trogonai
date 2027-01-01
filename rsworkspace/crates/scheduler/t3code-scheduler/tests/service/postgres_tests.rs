use std::time::Duration;

use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Any;
use chrono::{TimeDelta, Utc};
use futures::StreamExt;
use testcontainers_modules::{postgres::Postgres, testcontainers::ContainerAsync};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_scheduler::commands::domain::ScheduleId;
use trogon_scheduler::{PostgresSchedulesProjection, PostgresUrl, ScheduleOwner, v1};
use trogonai_base_proto::convert::timestamp_from_datetime;
use trogonai_base_proto::google::rpc::Code;
use trogonai_base_proto::trogon::content::v1alpha1::Content;
use trogonai_base_proto::trogonai::decider::v1::DecideRequest;
use trogonai_scheduler_proto::queries_v1::{GetScheduleRequest, GetScheduleResponse, ListSchedulesResponse};

use super::{DECIDE, LIST, command, wait_ready};

#[path = "../../../trogon-scheduler/tests/support/postgres.rs"]
mod postgres;

const GET: &str = "t3code.scheduler.v1.agent.alice.ScheduleQueryService.GetSchedule";
const DUE: &str = "t3code.due.v1.agent.alice.task1";
const READ_MODEL: &str = "TROGON_SCHEDULER_READ_MODEL";
const POSTGRES_URL: &str = "TROGON_SCHEDULER_POSTGRES_URL";

async fn start(server: &JetStreamTestServer, database: &ContainerAsync<Postgres>) -> Child {
    let url = format!("{}?sslmode=disable", postgres::address(database).await);
    let mut service = command(server)
        .env(READ_MODEL, "postgres")
        .env(POSTGRES_URL, url)
        .spawn()
        .unwrap();
    wait_ready(server, &mut service).await;
    service
}

fn alice(number: u64) -> ScheduleId {
    ScheduleOwner::from_principal(&CommandPrincipal::new(
        PrincipalKind::Agent,
        PrincipalId::new("alice").unwrap(),
    ))
    .schedule_id(number)
}

/// A one-shot schedule, so a test can also wait for its delivery.
fn create(id: &ScheduleId, due_in: TimeDelta) -> v1::CreateSchedule {
    v1::CreateSchedule {
        schedule_id: id.to_string(),
        status: MessageField::some(v1::ScheduleStatus {
            kind: Some(v1::schedule_status::Scheduled {}.into()),
        }),
        schedule: MessageField::some(v1::Schedule {
            kind: Some(
                v1::schedule::At {
                    at: MessageField::some(timestamp_from_datetime(&(Utc::now() + due_in))),
                }
                .into(),
            ),
            ..Default::default()
        }),
        delivery: MessageField::some(v1::Delivery {
            kind: Some(
                v1::delivery::NatsMessage {
                    subject: DUE.to_owned(),
                    ..Default::default()
                }
                .into(),
            ),
        }),
        message: MessageField::some(v1::Message {
            content: MessageField::some(Content {
                content_type: "application/json".to_owned(),
                data: br#"{"task":1}"#.to_vec(),
            }),
            headers: vec![v1::Header {
                name: "X-Task".to_owned(),
                value: "1".to_owned(),
            }],
        }),
    }
}

/// The error code of a reply, or its payload.
fn outcome(reply: async_nats::Message) -> Result<bytes::Bytes, i32> {
    match reply.headers.unwrap().get("Nats-Service-Error-Code") {
        Some(code) => Err(code.as_str().parse().unwrap()),
        None => Ok(reply.payload),
    }
}

async fn accept(client: &async_nats::Client, command: &v1::CreateSchedule) {
    let request = DecideRequest {
        command: MessageField::some(Any::pack(command, <v1::CreateSchedule as buffa::MessageName>::TYPE_URL)),
        command_id: Some(uuid::Uuid::new_v4().to_string()),
        expected_revision: None,
    };
    let reply = client.request(DECIDE, request.encode_to_vec().into()).await.unwrap();
    outcome(reply).expect("the command is accepted");
}

async fn get(client: &async_nats::Client, id: &ScheduleId) -> Result<GetScheduleResponse, i32> {
    let request = GetScheduleRequest {
        schedule_id: id.to_string(),
    };
    let reply = client.request(GET, request.encode_to_vec().into()).await.unwrap();
    outcome(reply).map(|payload| GetScheduleResponse::decode_from_slice(&payload).unwrap())
}

/// Postgres is projected after the command returns, so a new schedule takes a moment to appear.
async fn get_projected(client: &async_nats::Client, id: &ScheduleId) -> GetScheduleResponse {
    timeout(Duration::from_secs(30), async {
        loop {
            match get(client, id).await {
                Ok(response) => return response,
                Err(code) if code == Code::NOT_FOUND as i32 || code == Code::UNAVAILABLE as i32 => {}
                Err(code) => panic!("unexpected refusal {code}"),
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the schedule reaches Postgres")
}

async fn list(client: &async_nats::Client) -> Result<Vec<String>, i32> {
    let reply = client.request(LIST, Default::default()).await.unwrap();
    outcome(reply).map(|payload| {
        ListSchedulesResponse::decode_from_slice(&payload)
            .unwrap()
            .schedules
            .into_iter()
            .map(|schedule| schedule.schedule_id)
            .collect()
    })
}

/// Asks the service to stop, which releases its lease for the next instance.
async fn terminate(mut service: Child) {
    let pid = service.id().unwrap().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .await
            .unwrap()
            .success()
    );
    timeout(Duration::from_secs(15), service.wait()).await.unwrap().unwrap();
}

#[tokio::test]
async fn postgres_serves_schedules_and_keeps_serving_them_after_a_restart() {
    let (server, (database, store)) = tokio::join!(JetStreamTestServer::start(), postgres::start());
    let service = start(&server, &database).await;
    let client = server.client().await;
    let id = alice(1);
    let command = create(&id, TimeDelta::hours(1));
    accept(&client, &command).await;

    let response = timeout(Duration::from_secs(30), async {
        loop {
            // The last event of a schedule that is not due yet plans its occurrence.
            let response = get_projected(&client, &id).await;
            if response.schedule.next_occurrence_at.is_set() {
                return response;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the planned occurrence reaches Postgres");
    let summary = response.schedule.as_option().unwrap();
    assert_eq!(summary.schedule_id, id.to_string());
    assert_eq!(summary.delivery, command.delivery);
    assert_eq!(response.message, command.message);
    assert_eq!(list(&client).await, Ok(vec![id.to_string()]));

    // Without its row the schedule is gone from replies, so they come from Postgres.
    store.delete_projection(&id.clone().into()).await.unwrap();
    assert_eq!(get(&client, &id).await.unwrap_err(), Code::NOT_FOUND as i32);
    terminate(service).await;
    store.write_checkpoint(0).await.unwrap();

    let service = start(&server, &database).await;
    let restarted = get(&client, &id).await.expect("startup catches up before answering");
    assert_eq!(restarted.message, command.message);
    assert_eq!(list(&client).await, Ok(vec![id.to_string()]));
    terminate(service).await;
}

#[tokio::test]
async fn a_postgres_outage_only_makes_queries_unavailable() {
    let (server, (database, _store)) = tokio::join!(JetStreamTestServer::start(), postgres::start());
    let mut service = start(&server, &database).await;
    let client = server.client().await;
    let mut due = client.subscribe(DUE).await.unwrap();

    // A paused server keeps its connections open and never answers on them.
    database.pause().await.unwrap();
    let id = alice(1);
    accept(&client, &create(&id, TimeDelta::seconds(1))).await;
    timeout(Duration::from_secs(20), due.next())
        .await
        .expect("timers and deliveries do not wait for Postgres")
        .unwrap();
    assert_eq!(get(&client, &id).await.unwrap_err(), Code::UNAVAILABLE as i32);
    // Answered one after the other, the last of these would exceed the request timeout.
    let lists = futures::future::join_all((0..8).map(|_| list(&client))).await;
    assert_eq!(lists, vec![Err(Code::UNAVAILABLE as i32); 8]);

    database.unpause().await.unwrap();
    let response = get_projected(&client, &id).await;
    assert_eq!(response.schedule.as_option().unwrap().schedule_id, id.to_string());

    database.stop_with_timeout(Some(0)).await.unwrap();
    let second = alice(2);
    accept(&client, &create(&second, TimeDelta::hours(1))).await;
    assert_eq!(get(&client, &second).await.unwrap_err(), Code::UNAVAILABLE as i32);
    assert!(service.try_wait().unwrap().is_none());

    // Losing the lease stops the service while its projector is retrying.
    let owners = server
        .jetstream()
        .await
        .get_key_value("T3CODE_SCHEDULER_LEASE")
        .await
        .unwrap();
    owners.put("active", "successor".into()).await.unwrap();
    let lost = timeout(Duration::from_secs(12), service.wait()).await.unwrap().unwrap();
    assert!(!lost.success());
}

#[tokio::test]
async fn an_unusable_read_model_setting_refuses_startup() {
    let server = JetStreamTestServer::start().await;
    let refused = async |settings: &[(&str, &str)], expected: &str| {
        let output = timeout(
            Duration::from_secs(20),
            command(&server).envs(settings.iter().copied()).output(),
        )
        .await
        .unwrap()
        .unwrap();
        let log = [output.stdout, output.stderr].concat();
        let log = String::from_utf8_lossy(&log);
        assert!(!output.status.success(), "{log}");
        assert!(log.contains(expected), "{log}");
        assert!(!log.contains("hunter2"), "{log}");
    };
    refused(
        &[(READ_MODEL, "redis")],
        "TROGON_SCHEDULER_READ_MODEL must be nats-kv or postgres",
    )
    .await;
    refused(
        &[(READ_MODEL, "postgres")],
        "TROGON_SCHEDULER_READ_MODEL=postgres requires TROGON_SCHEDULER_POSTGRES_URL",
    )
    .await;
    refused(
        &[
            (READ_MODEL, "postgres"),
            (
                POSTGRES_URL,
                "postgres://scheduler:hunter2@127.0.0.1:1/x?sslmode=prefer",
            ),
        ],
        "invalid TROGON_SCHEDULER_POSTGRES_URL",
    )
    .await;
    let js = server.jetstream().await;
    assert!(js.get_key_value("T3CODE_SCHEDULER_LEASE").await.is_err());

    refused(
        &[
            (READ_MODEL, "postgres"),
            (
                POSTGRES_URL,
                "postgres://scheduler:hunter2@127.0.0.1:1/x?sslmode=disable",
            ),
        ],
        "open the Postgres read model",
    )
    .await;
    let owners = js.get_key_value("T3CODE_SCHEDULER_LEASE").await.unwrap();
    assert!(owners.get("active").await.unwrap().is_none());
}
