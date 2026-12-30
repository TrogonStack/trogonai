use std::time::Duration;

use uuid::Uuid;

pub const PREFIX: &str = "t3code.tasks.v1";
pub const EVENTS_STREAM: &str = "T3CODE_TASK_EVENTS";
pub const EVENTS_SUBJECT_ROOT: &str = "t3code.tasks.events.v1";
pub const EVENTS_FILTER: &str = "t3code.tasks.events.v1.>";
pub const TASKS_BUCKET: &str = "T3CODE_TASKS";
pub const CHECKPOINT_KEY: &str = "checkpoint";
pub const TIMERS_CONSUMER: &str = "t3code-tasks-timers";
pub const LEASE_BUCKET: &str = "T3CODE_TASKS_LEASE";
pub const LEASE_KEY: &str = "active";
pub const LEASE_SECONDS: u64 = 30;
pub const RENEW_SECONDS: u64 = 5;
pub const QUEUE_GROUP: &str = "t3code-tasks";

pub const ERROR_DOMAIN: &str = "trogonai.t3code.tasks.v1alpha1";
pub const QUERY_SERVICE: &str = "TaskQueryService";
pub const GET_TASK: &str = "GetTask";
pub const LIST_TASKS: &str = "ListTasks";
pub const FINGERPRINT_HEADER: &str = "task-command-fingerprint";

pub const SCHEDULER_PREFIX: &str = "t3code.scheduler.v1";
pub const SCHEDULER_ERROR_DOMAIN: &str = "scheduler.schedules";
/// Subjects no caller's inbox can be in: this family of services and NATS's own.
pub const RESERVED_REPLY_PREFIXES: [&str; 2] = ["t3code.", "$"];
pub const DUE_SUBJECT_ROOT: &str = "t3code.due.v1";
pub const DUE_CONTENT_TYPE: &str = "application/json";
pub const CATCHUP_WINDOW: Duration = Duration::from_secs(10 * 60);

pub const MAX_ID_BYTES: usize = 256;
pub const MAX_SOURCE_TASK_ID_BYTES: usize = 1024;
/// Namespace of every task id. Changing it gives existing tasks new ids.
pub const TASK_ID_NAMESPACE: Uuid = Uuid::from_u128(0xa4e8_d9f2_6c1b_4f0e_9b57_3d2a_81c6_e5f4);
pub const MAX_TITLE_BYTES: usize = 512;
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
pub const MAX_LAUNCH_BYTES: usize = 32 * 1024;
pub const MAX_RUN_ERROR_BYTES: usize = 4 * 1024;
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);
pub const MAX_INTERVAL: Duration = Duration::from_secs(366 * 24 * 60 * 60);
/// Seconds of 0001-01-01T00:00:00Z and 9999-12-31T23:59:59Z, the protobuf `Timestamp` range.
pub const MIN_TIMESTAMP_SECONDS: i64 = -62_135_596_800;
pub const MAX_TIMESTAMP_SECONDS: i64 = 253_402_300_799;

/// How many accepted commands a task remembers for retries.
pub const ACCEPTED_COMMANDS: usize = 64;
pub const PROJECTION_CAS_ATTEMPTS: u32 = 16;
/// Events held in memory at once while a row or the read model is rebuilt.
pub const REPLAY_BATCH: u64 = 256;
pub const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(10);
pub const CONFLICT_RETRIES: u32 = 3;

/// A status message is sent twice, as a header and in the body.
pub const MAX_STATUS_MESSAGE_BYTES: usize = 1024;

pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
pub const QUERY_CONCURRENCY: usize = 16;
pub const COMMAND_CONCURRENCY: usize = 32;
pub const TIMER_CONCURRENCY: usize = 32;
pub const TIMER_ACK_WAIT: Duration = Duration::from_secs(60);
pub const TIMER_MAX_ACK_PENDING: i64 = 10_000;
pub const TIMER_MIN_BACKOFF: Duration = Duration::from_millis(500);
pub const TIMER_MAX_BACKOFF: Duration = Duration::from_secs(15);
