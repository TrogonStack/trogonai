//! `tasks` subcommand: create, acquire, release, suspend, fulfill, heartbeat, fence, halt, and continue tasks.

use std::collections::HashMap;

use clap::{Args as ClapArgs, Subcommand};
use serde::Serialize;
use serde_json::value::RawValue;

use super::client::{
    make_envelope, parse_key_values, print_response, send, ClientAction, ClientFlags, ClientValue,
};

#[derive(ClapArgs, Debug)]
#[command(about = "Manage tasks")]
pub struct Args {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    Get(GetArgs),
    Create(CreateArgs),
    Acquire(AcquireArgs),
    Release(ReleaseArgs),
    Heartbeat(HeartbeatArgs),
    Fulfill(FulfillArgs),
    Suspend(SuspendArgs),
    Fence(FenceArgs),
    Halt(HaltArgs),
    Continue(ContinueArgs),
    Search(SearchArgs),
}

// ---- get ----

#[derive(ClapArgs, Debug)]
#[command(about = "Get a task")]
pub struct GetArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,
}

// ---- create ----

#[derive(ClapArgs, Debug)]
#[command(about = "Create a task with an associated promise")]
pub struct CreateArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task / promise ID
    pub id: String,

    /// Process ID (required)
    #[arg(long, required = true)]
    pub pid: String,

    /// Task lease TTL (required)
    #[arg(long, required = true)]
    pub ttl: String,

    /// Action promise timeout (required)
    #[arg(long, required = true)]
    pub action_timeout: String,

    /// Action promise param data
    #[arg(long, default_value = "")]
    pub action_param_data: String,

    /// Action promise param header (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub action_param_header: Vec<String>,

    /// Action promise tag (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub action_tag: Vec<String>,
}

// ---- acquire ----

#[derive(ClapArgs, Debug)]
#[command(about = "Acquire a task")]
pub struct AcquireArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,

    /// Task version (required)
    #[arg(long, required = true)]
    pub version: i32,

    /// Process ID (required)
    #[arg(long, required = true)]
    pub pid: String,

    /// Task lease TTL (required)
    #[arg(long, required = true)]
    pub ttl: String,
}

// ---- release ----

#[derive(ClapArgs, Debug)]
#[command(about = "Release a task")]
pub struct ReleaseArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,

    /// Task version (required)
    #[arg(long, required = true)]
    pub version: i32,
}

// ---- heartbeat ----

#[derive(ClapArgs, Debug)]
#[command(about = "Send a heartbeat for acquired tasks")]
pub struct HeartbeatArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Process ID (required)
    #[arg(long, required = true)]
    pub pid: String,

    /// Task ref as id:version (repeatable, required)
    #[arg(long, required = true, action = clap::ArgAction::Append)]
    pub task: Vec<String>,
}

// ---- fulfill ----

#[derive(ClapArgs, Debug)]
#[command(about = "Fulfill a task by settling its promise")]
pub struct FulfillArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task / promise ID
    pub id: String,

    /// Task version (required)
    #[arg(long, required = true)]
    pub version: i32,

    /// Settlement state: resolved|rejected|rejected_canceled (required)
    #[arg(long, required = true)]
    pub state: String,

    /// Value data
    #[arg(long, default_value = "")]
    pub value_data: String,

    /// Value header (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub value_header: Vec<String>,
}

// ---- suspend ----

#[derive(ClapArgs, Debug)]
#[command(about = "Suspend a task, waiting on promises")]
pub struct SuspendArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,

    /// Task version (required)
    #[arg(long, required = true)]
    pub version: i32,

    /// Promise ID to wait on (repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub on: Vec<String>,
}

// ---- fence ----

#[derive(ClapArgs, Debug)]
#[command(about = "Execute an action fenced by a task version")]
pub struct FenceArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,

    /// Task version (required)
    #[arg(long, required = true)]
    pub version: i32,

    /// Action envelope as raw JSON (required)
    #[arg(long, required = true)]
    pub action: String,
}

// ---- halt ----

#[derive(ClapArgs, Debug)]
#[command(about = "Halt a task")]
pub struct HaltArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,
}

// ---- continue ----

#[derive(ClapArgs, Debug)]
#[command(about = "Continue a halted task")]
pub struct ContinueArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Task ID
    pub id: String,
}

// ---- search ----

#[derive(ClapArgs, Debug)]
#[command(about = "Search tasks")]
pub struct SearchArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Filter by task state
    #[arg(long)]
    pub state: Option<String>,

    /// Max number of results per page (default 100, capped at 1000)
    #[arg(long)]
    pub limit: Option<i64>,

    /// Pagination cursor (last id from previous page)
    #[arg(long)]
    pub cursor: Option<String>,
}

// ---- run ----

pub async fn run(args: Args) -> anyhow::Result<()> {
    match args.cmd {
        Cmd::Get(a) => run_get(a).await,
        Cmd::Create(a) => run_create(a).await,
        Cmd::Acquire(a) => run_acquire(a).await,
        Cmd::Release(a) => run_release(a).await,
        Cmd::Heartbeat(a) => run_heartbeat(a).await,
        Cmd::Fulfill(a) => run_fulfill(a).await,
        Cmd::Suspend(a) => run_suspend(a).await,
        Cmd::Fence(a) => run_fence(a).await,
        Cmd::Halt(a) => run_halt(a).await,
        Cmd::Continue(a) => run_continue(a).await,
        Cmd::Search(a) => run_search(a).await,
    }
}

async fn run_get(a: GetArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
    }
    let env = make_envelope("task.get", &Payload { id: a.id })?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_create(a: CreateArgs) -> anyhow::Result<()> {
    let ttl = humantime::parse_duration(&a.ttl).map_err(|e| anyhow::anyhow!("--ttl: {e}"))?;
    let action_timeout = humantime::parse_duration(&a.action_timeout)
        .map_err(|e| anyhow::anyhow!("--action-timeout: {e}"))?;

    let timeout_at = (chrono::Utc::now()
        + chrono::Duration::from_std(action_timeout)
            .map_err(|e| anyhow::anyhow!("action-timeout overflow: {e}"))?)
    .timestamp_millis();

    let param_headers = parse_key_values(&a.action_param_header);
    let tags = parse_key_values(&a.action_tag);

    #[derive(Serialize)]
    struct ActionData {
        id: String,
        #[serde(rename = "timeoutAt")]
        timeout_at: i64,
        param: ClientValue,
        tags: HashMap<String, String>,
    }
    let action_data = ActionData {
        id: a.id.clone(),
        timeout_at,
        param: ClientValue {
            headers: if param_headers.is_empty() {
                None
            } else {
                Some(param_headers)
            },
            data: a.action_param_data,
        },
        tags,
    };
    let action_data_bytes = serde_json::to_vec(&action_data)?;
    let action_data_raw = RawValue::from_string(String::from_utf8(action_data_bytes).unwrap())?;

    let action = ClientAction {
        kind: "promise.create".to_owned(),
        data: action_data_raw,
    };
    let action_bytes = serde_json::to_vec(&action)?;
    let action_raw = RawValue::from_string(String::from_utf8(action_bytes).unwrap())?;

    #[derive(Serialize)]
    struct Payload {
        pid: String,
        ttl: i64,
        action: Box<RawValue>,
    }
    let payload = Payload {
        pid: a.pid,
        ttl: ttl.as_millis() as i64,
        action: action_raw,
    };
    let env = make_envelope("task.create", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_acquire(a: AcquireArgs) -> anyhow::Result<()> {
    let ttl = humantime::parse_duration(&a.ttl).map_err(|e| anyhow::anyhow!("--ttl: {e}"))?;

    #[derive(Serialize)]
    struct Payload {
        id: String,
        version: i32,
        pid: String,
        ttl: i64,
    }
    let payload = Payload {
        id: a.id,
        version: a.version,
        pid: a.pid,
        ttl: ttl.as_millis() as i64,
    };
    let env = make_envelope("task.acquire", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_release(a: ReleaseArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
        version: i32,
    }
    let payload = Payload {
        id: a.id,
        version: a.version,
    };
    let env = make_envelope("task.release", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_heartbeat(a: HeartbeatArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct TaskItem {
        id: String,
        version: i32,
    }

    let mut items = Vec::with_capacity(a.task.len());
    for ref_str in &a.task {
        let (id, ver) = parse_task_ref(ref_str)?;
        items.push(TaskItem { id, version: ver });
    }

    #[derive(Serialize)]
    struct Payload {
        pid: String,
        tasks: Vec<TaskItem>,
    }
    let payload = Payload {
        pid: a.pid,
        tasks: items,
    };
    let env = make_envelope("task.heartbeat", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_fulfill(a: FulfillArgs) -> anyhow::Result<()> {
    let value_headers = parse_key_values(&a.value_header);

    #[derive(Serialize)]
    struct SettleData {
        id: String,
        state: String,
        value: ClientValue,
    }
    let settle = SettleData {
        id: a.id.clone(),
        state: a.state,
        value: ClientValue {
            headers: if value_headers.is_empty() {
                None
            } else {
                Some(value_headers)
            },
            data: a.value_data,
        },
    };
    let settle_bytes = serde_json::to_vec(&settle)?;
    let settle_raw = RawValue::from_string(String::from_utf8(settle_bytes).unwrap())?;

    let action = ClientAction {
        kind: "promise.settle".to_owned(),
        data: settle_raw,
    };
    let action_bytes = serde_json::to_vec(&action)?;
    let action_raw = RawValue::from_string(String::from_utf8(action_bytes).unwrap())?;

    #[derive(Serialize)]
    struct Payload {
        id: String,
        version: i32,
        action: Box<RawValue>,
    }
    let payload = Payload {
        id: a.id,
        version: a.version,
        action: action_raw,
    };
    let env = make_envelope("task.fulfill", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_suspend(a: SuspendArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct CallbackData {
        awaited: String,
        awaiter: String,
    }

    let mut actions: Vec<Box<RawValue>> = Vec::with_capacity(a.on.len());
    for promise_id in &a.on {
        let cb = CallbackData {
            awaited: promise_id.clone(),
            awaiter: a.id.clone(),
        };
        let cb_bytes = serde_json::to_vec(&cb)?;
        let cb_raw = RawValue::from_string(String::from_utf8(cb_bytes).unwrap())?;
        let action = ClientAction {
            kind: "promise.register_callback".to_owned(),
            data: cb_raw,
        };
        let action_bytes = serde_json::to_vec(&action)?;
        let action_raw = RawValue::from_string(String::from_utf8(action_bytes).unwrap())?;
        actions.push(action_raw);
    }

    #[derive(Serialize)]
    struct Payload {
        id: String,
        version: i32,
        actions: Vec<Box<RawValue>>,
    }
    let payload = Payload {
        id: a.id,
        version: a.version,
        actions,
    };
    let env = make_envelope("task.suspend", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_fence(a: FenceArgs) -> anyhow::Result<()> {
    let action_raw = RawValue::from_string(a.action)
        .map_err(|e| anyhow::anyhow!("--action is not valid JSON: {e}"))?;

    #[derive(Serialize)]
    struct Payload {
        id: String,
        version: i32,
        action: Box<RawValue>,
    }
    let payload = Payload {
        id: a.id,
        version: a.version,
        action: action_raw,
    };
    let env = make_envelope("task.fence", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_halt(a: HaltArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
    }
    let env = make_envelope("task.halt", &Payload { id: a.id })?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_continue(a: ContinueArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
    }
    let env = make_envelope("task.continue", &Payload { id: a.id })?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_search(a: SearchArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        state: Option<String>,
        limit: Option<i64>,
        cursor: Option<String>,
    }
    let env = make_envelope(
        "task.search",
        &Payload {
            state: a.state,
            limit: a.limit,
            cursor: a.cursor,
        },
    )?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

/// Splits a task ref `id:version` on the LAST colon.
pub fn parse_task_ref(s: &str) -> anyhow::Result<(String, i32)> {
    let (id, ver_str) = s
        .rsplit_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid task ref {:?}: expected id:version", s))?;
    if ver_str.is_empty() {
        return Err(anyhow::anyhow!(
            "invalid version in task ref {:?}: empty string",
            s
        ));
    }
    let ver: i32 = ver_str
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid version in task ref {:?}: {}", s, e))?;
    Ok((id.to_owned(), ver))
}
