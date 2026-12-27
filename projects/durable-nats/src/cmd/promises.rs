//! `promises` subcommand: create, get, and settle promises.

use std::collections::HashMap;

use clap::{Args as ClapArgs, Subcommand};
use serde::Serialize;

use super::client::{
    make_envelope, parse_key_values, print_response, send, ClientFlags, ClientValue,
};
use super::journal::{self, InspectArgs, JournalArgs, RetentionReportArgs, RunsArgs};
use super::retention::{self, ArchiveArgs, DeleteArchiveArgs};

#[derive(ClapArgs, Debug)]
#[command(about = "Manage promises")]
pub struct Args {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    Get(GetArgs),
    Create(CreateArgs),
    RegisterCallback(RegisterCallbackArgs),
    RegisterListener(RegisterListenerArgs),
    Search(SearchArgs),
    Inspect(InspectArgs),
    Journal(JournalArgs),
    Runs(RunsArgs),
    RetentionReport(RetentionReportArgs),
    Archive(ArchiveArgs),
    DeleteArchive(DeleteArchiveArgs),
}

// ---- get ----

#[derive(ClapArgs, Debug)]
#[command(about = "Get a promise")]
pub struct GetArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Promise ID
    pub id: String,
}

// ---- create ----

#[derive(ClapArgs, Debug)]
#[command(about = "Create a promise")]
pub struct CreateArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Promise ID
    pub id: String,

    /// Promise timeout duration
    #[arg(short = 't', long, default_value = "1h")]
    pub timeout: String,

    /// Param data
    #[arg(long, default_value = "")]
    pub param_data: String,

    /// Param header (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub param_header: Vec<String>,

    /// Tag (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub tag: Vec<String>,
}

// ---- register-callback ----

#[derive(ClapArgs, Debug)]
#[command(about = "Register a callback on a promise")]
pub struct RegisterCallbackArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Awaited promise ID
    pub awaited: String,

    /// Awaiter promise ID
    pub awaiter: String,
}

// ---- register-listener ----

#[derive(ClapArgs, Debug)]
#[command(about = "Register a listener on a promise")]
pub struct RegisterListenerArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Awaited promise ID
    pub awaited: String,

    /// Listener address (required)
    #[arg(long, required = true)]
    pub address: String,
}

// ---- search ----

#[derive(ClapArgs, Debug)]
#[command(about = "Search promises")]
pub struct SearchArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Filter by promise state
    #[arg(long)]
    pub state: Option<String>,

    /// Filter by tag (key=value, repeatable, subset match)
    #[arg(long, action = clap::ArgAction::Append)]
    pub tag: Vec<String>,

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
        Cmd::RegisterCallback(a) => run_register_callback(a).await,
        Cmd::RegisterListener(a) => run_register_listener(a).await,
        Cmd::Search(a) => run_search(a).await,
        Cmd::Inspect(a) => journal::run_inspect(a).await,
        Cmd::Journal(a) => journal::run_journal(a).await,
        Cmd::Runs(a) => journal::run_runs(a).await,
        Cmd::RetentionReport(a) => journal::run_retention_report(a).await,
        Cmd::Archive(a) => retention::run_archive(a).await,
        Cmd::DeleteArchive(a) => retention::run_delete_archive(a).await,
    }
}

async fn run_get(a: GetArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
    }
    let env = make_envelope("promise.get", &Payload { id: a.id })?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_create(a: CreateArgs) -> anyhow::Result<()> {
    let timeout =
        humantime::parse_duration(&a.timeout).map_err(|e| anyhow::anyhow!("--timeout: {e}"))?;
    let timeout_at = (chrono::Utc::now()
        + chrono::Duration::from_std(timeout)
            .map_err(|e| anyhow::anyhow!("timeout overflow: {e}"))?)
    .timestamp_millis();

    let param_headers = parse_key_values(&a.param_header);
    let tags = parse_key_values(&a.tag);

    #[derive(Serialize)]
    struct Payload {
        id: String,
        #[serde(rename = "timeoutAt")]
        timeout_at: i64,
        param: ClientValue,
        tags: HashMap<String, String>,
    }
    let payload = Payload {
        id: a.id,
        timeout_at,
        param: ClientValue {
            headers: if param_headers.is_empty() {
                None
            } else {
                Some(param_headers)
            },
            data: a.param_data,
        },
        tags,
    };
    let env = make_envelope("promise.create", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_register_callback(a: RegisterCallbackArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        awaited: String,
        awaiter: String,
    }
    let env = make_envelope(
        "promise.register_callback",
        &Payload {
            awaited: a.awaited,
            awaiter: a.awaiter,
        },
    )?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_register_listener(a: RegisterListenerArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        awaited: String,
        address: String,
    }
    let env = make_envelope(
        "promise.register_listener",
        &Payload {
            awaited: a.awaited,
            address: a.address,
        },
    )?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_search(a: SearchArgs) -> anyhow::Result<()> {
    let tags = parse_key_values(&a.tag);

    #[derive(Serialize)]
    struct Payload {
        state: Option<String>,
        tags: HashMap<String, String>,
        limit: Option<i64>,
        cursor: Option<String>,
    }
    let env = make_envelope(
        "promise.search",
        &Payload {
            state: a.state,
            tags,
            limit: a.limit,
            cursor: a.cursor,
        },
    )?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}
