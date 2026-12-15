//! `versions` subcommand: tell an operator when a `ctx.version` branch can be removed.

use std::collections::HashMap;

use clap::{Args as ClapArgs, Subcommand};
use durable_nats::protocol::Promise;
use durable_nats::versions::{evaluate, ChangeId, EpochMillis, MarkerScope, TAG_FN, TAG_VERSION};
use serde::{Deserialize, Serialize};

use super::client::{make_envelope, send, ClientFlags};

const EXIT_NOT_SAFE: i32 = 2;
const PAGE_SIZE: i64 = 1000;

#[derive(ClapArgs, Debug)]
#[command(about = "Inspect ctx.version markers")]
pub struct Args {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    Check(CheckArgs),
}

#[derive(ClapArgs, Debug)]
#[command(
    about = "Check whether the 0 branch of a ctx.version change can be removed",
    long_about = "Check whether the 0 branch of a ctx.version change can be removed.\n\nExit code 0 when safe, 2 when not safe, 1 on any other error."
)]
pub struct CheckArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// The change_id passed to ctx.version
    #[arg(value_parser = ChangeId::parse)]
    pub change_id: ChangeId,

    /// Only consider runs of this function (the workflow:fn tag)
    #[arg(long = "fn")]
    pub function: Option<String>,

    /// Treat unmarked runs created before this instant as blocking (RFC 3339 or epoch milliseconds)
    #[arg(long, value_parser = EpochMillis::parse)]
    pub since: Option<EpochMillis>,

    /// Print the report as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Serialize)]
struct SearchPayload {
    state: Option<String>,
    tags: HashMap<String, String>,
    limit: i64,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct SearchPage {
    promises: Vec<Promise>,
    cursor: Option<String>,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    match args.cmd {
        Cmd::Check(a) => run_check(a).await,
    }
}

async fn search_all(
    client: &ClientFlags,
    state: Option<&str>,
    tags: HashMap<String, String>,
) -> anyhow::Result<Vec<Promise>> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let payload = SearchPayload {
            state: state.map(str::to_owned),
            tags: tags.clone(),
            limit: PAGE_SIZE,
            cursor: cursor.take(),
        };
        let env = make_envelope("promise.search", &payload)?;
        let (resp, err) = send(&client.nats_url, &client.origin, env).await;
        if let Some(e) = err {
            return Err(e);
        }
        let page: SearchPage = serde_json::from_str(resp.data.get())
            .map_err(|e| anyhow::anyhow!("decode promise.search reply: {e}"))?;
        all.extend(page.promises);
        match page.cursor {
            Some(c) => cursor = Some(c),
            None => return Ok(all),
        }
    }
}

async fn run_check(a: CheckArgs) -> anyhow::Result<()> {
    let markers = search_all(
        &a.client,
        None,
        HashMap::from([(TAG_VERSION.to_owned(), a.change_id.to_string())]),
    )
    .await?;

    let (runs, scope) = match &a.function {
        Some(name) => (
            search_all(
                &a.client,
                None,
                HashMap::from([(TAG_FN.to_owned(), name.clone())]),
            )
            .await?,
            MarkerScope::ListedRunsOnly,
        ),
        None => (
            search_all(&a.client, Some("pending"), HashMap::new()).await?,
            MarkerScope::AnyRun,
        ),
    };

    let report = evaluate(&a.change_id, &runs, &markers, a.since, scope);
    if a.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.render());
    }
    if !report.zero_branch_removable {
        std::process::exit(EXIT_NOT_SAFE);
    }
    Ok(())
}
