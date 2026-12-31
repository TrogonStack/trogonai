#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_nats::{Client, Message};
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::{Any, Duration};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use trogon_decider_nats_server::constants::{
    CONTENT_TYPE_HEADER, NATS_SERVICE_ERROR_CODE_HEADER, NATS_SERVICE_ERROR_HEADER, PROTOBUF_CONTENT_TYPE,
};
use trogon_decider_nats_server::{SubjectPrefix, find_detail};
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_scheduler::command_host::{RouteError, RoutedDecider, ScheduleCommandHost, SubjectAccess};
use trogon_scheduler::processor::execution::{ExecutionRuntime, ExecutionRuntimeError};
use trogon_scheduler::v1::delivery::nats_message::{LatestFromSubject, Source};
use trogon_scheduler::{ScheduleOwner, connect_store, v1};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogon::content::v1alpha1::Content;
use trogonai_base_proto::trogonai::decider::v1::{DecideRequest, DecideResponse};
use uuid::Uuid;

#[path = "support/nats.rs"]
mod nats;

const ALICE: &str = "scheduler.agent.alice.DeciderService.Decide";
const BOB: &str = "scheduler.agent.bob.DeciderService.Decide";

fn request<C: buffa::Message + buffa::MessageName>(command: C) -> DecideRequest {
    DecideRequest {
        command: MessageField::some(Any::pack(&command, C::TYPE_URL)),
        command_id: Some(Uuid::new_v4().to_string()),
        expected_revision: None,
    }
}

fn create(id: &str, subject: &str, sample: Option<&str>) -> DecideRequest {
    request(v1::CreateSchedule {
        schedule_id: id.to_owned(),
        status: MessageField::some(v1::ScheduleStatus {
            kind: Some(v1::schedule_status::Scheduled {}.into()),
        }),
        schedule: MessageField::some(v1::Schedule {
            kind: Some(
                v1::schedule::Every {
                    every: MessageField::some(Duration {
                        seconds: 60,
                        ..Default::default()
                    }),
                    starts_at: MessageField::none(),
                }
                .into(),
            ),
            ..Default::default()
        }),
        delivery: MessageField::some(v1::Delivery {
            kind: Some(
                v1::delivery::NatsMessage {
                    subject: subject.to_owned(),
                    ttl: MessageField::none(),
                    source: sample.map_or_else(MessageField::none, |subject| {
                        MessageField::some(Source {
                            kind: Some(
                                LatestFromSubject {
                                    subject: subject.to_owned(),
                                }
                                .into(),
                            ),
                        })
                    }),
                }
                .into(),
            ),
        }),
        message: MessageField::some(v1::Message {
            content: MessageField::some(Content {
                content_type: "application/json".to_owned(),
                data: b"{}".to_vec(),
            }),
            headers: Vec::new(),
        }),
    })
}

async fn send(client: &Client, subject: &'static str, input: &DecideRequest) -> Message {
    client.request(subject, input.encode_to_vec().into()).await.unwrap()
}

fn accepted(reply: Message) -> DecideResponse {
    let headers = reply.headers.unwrap();
    assert_eq!(
        headers.get(CONTENT_TYPE_HEADER).unwrap().as_str(),
        PROTOBUF_CONTENT_TYPE
    );
    assert!(headers.get(NATS_SERVICE_ERROR_CODE_HEADER).is_none(), "{headers:?}");
    DecideResponse::decode_from_slice(&reply.payload).unwrap()
}

fn refused(reply: Message, expected: Code) -> ErrorInfo {
    let status = Status::decode_from_slice(&reply.payload).unwrap();
    assert_eq!(status.code, expected as i32, "{status:?}");
    let headers = reply.headers.unwrap();
    assert_eq!(
        headers.get(NATS_SERVICE_ERROR_CODE_HEADER).unwrap().as_str(),
        status.code.to_string()
    );
    assert_eq!(headers.get(NATS_SERVICE_ERROR_HEADER).unwrap().as_str(), status.message);
    find_detail::<ErrorInfo>(&status).unwrap()
}

#[tokio::test]
async fn nats_commands_require_ownership_and_replay_the_original_acceptance() {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let principal = CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new("alice").unwrap());
    let id = ScheduleOwner::from_principal(&principal).schedule_id(17);
    let schedule_id = id.to_string();
    let host = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store.clone(),
        |principal, access| match access {
            SubjectAccess::Deliver(route) => route.as_str() == format!("{}.due", principal.id()),
            SubjectAccess::Sample(subject) => subject.as_str() == format!("{}.source", principal.id()),
        },
    )
    .await
    .unwrap();
    let task = tokio::spawn(host.serve());
    client.flush().await.unwrap();
    let malformed = client
        .request("scheduler.unknown.alice.DeciderService.Decide", vec![0xff].into())
        .await
        .unwrap();
    refused(malformed, Code::UNAUTHENTICATED);
    refused(
        client.request(ALICE, vec![0xff].into()).await.unwrap(),
        Code::INVALID_ARGUMENT,
    );
    let forbidden = Code::PERMISSION_DENIED;
    refused(
        send(&client, BOB, &create(&schedule_id, "bob.due", None)).await,
        forbidden,
    );
    refused(
        send(&client, ALICE, &create(&schedule_id, "bob.due", None)).await,
        forbidden,
    );
    refused(
        send(&client, ALICE, &create(&schedule_id, "alice.due", Some("bob.source"))).await,
        forbidden,
    );
    let initial = create(&schedule_id, "alice.due", Some("alice.source"));
    let created = accepted(send(&client, ALICE, &initial).await);
    assert_eq!(created.events.len(), 1);
    let mut changed = create(&schedule_id, "alice.due", None);
    changed.command_id.clone_from(&initial.command_id);
    refused(send(&client, ALICE, &changed).await, Code::INVALID_ARGUMENT);
    let duplicate = create(&schedule_id, "alice.due", None);
    let rejection = refused(send(&client, ALICE, &duplicate).await, Code::FAILED_PRECONDITION);
    assert_eq!(rejection.domain, "scheduler.schedules");
    assert_eq!(rejection.reason, "SCHEDULE_ALREADY_EXISTS");

    let pause = request(v1::PauseSchedule {
        schedule_id: schedule_id.clone(),
    });
    let resume = request(v1::ResumeSchedule {
        schedule_id: schedule_id.clone(),
    });
    let remove = request(v1::RemoveSchedule { schedule_id });
    let bare = id.storage_key();
    for unprefixed in [
        create(&bare, "alice.due", None),
        request(v1::PauseSchedule {
            schedule_id: bare.clone(),
        }),
        request(v1::ResumeSchedule {
            schedule_id: bare.clone(),
        }),
        request(v1::RemoveSchedule { schedule_id: bare }),
    ] {
        refused(send(&client, ALICE, &unprefixed).await, Code::INVALID_ARGUMENT);
    }
    let mut invalid = pause.clone();
    invalid.expected_revision = Some(0);
    refused(send(&client, ALICE, &invalid).await, Code::INVALID_ARGUMENT);
    for input in [&pause, &resume, &remove, &initial] {
        refused(send(&client, BOB, input).await, forbidden);
    }
    let mut ahead = pause.clone();
    ahead.expected_revision = Some(created.stream_position + 1);
    refused(send(&client, ALICE, &ahead).await, Code::INVALID_ARGUMENT);
    let paused = accepted(send(&client, ALICE, &pause).await);
    let mut stale = resume.clone();
    stale.expected_revision = Some(created.stream_position);
    refused(send(&client, ALICE, &stale).await, Code::ABORTED);
    let resumed = accepted(send(&client, ALICE, &resume).await);
    assert_eq!(accepted(send(&client, ALICE, &pause).await), paused);
    let removed = accepted(send(&client, ALICE, &remove).await);
    let fresh_resume = request(v1::ResumeSchedule {
        schedule_id: id.to_string(),
    });
    let rejection = refused(send(&client, ALICE, &fresh_resume).await, Code::FAILED_PRECONDITION);
    assert_eq!(rejection.domain, "scheduler.schedules");
    assert_eq!(rejection.reason, "SCHEDULE_DELETED");
    let history = store
        .event_store
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert_eq!(history.events.len(), 4);
    for ((input, original), recorded) in [
        (&initial, created),
        (&pause, paused),
        (&resume, resumed),
        (&remove, removed),
    ]
    .into_iter()
    .zip(&history.events)
    {
        assert_eq!(original.events[0].id, recorded.event.id.to_string());
        assert_eq!(
            original.events[0].event.value.as_ref(),
            recorded.event.content.as_slice()
        );
        assert_eq!(original.stream_position, recorded.stream_position.as_u64());
        assert_eq!(accepted(send(&client, ALICE, input).await), original);
    }
    task.abort();
}

#[path = "command_host/queries_tests.rs"]
mod queries_tests;

#[tokio::test]
#[ignore = "build the Scheduler component with artifacts:wasm-components first"]
async fn routed_guest_appends_after_replay_and_lost_authority_fences_resume() {
    let component =
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist/decider/schedules.wasm"))
            .unwrap();
    let digest = hex::encode(Sha256::digest(&component));
    assert!(matches!(
        RoutedDecider::load(&component, "wrong", || async { true }),
        Err(RouteError::Digest)
    ));
    let checks = Arc::new(AtomicUsize::new(usize::MAX));
    let counter = checks.clone();
    let route = RoutedDecider::load(&component, &digest, move || {
        let authorized = counter
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        async move { authorized }
    })
    .unwrap();
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let principal = CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new("alice").unwrap());
    let id = ScheduleOwner::from_principal(&principal).schedule_id(18);
    let schedule_id = id.to_string();
    let host = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store.clone(),
        |_, access| matches!(access, SubjectAccess::Deliver(route) if route.as_str()=="alice.due"),
    )
    .await
    .unwrap()
    .with_routed_decider(route);
    let task = tokio::spawn(host.serve());
    client.flush().await.unwrap();
    let initial = create(&schedule_id, "alice.due", None);
    refused(send(&client, BOB, &initial).await, Code::PERMISSION_DENIED);
    accepted(send(&client, ALICE, &initial).await);
    let pause = request(v1::PauseSchedule {
        schedule_id: schedule_id.clone(),
    });
    let resume = request(v1::ResumeSchedule {
        schedule_id: schedule_id.clone(),
    });
    let paused = accepted(send(&client, ALICE, &pause).await);
    let read = || {
        store.event_store.read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
    };
    // The route is valid on admission but withdrawn before commit.
    checks.store(1, Ordering::SeqCst);
    refused(send(&client, ALICE, &resume).await, Code::INTERNAL);
    assert_eq!(
        read().await.unwrap().current_position.unwrap().as_u64(),
        paused.stream_position
    );
    checks.store(usize::MAX, Ordering::SeqCst);
    let resumed = accepted(send(&client, ALICE, &resume).await);
    assert_eq!(accepted(send(&client, ALICE, &resume).await), resumed);
    accepted(
        send(
            &client,
            ALICE,
            &request(v1::RemoveSchedule {
                schedule_id: schedule_id.clone(),
            }),
        )
        .await,
    );
    let removed = request(v1::ResumeSchedule { schedule_id });
    let error = refused(send(&client, ALICE, &removed).await, Code::FAILED_PRECONDITION);
    assert_eq!(error.reason, "SCHEDULE_DELETED");
    let history = read().await.unwrap();
    assert_eq!(history.events.len(), 4);
    for (record, typ) in history.events.iter().zip([
        "ScheduleCreated",
        "SchedulePaused",
        "ScheduleResumed",
        "ScheduleRemoved",
    ]) {
        assert_eq!(record.event.r#type, format!("trogonai.scheduler.schedules.v1.{typ}"));
        assert_eq!(
            record.event.headers.get_str("scheduler-wasm-sha256"),
            Some(digest.as_str())
        );
    }
    assert_resumed_delivery(
        &client,
        &store,
        ScheduleOwner::from_principal(&principal).schedule_id(19),
    )
    .await;
    task.abort();
}

async fn assert_resumed_delivery(
    client: &Client,
    store: &trogon_scheduler::Store,
    id: trogon_scheduler::commands::domain::ScheduleId,
) {
    let mut deliveries = client.subscribe("alice.due").await.unwrap();
    async_nats::jetstream::new(client.clone())
        .create_stream(async_nats::jetstream::stream::Config {
            name: "DELIVERIES".into(),
            subjects: vec!["alice.due".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let schedule_id = id.to_string();
    let initial = create(&schedule_id, "alice.due", None);
    let mut wire = v1::CreateSchedule::decode_from_slice(&initial.command.value).unwrap();
    wire.status = MessageField::some(v1::ScheduleStatus {
        kind: Some(v1::schedule_status::Paused {}.into()),
    });
    let due = chrono::Utc::now() + chrono::Duration::seconds(4);
    wire.schedule = MessageField::some(v1::Schedule {
        catchup_window: MessageField::some(Duration {
            seconds: 60,
            ..Default::default()
        }),
        kind: Some(
            v1::schedule::At {
                at: MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(&due)),
            }
            .into(),
        ),
    });
    let created = accepted(send(client, ALICE, &request(wire)).await);
    let mut resume = request(v1::ResumeSchedule {
        schedule_id: schedule_id.clone(),
    });
    resume.expected_revision = Some(created.stream_position);
    let resumed = accepted(send(client, ALICE, &resume).await);
    let runtime = ExecutionRuntime::provision(client.clone(), store).await.unwrap();
    let delivery = tokio::select! {
        outcome = runtime.run() => panic!("execution stopped before delivery: {outcome:?}"),
        message = tokio::time::timeout(std::time::Duration::from_secs(20), deliveries.next()) => message.unwrap().unwrap(),
    };
    let headers = delivery.headers.unwrap();
    assert_eq!(headers.get("Trogon-Schedule-Id").unwrap().as_str(), schedule_id);
    assert_eq!(
        headers.get("Trogon-Schedule-Occurrence-Sequence").unwrap().as_str(),
        "1"
    );
    let history = store
        .event_store
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert_eq!(history.events[1].stream_position.as_u64(), resumed.stream_position);
    assert!(
        history.events[1]
            .event
            .headers
            .get_str("scheduler-wasm-sha256")
            .is_some()
    );
    assert!(
        history
            .events
            .iter()
            .any(|entry| entry.event.r#type.ends_with(".ScheduleOccurrenceRecorded"))
    );
}

#[tokio::test]
async fn withdrawn_authority_stops_timer_intake_before_arming() {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let principal = CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new("alice").unwrap());
    let id = ScheduleOwner::from_principal(&principal).schedule_id(20);
    let host = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store.clone(),
        |_, access| matches!(access, SubjectAccess::Deliver(route) if route.as_str()=="alice.due"),
    )
    .await
    .unwrap();
    let task = tokio::spawn(host.serve());
    client.flush().await.unwrap();
    accepted(send(&client, ALICE, &create(&id.to_string(), "alice.due", None)).await);
    let runtime = ExecutionRuntime::provision(client, &store).await.unwrap();
    let failure = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        runtime.run_with_authority(|| async { false }),
    )
    .await
    .unwrap();
    assert!(matches!(failure, Err(ExecutionRuntimeError::AuthorityLost)));
    let history = store
        .event_store
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert_eq!(history.events.len(), 1);
    task.abort();
}
