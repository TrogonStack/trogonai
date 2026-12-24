//! `promises journal` and `promises runs`: read-only run inspection over NATS.

use clap::Args as ClapArgs;
use futures::StreamExt;
use serde::Deserialize;
use serde::Serialize;

use durable_nats::journal::{self, PromiseSource, RunInspection, SearchPage, SearchQuery};
use durable_nats::protocol::Promise;

use super::client::{make_envelope, new_client_corr_id, ClientFlags, Envelope};

#[derive(ClapArgs, Debug)]
#[command(about = "Show a run's journal: children, version markers, in-flight markers")]
pub struct JournalArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Root promise ID of the run
    pub root_id: String,

    /// Emit JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

#[derive(ClapArgs, Debug)]
#[command(about = "Explain why a run is waiting, or show its terminal outcome")]
pub struct InspectArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Root promise ID of the run
    pub root_id: String,

    /// Emit JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

#[derive(ClapArgs, Debug)]
#[command(about = "List root runs of a function")]
pub struct RunsArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Function name (matched against the workflow:fn tag)
    #[arg(long = "fn")]
    pub function: String,

    /// Only runs in this promise state, for example pending
    #[arg(long)]
    pub state: Option<String>,

    /// Emit JSON instead of a table
    #[arg(long)]
    pub json: bool,
}

#[derive(ClapArgs, Debug)]
#[command(about = "Report retention candidates without deleting anything")]
pub struct RetentionReportArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Minimum age of a settled record before it is reported as eligible.
    #[arg(long, default_value = "30d")]
    pub older_than: String,

    /// Emit JSON instead of a table.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Serialize)]
struct RetentionItem {
    id: String,
    state: String,
    class: &'static str,
    reason: &'static str,
    settled_at: Option<i64>,
}

#[derive(Debug, Serialize)]
struct RetentionReport {
    older_than_ms: i64,
    generated_at: i64,
    items: Vec<RetentionItem>,
}

fn retention_class(promise: &Promise, now: i64, age_ms: i64) -> (&'static str, &'static str) {
    let age_ok = promise
        .settled_at
        .is_some_and(|settled| now.saturating_sub(settled) >= age_ms);
    if promise.is_pending() {
        ("retain", "pending record may still be needed by a live run")
    } else if promise.settled_at.is_none() {
        ("unknown", "terminal record has no settlement timestamp")
    } else if !age_ok {
        (
            "retain",
            "settled record is newer than the requested window",
        )
    } else if promise
        .tags
        .contains_key(durable_nats::constants::TAG_PARENT)
    {
        (
            "unknown",
            "child reachability requires an origin-scoped journal check",
        )
    } else {
        (
            "eligible",
            "settled root is older than the requested window",
        )
    }
}

struct NatsSource {
    nc: async_nats::Client,
    origin: String,
}

impl NatsSource {
    async fn connect(flags: &ClientFlags) -> anyhow::Result<Self> {
        let nc = async_nats::connect(&flags.nats_url)
            .await
            .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
        Ok(NatsSource {
            nc,
            origin: flags.origin.clone(),
        })
    }

    async fn request(&self, kind: &str, payload: &impl Serialize) -> anyhow::Result<Envelope> {
        let mut req = make_envelope(kind, payload)?;
        req.head.corr_id = new_client_corr_id();
        req.head.version = durable_nats::protocol::VERSION.to_string();
        req.head.origin = self.origin.clone();

        let inbox = self.nc.new_inbox();
        let mut sub = self
            .nc
            .subscribe(inbox.clone())
            .await
            .map_err(|e| anyhow::anyhow!("subscribe: {e}"))?;
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Workflow-Reply-To", inbox.as_str());
        self.nc
            .publish_with_headers(
                durable_nats::stream::publish_subject(&self.origin),
                headers,
                serde_json::to_vec(&req)?.into(),
            )
            .await
            .map_err(|e| anyhow::anyhow!("publish: {e}"))?;

        let msg = tokio::time::timeout(std::time::Duration::from_secs(30), sub.next())
            .await
            .map_err(|_| anyhow::anyhow!("reply timeout after 30s"))?
            .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;
        Ok(serde_json::from_slice(&msg.payload)?)
    }
}

#[derive(Deserialize)]
struct GetData {
    promise: Promise,
}

#[derive(Deserialize)]
struct SearchData {
    promises: Vec<Promise>,
    #[serde(default)]
    cursor: Option<String>,
}

impl PromiseSource for NatsSource {
    async fn get(&self, id: &str) -> anyhow::Result<Option<Promise>> {
        let env = self
            .request("promise.get", &serde_json::json!({ "id": id }))
            .await?;
        match env.head.status {
            404 => Ok(None),
            s if s >= 400 => Err(anyhow::anyhow!(
                "promise.get {id}: server error: status {s}"
            )),
            _ => Ok(Some(
                serde_json::from_str::<GetData>(env.data.get())?.promise,
            )),
        }
    }

    async fn search(&self, query: &SearchQuery) -> anyhow::Result<SearchPage> {
        let env = self.request("promise.search", query).await?;
        if env.head.status >= 400 {
            anyhow::bail!("promise.search: server error: status {}", env.head.status);
        }
        let data: SearchData = serde_json::from_str(env.data.get())?;
        Ok(SearchPage {
            promises: data.promises,
            cursor: data.cursor,
        })
    }
}

pub async fn run_journal(a: JournalArgs) -> anyhow::Result<()> {
    let source = NatsSource::connect(&a.client).await?;
    let Some(found) = journal::walk(&source, &a.root_id).await? else {
        anyhow::bail!("promise {} not found", a.root_id);
    };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&found)?);
    } else {
        print!("{}", journal::format_journal(&found));
    }
    Ok(())
}

pub async fn run_inspect(a: InspectArgs) -> anyhow::Result<()> {
    let source = NatsSource::connect(&a.client).await?;
    let env = source
        .request("run.inspect", &serde_json::json!({ "id": a.root_id }))
        .await?;
    match env.head.status {
        404 => anyhow::bail!("promise {} not found", a.root_id),
        status if status >= 400 => {
            anyhow::bail!("run.inspect {}: server error: status {status}", a.root_id)
        }
        _ => {}
    }
    let inspection: RunInspection = serde_json::from_str(env.data.get())?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&inspection)?);
    } else {
        print!("{}", journal::format_inspection(&inspection));
    }
    Ok(())
}

pub async fn run_runs(a: RunsArgs) -> anyhow::Result<()> {
    let source = NatsSource::connect(&a.client).await?;
    let runs = journal::list_runs(&source, &a.function, a.state.as_deref()).await?;
    if a.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "runs": runs }))?
        );
    } else {
        print!("{}", journal::format_runs(&runs));
    }
    Ok(())
}

pub async fn run_retention_report(a: RetentionReportArgs) -> anyhow::Result<()> {
    let age = humantime::parse_duration(&a.older_than)
        .map_err(|e| anyhow::anyhow!("--older-than: {e}"))?;
    let age_ms =
        i64::try_from(age.as_millis()).map_err(|_| anyhow::anyhow!("--older-than is too large"))?;
    let now = chrono::Utc::now().timestamp_millis();
    let source = NatsSource::connect(&a.client).await?;
    let mut cursor = None;
    let mut items = Vec::new();
    loop {
        let page = source
            .search(&SearchQuery {
                limit: Some(1000),
                cursor,
                ..SearchQuery::default()
            })
            .await?;
        for promise in page.promises {
            let (class, reason) = retention_class(&promise, now, age_ms);
            items.push(RetentionItem {
                id: promise.id,
                state: promise.state,
                class,
                reason,
                settled_at: promise.settled_at,
            });
        }
        cursor = page.cursor;
        if cursor.is_none() {
            break;
        }
    }
    let report = RetentionReport {
        older_than_ms: age_ms,
        generated_at: now,
        items,
    };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("retention report at {}", report.generated_at);
        println!("window: {} ms", report.older_than_ms);
        for item in report.items {
            println!(
                "{}\t{}\t{}\t{}",
                item.class, item.state, item.id, item.reason
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::retention_class;
    use durable_nats::protocol::Promise;
    use std::collections::HashMap;

    fn promise(state: &str, settled_at: Option<i64>, parent: bool) -> Promise {
        let mut tags = HashMap::new();
        if parent {
            tags.insert("workflow:parent".to_owned(), "root".to_owned());
        }
        Promise {
            id: "id".to_owned(),
            state: state.to_owned(),
            param: Default::default(),
            value: Default::default(),
            tags,
            timeout_at: 0,
            created_at: 0,
            settled_at,
            settlement_seq: None,
        }
    }

    #[test]
    fn retention_report_is_conservative() {
        assert_eq!(
            retention_class(&promise("pending", None, false), 10_000, 1),
            ("retain", "pending record may still be needed by a live run")
        );
        assert_eq!(
            retention_class(&promise("resolved", None, false), 10_000, 1),
            ("unknown", "terminal record has no settlement timestamp")
        );
        assert_eq!(
            retention_class(&promise("resolved", Some(9_999), false), 10_000, 10),
            (
                "retain",
                "settled record is newer than the requested window"
            )
        );
        assert_eq!(
            retention_class(&promise("resolved", Some(1), true), 10_000, 10),
            (
                "unknown",
                "child reachability requires an origin-scoped journal check"
            )
        );
        assert_eq!(
            retention_class(&promise("resolved", Some(1), false), 10_000, 10),
            (
                "eligible",
                "settled root is older than the requested window"
            )
        );
    }
}
