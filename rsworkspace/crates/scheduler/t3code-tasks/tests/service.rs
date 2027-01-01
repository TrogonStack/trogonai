//! Runs the real task service, and the real scheduler beside it, against a
//! JetStream server in a container.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::time::Duration;

use async_nats::jetstream::{self, consumer};
use buffa::{Message as _, MessageField, MessageName};
use buffa_types::google::protobuf::{Any, Struct};
use chrono::Utc;
use futures::StreamExt as _;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogonai::decider::v1::{DecideRequest, DecideResponse};
use trogonai_scheduler_proto::queries_v1 as schedule_queries;
use trogonai_t3code_tasks_proto::queries_v1alpha1 as queries;
use trogonai_t3code_tasks_proto::{
    GetTaskRequestTask, StartTaskRunSource, TimerStatusKind, TriggerKind, v1alpha1 as wire,
};

const TASK: &str = "tsk_0b84cdde-fedb-579c-8851-72e59ce00dab";
const TASK_KEY: &str = "scheduled-task:one";
const OTHER_TASK: &str = "tsk_5802b50e-ae17-50e7-8f0b-ffb500b85426";
const RUN_1: &str = "run_0190b6a0-0000-7000-8000-000000000001";
const RUN_2: &str = "run_0190b6a0-0000-7000-8000-000000000002";

const BOUND: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);
const ERROR_CODE: &str = "Nats-Service-Error-Code";

#[derive(Debug, PartialEq, Eq)]
struct Refused {
    code: i32,
    reason: String,
}

fn scheduler_bin() -> PathBuf {
    let path = SystemEnv.var_os("T3CODE_SCHEDULER_TEST_BIN").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_t3code-tasks")).with_file_name("t3code-scheduler"),
        PathBuf::from,
    );
    assert!(
        path.exists(),
        "build the scheduler first: cargo build -p t3code-scheduler"
    );
    path
}

fn spawn(server: &JetStreamTestServer, binary: impl AsRef<std::ffi::OsStr>) -> Child {
    Command::new(binary)
        .env_clear()
        .env("NATS_URL", server.address())
        .env("NATS_TLS_DISABLED", "true")
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn request(client: &async_nats::Client, subject: String, payload: Vec<u8>) -> Option<async_nats::Message> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Content-Type", "application/protobuf");
    client.request_with_headers(subject, headers, payload.into()).await.ok()
}

/// Waits until the process answers a list query on `subject`.
async fn serving(client: &async_nats::Client, child: &mut Child, subject: &str) {
    timeout(BOUND, async {
        loop {
            assert!(child.try_wait().unwrap().is_none(), "service stopped during startup");
            if request(client, subject.to_owned(), Vec::new()).await.is_some() {
                break;
            }
            sleep(POLL).await;
        }
    })
    .await
    .expect("service did not start serving");
}

async fn tasks_service(server: &JetStreamTestServer, client: &async_nats::Client) -> Child {
    let mut child = spawn(server, env!("CARGO_BIN_EXE_t3code-tasks"));
    serving(
        client,
        &mut child,
        "t3code.tasks.v1.service.probe.TaskQueryService.ListTasks",
    )
    .await;
    child
}

async fn scheduler_service(server: &JetStreamTestServer, client: &async_nats::Client) -> Child {
    let mut child = spawn(server, scheduler_bin());
    serving(
        client,
        &mut child,
        "t3code.scheduler.v1.service.probe.ScheduleQueryService.ListSchedules",
    )
    .await;
    child
}

fn status_of(reply: &async_nats::Message) -> Option<Refused> {
    reply.headers.as_ref()?.get(ERROR_CODE)?;
    let status = Status::decode_from_slice(&reply.payload).unwrap();
    let reason = trogon_reason(&status);
    Some(Refused {
        code: status.code,
        reason,
    })
}

fn trogon_reason(status: &Status) -> String {
    status
        .details
        .iter()
        .find_map(|detail| detail.unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL).ok().flatten())
        .map(|info| info.reason)
        .unwrap_or_default()
}

async fn send<M: buffa::Message + MessageName>(
    client: &async_nats::Client,
    owner: &str,
    command: &M,
    command_id: Option<&str>,
    expected_revision: Option<u64>,
) -> Result<DecideResponse, Refused> {
    let body = DecideRequest {
        command: MessageField::some(Any::pack(command, M::TYPE_URL)),
        command_id: command_id.map(str::to_owned),
        expected_revision,
    };
    let reply = request(
        client,
        format!("t3code.tasks.v1.service.{owner}.DeciderService.Decide"),
        body.encode_to_vec(),
    )
    .await
    .expect("no command reply");
    match status_of(&reply) {
        Some(refused) => Err(refused),
        None => Ok(DecideResponse::decode_from_slice(&reply.payload).unwrap()),
    }
}

fn refused(code: Code, reason: &str) -> Refused {
    Refused {
        code: code as i32,
        reason: reason.to_owned(),
    }
}

async fn get(client: &async_nats::Client, owner: &str, task_id: &str) -> Result<queries::TaskView, Refused> {
    find(client, owner, GetTaskRequestTask::TaskId(task_id.to_owned())).await
}

async fn find(
    client: &async_nats::Client,
    owner: &str,
    task: GetTaskRequestTask,
) -> Result<queries::TaskView, Refused> {
    let body = queries::GetTaskRequest { task: Some(task) };
    let reply = request(
        client,
        format!("t3code.tasks.v1.service.{owner}.TaskQueryService.GetTask"),
        body.encode_to_vec(),
    )
    .await
    .expect("no query reply");
    match status_of(&reply) {
        Some(refused) => Err(refused),
        None => Ok(queries::GetTaskResponse::decode_from_slice(&reply.payload)
            .unwrap()
            .task
            .into_option()
            .unwrap()),
    }
}

async fn list(client: &async_nats::Client, owner: &str) -> Vec<queries::TaskSummary> {
    let reply = request(
        client,
        format!("t3code.tasks.v1.service.{owner}.TaskQueryService.ListTasks"),
        Vec::new(),
    )
    .await
    .expect("no query reply");
    assert_eq!(status_of(&reply), None);
    queries::ListTasksResponse::decode_from_slice(&reply.payload)
        .unwrap()
        .tasks
}

async fn task_where(
    client: &async_nats::Client,
    owner: &str,
    task_id: &str,
    condition: impl Fn(&queries::TaskView) -> bool,
) -> queries::TaskView {
    timeout(BOUND, async {
        loop {
            let task = get(client, owner, task_id).await.unwrap();
            if condition(&task) {
                return task;
            }
            sleep(POLL).await;
        }
    })
    .await
    .expect("task never reached the expected state")
}

fn armed(task: &queries::TaskView) -> bool {
    matches!(
        task.timer_status.as_option().and_then(|status| status.kind.as_ref()),
        Some(TimerStatusKind::Armed(_))
    )
}

/// The scheduler's view of a timer: `None` when it has none, else whether it is enabled.
async fn timer(client: &async_nats::Client, owner: &str, schedule_id: &str) -> Option<bool> {
    let body = schedule_queries::GetScheduleRequest {
        schedule_id: schedule_id.to_owned(),
    };
    let reply = request(
        client,
        format!("t3code.scheduler.v1.service.{owner}.ScheduleQueryService.GetSchedule"),
        body.encode_to_vec(),
    )
    .await
    .expect("no scheduler reply");
    match status_of(&reply) {
        Some(refusal) => {
            assert_eq!(refusal.code, Code::NOT_FOUND as i32);
            None
        }
        None => Some(
            schedule_queries::GetScheduleResponse::decode_from_slice(&reply.payload)
                .unwrap()
                .schedule
                .enabled,
        ),
    }
}

async fn timer_becomes(client: &async_nats::Client, owner: &str, schedule_id: &str, expected: Option<bool>) {
    timeout(BOUND, async {
        while timer(client, owner, schedule_id).await != expected {
            sleep(POLL).await;
        }
    })
    .await
    .expect("timer never reached the expected state");
}

fn timestamp(offset: chrono::TimeDelta) -> buffa_types::google::protobuf::Timestamp {
    let at = Utc::now() + offset;
    buffa_types::google::protobuf::Timestamp {
        seconds: at.timestamp(),
        ..Default::default()
    }
}

fn once(offset: chrono::TimeDelta) -> TriggerKind {
    wire::trigger::Once {
        run_at: MessageField::some(timestamp(offset)),
    }
    .into()
}

fn hourly(seconds: i64) -> TriggerKind {
    wire::trigger::Interval {
        every: MessageField::some(buffa_types::google::protobuf::Duration {
            seconds,
            ..Default::default()
        }),
        starts_at: MessageField::some(timestamp(chrono::TimeDelta::hours(1))),
    }
    .into()
}

fn definition(title: &str, kind: TriggerKind) -> wire::TaskDefinition {
    wire::TaskDefinition {
        title: title.to_owned(),
        prompt: "summarize the day".to_owned(),
        project_id: "project-1".to_owned(),
        trigger: MessageField::some(wire::Trigger { kind: Some(kind) }),
        launch: MessageField::some(Struct::default()),
        ..Default::default()
    }
}

fn create(task_key: &str, kind: TriggerKind, enabled: bool) -> wire::CreateTask {
    wire::CreateTask {
        task_key: task_key.to_owned(),
        definition: MessageField::some(definition("daily", kind)),
        enabled,
    }
}

async fn due(js: &jetstream::Context, owner: &str) -> consumer::pull::Stream {
    js.get_stream("T3CODE_DUE")
        .await
        .unwrap()
        .create_consumer(consumer::pull::Config {
            filter_subject: format!("t3code.due.v1.service.{owner}.*"),
            ..Default::default()
        })
        .await
        .unwrap()
        .messages()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_due_task_runs_once_end_to_end() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let _scheduler = scheduler_service(&server, &client).await;
    let _tasks = tasks_service(&server, &client).await;
    let js = server.jetstream().await;
    let mut deliveries = due(&js, "alice").await;

    let command = create(TASK_KEY, once(chrono::TimeDelta::seconds(5)), true);
    let command_id = "0190b6a0-0000-7000-8000-000000000001";
    let accepted = send(&client, "alice", &command, Some(command_id), None).await.unwrap();
    // The caller learns the id the service assigned from the acceptance.
    let created: wire::TaskCreated = accepted.events[0]
        .event
        .unpack_if(wire::TaskCreated::TYPE_URL)
        .unwrap()
        .unwrap();
    let identity = wire::TaskIdentity {
        id: TASK.to_owned(),
        key: TASK_KEY.to_owned(),
        version: wire::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1.into(),
    };
    assert_eq!(created.identity.as_option(), Some(&identity));
    // A retry returns the original acceptance, and the same id cannot name other bytes.
    assert_eq!(
        send(&client, "alice", &command, Some(command_id), None).await.unwrap(),
        accepted
    );
    let other = create(TASK_KEY, once(chrono::TimeDelta::hours(1)), true);
    assert_eq!(
        send(&client, "alice", &other, Some(command_id), None)
            .await
            .unwrap_err()
            .reason,
        "COMMAND_REQUEST_MALFORMED"
    );
    assert_eq!(
        send(&client, "alice", &command, None, None).await.unwrap_err(),
        refused(Code::FAILED_PRECONDITION, "TASK_ALREADY_EXISTS")
    );

    let message = timeout(BOUND, deliveries.next())
        .await
        .expect("the task never fired")
        .unwrap()
        .unwrap();
    let header = |name: &str| message.headers.as_ref().unwrap().get(name).unwrap().as_str().to_owned();
    let task = task_where(&client, "alice", TASK, armed).await;
    assert_eq!(header("Trogon-Schedule-Id"), task.schedule_id);

    let occurrence = wire::Occurrence {
        schedule_id: header("Trogon-Schedule-Id"),
        sequence: header("Trogon-Schedule-Occurrence-Sequence").parse().unwrap(),
        at: MessageField::some(timestamp(chrono::TimeDelta::zero())),
    };
    let start = |run_id: &str| wire::StartTaskRun {
        task_id: TASK.to_owned(),
        run_id: run_id.to_owned(),
        started_at: MessageField::some(timestamp(chrono::TimeDelta::zero())),
        source: Some(StartTaskRunSource::from(occurrence.clone())),
    };
    send(&client, "alice", &start(RUN_1), None, None).await.unwrap();
    assert_eq!(
        send(&client, "alice", &start(RUN_2), None, None).await.unwrap_err(),
        refused(Code::FAILED_PRECONDITION, "OCCURRENCE_ALREADY_CONSUMED")
    );
    let finish = wire::FinishTaskRun {
        task_id: TASK.to_owned(),
        run_id: RUN_1.to_owned(),
        outcome: wire::RunOutcome::RUN_OUTCOME_FAILED.into(),
        finished_at: MessageField::some(timestamp(chrono::TimeDelta::zero())),
        error: Some("provider unavailable".to_owned()),
    };
    let revision = get(&client, "alice", TASK).await.unwrap().revision;
    assert_eq!(
        send(&client, "alice", &finish, None, Some(revision - 1))
            .await
            .unwrap_err()
            .code,
        Code::ABORTED as i32
    );
    let finished = send(&client, "alice", &finish, None, Some(revision)).await.unwrap();

    let task = get(&client, "alice", TASK).await.unwrap();
    assert_eq!(task.revision, finished.stream_position);
    assert_eq!(task.identity.as_option(), Some(&identity));
    assert_eq!(list(&client, "alice").await[0].identity.as_option(), Some(&identity));
    assert_eq!(
        find(&client, "alice", GetTaskRequestTask::TaskKey(TASK_KEY.to_owned()))
            .await
            .unwrap(),
        task
    );
    assert_eq!(task.run_count, 1);
    assert!(!task.active_run.is_set());
    assert_eq!(task.last_run.run_id, RUN_1);
    assert_eq!(task.last_run.error.as_deref(), Some("provider unavailable"));
    assert_eq!(list(&client, "alice").await.len(), 1);
}

#[tokio::test]
async fn the_scheduler_timer_follows_the_task() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let _scheduler = scheduler_service(&server, &client).await;
    let _tasks = tasks_service(&server, &client).await;

    send(&client, "alice", &create(TASK_KEY, hourly(3600), false), None, None)
        .await
        .unwrap();
    let first = task_where(&client, "alice", TASK, armed).await.schedule_id;
    // Created disabled, so the timer is paused from the start.
    timer_becomes(&client, "alice", &first, Some(false)).await;

    let enable = wire::EnableTask {
        task_id: TASK.to_owned(),
    };
    let disable = wire::DisableTask {
        task_id: TASK.to_owned(),
    };
    for _ in 0..2 {
        send(&client, "alice", &enable, None, None).await.unwrap();
        timer_becomes(&client, "alice", &first, Some(true)).await;
        send(&client, "alice", &disable, None, None).await.unwrap();
        timer_becomes(&client, "alice", &first, Some(false)).await;
    }
    send(&client, "alice", &enable, None, None).await.unwrap();
    timer_becomes(&client, "alice", &first, Some(true)).await;

    let current = get(&client, "alice", TASK).await.unwrap();
    let mut renamed = current.definition.as_option().unwrap().clone();
    renamed.title = "renamed".to_owned();
    let update = |definition: wire::TaskDefinition| wire::UpdateTask {
        task_id: TASK.to_owned(),
        definition: MessageField::some(definition),
    };
    send(&client, "alice", &update(renamed.clone()), None, None)
        .await
        .unwrap();
    let task = get(&client, "alice", TASK).await.unwrap();
    assert_eq!(task.schedule_id, first);
    assert!(armed(&task));

    let mut retimed = renamed;
    retimed.trigger = MessageField::some(wire::Trigger {
        kind: Some(hourly(7200)),
    });
    send(&client, "alice", &update(retimed), None, None).await.unwrap();
    let second = task_where(&client, "alice", TASK, armed).await.schedule_id;
    assert_ne!(first, second);
    timer_becomes(&client, "alice", &first, None).await;
    timer_becomes(&client, "alice", &second, Some(true)).await;

    let remove = wire::RemoveTask {
        task_id: TASK.to_owned(),
    };
    send(&client, "alice", &remove, None, None).await.unwrap();
    timer_becomes(&client, "alice", &second, None).await;
    assert_eq!(
        send(&client, "alice", &enable, None, None).await.unwrap_err(),
        refused(Code::FAILED_PRECONDITION, "TASK_REMOVED")
    );
    assert_eq!(
        get(&client, "alice", TASK).await.unwrap_err(),
        refused(Code::NOT_FOUND, "TASK_NOT_FOUND")
    );
    assert!(list(&client, "alice").await.is_empty());
}

#[tokio::test]
async fn timers_catch_up_after_the_scheduler_and_service_restart() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    // The scheduler provisions its delivery stream, then goes away.
    let mut scheduler = scheduler_service(&server, &client).await;
    scheduler.kill().await.unwrap();
    let js = server.jetstream().await;
    js.get_key_value("T3CODE_SCHEDULER_LEASE")
        .await
        .unwrap()
        .purge("active")
        .await
        .unwrap();
    let mut tasks = tasks_service(&server, &client).await;

    send(&client, "alice", &create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    let pending = get(&client, "alice", TASK).await.unwrap();
    assert!(!armed(&pending));

    // Both the unacknowledged event and the read model must survive losing the process.
    tasks.kill().await.unwrap();
    js.get_key_value("T3CODE_TASKS_LEASE")
        .await
        .unwrap()
        .purge("active")
        .await
        .unwrap();
    js.delete_key_value("T3CODE_TASKS").await.unwrap();
    let _tasks = tasks_service(&server, &client).await;
    assert_eq!(list(&client, "alice").await.len(), 1);

    let _scheduler = scheduler_service(&server, &client).await;
    let task = task_where(&client, "alice", TASK, armed).await;
    timer_becomes(&client, "alice", &task.schedule_id, Some(true)).await;
}

#[tokio::test]
async fn owners_see_only_their_own_tasks() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let _tasks = tasks_service(&server, &client).await;

    send(&client, "alice", &create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    let missing = get(&client, "bob", OTHER_TASK).await.unwrap_err();
    assert_eq!(get(&client, "bob", TASK).await.unwrap_err(), missing);
    assert!(list(&client, "bob").await.is_empty());
    let remove = wire::RemoveTask {
        task_id: TASK.to_owned(),
    };
    assert_eq!(
        send(&client, "bob", &remove, None, None).await.unwrap_err(),
        refused(Code::FAILED_PRECONDITION, "TASK_NOT_FOUND")
    );
    send(&client, "bob", &create(TASK_KEY, hourly(7200), true), None, None)
        .await
        .unwrap();
    assert_ne!(
        get(&client, "alice", TASK).await.unwrap().schedule_id,
        get(&client, "bob", TASK).await.unwrap().schedule_id
    );
    // The timer status command has no wire form.
    let unknown = send(&client, "alice", &wire::TaskTimerStatusRecorded::default(), None, None).await;
    assert_eq!(unknown.unwrap_err().code, Code::UNIMPLEMENTED as i32);
}

/// Answers the scheduler's command subject: alice is always refused, bob's
/// scheduler is unavailable twice before it accepts.
async fn fake_scheduler(client: async_nats::Client) {
    let mut requests = client
        .subscribe("t3code.scheduler.v1.*.*.DeciderService.Decide")
        .await
        .unwrap();
    client.flush().await.unwrap();
    tokio::spawn(async move {
        let mut unavailable = 2;
        while let Some(message) = requests.next().await {
            let code = if message.subject.contains(".alice.") {
                Some(Code::PERMISSION_DENIED)
            } else if unavailable > 0 {
                unavailable -= 1;
                Some(Code::UNAVAILABLE)
            } else {
                None
            };
            let mut headers = async_nats::HeaderMap::new();
            let body = match code {
                Some(code) => {
                    headers.insert(ERROR_CODE, (code as i32).to_string());
                    Status {
                        code: code as i32,
                        ..Default::default()
                    }
                    .encode_to_vec()
                }
                None => DecideResponse::default().encode_to_vec(),
            };
            client
                .publish_with_headers(message.reply.unwrap(), headers, body.into())
                .await
                .unwrap();
        }
    });
}

#[tokio::test]
async fn a_refused_timer_is_recorded_and_an_unavailable_scheduler_is_retried() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    fake_scheduler(server.client().await).await;
    let _tasks = tasks_service(&server, &client).await;

    send(&client, "alice", &create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    send(&client, "bob", &create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    task_where(&client, "bob", TASK, armed).await;
    let rejected = task_where(&client, "alice", TASK, |task| {
        matches!(
            task.timer_status.as_option().and_then(|status| status.kind.as_ref()),
            Some(TimerStatusKind::Rejected(_))
        )
    })
    .await;
    let Some(TimerStatusKind::Rejected(rejection)) = &rejected.timer_status.kind else {
        panic!("expected a rejection");
    };
    assert_eq!(rejection.reason, format!("CODE_{}", Code::PERMISSION_DENIED as i32));
}

#[tokio::test]
async fn an_oversized_error_does_not_stop_the_command_host() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let mut tasks = tasks_service(&server, &client).await;

    let command_id = "x".repeat(client.server_info().max_payload - 1024);
    let command = create(TASK_KEY, hourly(3600), true);
    let malformed = send(&client, "alice", &command, Some(&command_id), None).await;
    assert_eq!(malformed.unwrap_err().code, Code::INVALID_ARGUMENT as i32);

    send(&client, "bob", &command, None, None).await.unwrap();
    assert!(tasks.try_wait().unwrap().is_none());
}

#[tokio::test]
async fn a_refused_timer_removal_is_retried() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let responder = server.client().await;
    let mut requests = responder
        .subscribe("t3code.scheduler.v1.*.*.DeciderService.Decide")
        .await
        .unwrap();
    responder.flush().await.unwrap();
    let _tasks = tasks_service(&server, &client).await;
    send(&client, "alice", &create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    let remove = wire::RemoveTask {
        task_id: TASK.to_owned(),
    };

    let mut removals = 0;
    timeout(BOUND, async {
        while removals < 2 {
            let message = requests.next().await.unwrap();
            let request = DecideRequest::decode_from_slice(&message.payload).unwrap();
            let removing = request.command.type_url.ends_with(".RemoveSchedule");
            let mut headers = async_nats::HeaderMap::new();
            let mut body = DecideResponse::default().encode_to_vec();
            if removing {
                removals += 1;
                if removals == 1 {
                    let code = Code::PERMISSION_DENIED as i32;
                    headers.insert(ERROR_CODE, code.to_string());
                    body = Status {
                        code,
                        ..Default::default()
                    }
                    .encode_to_vec();
                }
            }
            responder
                .publish_with_headers(message.reply.unwrap(), headers, body.into())
                .await
                .unwrap();
            if !removing {
                send(&client, "alice", &remove, None, None).await.unwrap();
            }
        }
    })
    .await
    .expect("the refused removal was not retried");
}

#[tokio::test]
async fn a_long_history_is_rebuilt_in_batches() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let js = server.jetstream().await;
    let mut tasks = tasks_service(&server, &client).await;
    send(&client, "alice", &create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    let mut definition = get(&client, "alice", TASK).await.unwrap().definition.unwrap();
    for edit in 0..t3code_tasks::constants::REPLAY_BATCH * 2 {
        definition.title = format!("edit {edit}");
        let update = wire::UpdateTask {
            task_id: TASK.to_owned(),
            definition: MessageField::some(definition.clone()),
        };
        send(&client, "alice", &update, None, None).await.unwrap();
    }
    let expected = get(&client, "alice", TASK).await.unwrap();

    tasks.kill().await.unwrap();
    js.get_key_value("T3CODE_TASKS_LEASE")
        .await
        .unwrap()
        .purge("active")
        .await
        .unwrap();
    js.delete_key_value("T3CODE_TASKS").await.unwrap();
    let _tasks = tasks_service(&server, &client).await;

    let rows = js.get_key_value("T3CODE_TASKS").await.unwrap();
    let checkpoint = rows.get("checkpoint").await.unwrap().unwrap();
    assert_eq!(checkpoint.as_ref(), expected.revision.to_string().as_bytes());
    assert_eq!(get(&client, "alice", TASK).await.unwrap(), expected);

    // The next restart must not replay what a running service already projected.
    let disable = wire::DisableTask {
        task_id: TASK.to_owned(),
    };
    let accepted = send(&client, "alice", &disable, None, None).await.unwrap();
    timeout(BOUND, async {
        while rows.get("checkpoint").await.unwrap().unwrap().as_ref() != accepted.stream_position.to_string().as_bytes()
        {
            sleep(POLL).await;
        }
    })
    .await
    .expect("the checkpoint did not follow new events");
}

#[tokio::test]
async fn a_reply_cannot_be_stored_as_service_data() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let js = server.jetstream().await;
    let _tasks = tasks_service(&server, &client).await;
    let create = DecideRequest {
        command: MessageField::some(Any::pack(
            &create(TASK_KEY, hourly(3600), true),
            <wire::CreateTask as MessageName>::TYPE_URL,
        )),
        ..Default::default()
    };
    let requests = [
        ("TaskQueryService.ListTasks", Vec::new()),
        ("DeciderService.Decide", create.encode_to_vec()),
    ];
    for reply in ["t3code.tasks.events.v1.service.alice.forged", "$KV.T3CODE_TASKS.forged"] {
        for (method, body) in &requests {
            let mut headers = async_nats::HeaderMap::new();
            headers.insert("Content-Type", "application/protobuf");
            let subject = format!("t3code.tasks.v1.service.alice.{method}");
            client
                .publish_with_reply_and_headers(subject, reply, headers, body.clone().into())
                .await
                .unwrap();
        }
    }
    // Nothing above was stored or applied, so this is the first event.
    let accepted = send(&client, "bob", &self::create(TASK_KEY, hourly(3600), true), None, None)
        .await
        .unwrap();
    assert_eq!(accepted.stream_position, 1);
    assert_eq!(
        get(&client, "alice", TASK).await.unwrap_err(),
        refused(Code::NOT_FOUND, "TASK_NOT_FOUND")
    );
    let rows = js.get_key_value("T3CODE_TASKS").await.unwrap();
    assert!(rows.get("forged").await.unwrap().is_none());
    let info = js
        .get_stream("T3CODE_TASK_EVENTS")
        .await
        .unwrap()
        .get_info()
        .await
        .unwrap();
    assert_eq!(info.state.messages, 1);
}
