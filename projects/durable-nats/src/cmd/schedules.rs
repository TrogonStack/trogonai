//! `schedules` subcommand: create, get, and delete cron-driven promise schedules.

use std::collections::HashMap;

use clap::{Args as ClapArgs, Subcommand};
use serde::Serialize;

use super::client::{
    make_envelope, parse_key_values, print_response, send, ClientFlags, ClientValue,
};

#[derive(ClapArgs, Debug)]
#[command(about = "Manage schedules")]
pub struct Args {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    Get(GetArgs),
    Create(CreateArgs),
    Delete(DeleteArgs),
    Search(SearchArgs),
}

// ---- get ----

#[derive(ClapArgs, Debug)]
#[command(about = "Get a schedule")]
pub struct GetArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Schedule ID
    pub id: String,
}

// ---- create ----

#[derive(ClapArgs, Debug)]
#[command(about = "Create a schedule")]
pub struct CreateArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Schedule ID
    pub id: String,

    /// Cron expression (required)
    #[arg(long, required = true)]
    pub cron: String,

    /// Promise ID template (required)
    #[arg(long, required = true)]
    pub promise_id: String,

    /// Promise timeout duration
    #[arg(long, default_value = "1h")]
    pub promise_timeout: String,

    /// Promise param data
    #[arg(long, default_value = "")]
    pub promise_param_data: String,

    /// Promise param header (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub promise_param_header: Vec<String>,

    /// Promise tag (key=value, repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub promise_tag: Vec<String>,
}

// ---- delete ----

#[derive(ClapArgs, Debug)]
#[command(about = "Delete a schedule")]
pub struct DeleteArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Schedule ID
    pub id: String,
}

// ---- search ----

#[derive(ClapArgs, Debug)]
#[command(about = "Search schedules")]
pub struct SearchArgs {
    #[command(flatten)]
    pub client: ClientFlags,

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
        Cmd::Delete(a) => run_delete(a).await,
        Cmd::Search(a) => run_search(a).await,
    }
}

async fn run_get(a: GetArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
    }
    let env = make_envelope("schedule.get", &Payload { id: a.id })?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_create(a: CreateArgs) -> anyhow::Result<()> {
    let promise_timeout = humantime::parse_duration(&a.promise_timeout)
        .map_err(|e| anyhow::anyhow!("--promise-timeout: {e}"))?;

    let param_headers = parse_key_values(&a.promise_param_header);
    let tags = parse_key_values(&a.promise_tag);

    #[derive(Serialize)]
    struct Payload {
        id: String,
        cron: String,
        #[serde(rename = "promiseId")]
        promise_id: String,
        #[serde(rename = "promiseTimeout")]
        promise_timeout: i64,
        #[serde(rename = "promiseParam")]
        promise_param: ClientValue,
        #[serde(rename = "promiseTags")]
        promise_tags: HashMap<String, String>,
    }
    let payload = Payload {
        id: a.id,
        cron: a.cron,
        promise_id: a.promise_id,
        promise_timeout: promise_timeout.as_millis() as i64,
        promise_param: ClientValue {
            headers: if param_headers.is_empty() {
                None
            } else {
                Some(param_headers)
            },
            data: a.promise_param_data,
        },
        promise_tags: tags,
    };
    let env = make_envelope("schedule.create", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_delete(a: DeleteArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        id: String,
    }
    let env = make_envelope("schedule.delete", &Payload { id: a.id })?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}

async fn run_search(a: SearchArgs) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Payload {
        limit: Option<i64>,
        cursor: Option<String>,
    }
    let env = make_envelope(
        "schedule.search",
        &Payload {
            limit: a.limit,
            cursor: a.cursor,
        },
    )?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}
