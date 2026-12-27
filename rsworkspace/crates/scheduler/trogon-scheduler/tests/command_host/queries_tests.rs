use super::*;
use chrono::{TimeDelta, Utc};
use trogon_decider_runtime::CommandExecution;
use trogon_scheduler::query_host::ScheduleQueryHost;
use trogon_scheduler::{PauseSchedule, RecordScheduleOccurrence, ScheduleNextOccurrence};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::scheduler::schedules::queries_v1::{
    GetScheduleRequest, GetScheduleResponse, ListSchedulesRequest, ListSchedulesResponse,
};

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

#[tokio::test]
async fn nats_queries_show_the_owners_projected_times_and_hide_other_schedules() {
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
        store.schedules_bucket.clone(),
    )
    .await
    .unwrap();
    let query_task = tokio::spawn(host.serve());
    client.flush().await.unwrap();

    accepted(send(&client, ALICE, &create(&alice.to_string(), "alice.due", None)).await);
    accepted(send(&client, BOB, &create(&bob.to_string(), "bob.due", None)).await);
    let start = Utc::now();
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

#[tokio::test]
async fn a_list_larger_than_the_nats_payload_limit_does_not_stop_the_query_host() {
    let (_server, client) = nats::start().await;
    let store = connect_store(client.clone()).await.unwrap();
    let commands = ScheduleCommandHost::subscribe(
        client.clone(),
        SubjectPrefix::new("scheduler").unwrap(),
        store.event_store,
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

    // Limit only the query transport. JetStream provisioning needs larger messages.
    let broker = trogon_nats::test_support::CoreTestServer::start_with_config("max_payload: 512").await;
    let caller = async_nats::connect(broker.address()).await.unwrap();
    let host = ScheduleQueryHost::subscribe(
        caller.clone(),
        SubjectPrefix::new("t3code.scheduler.v1").unwrap(),
        store.schedules_bucket,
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
