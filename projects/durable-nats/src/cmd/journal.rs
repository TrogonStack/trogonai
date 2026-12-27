//! `promises journal` and `promises runs`: read-only run inspection over NATS.

use clap::Args as ClapArgs;
use futures::StreamExt;
use serde::Deserialize;
use serde::Serialize;

use durable_nats::journal::{self, PromiseSource, RunInspection, SearchPage, SearchQuery};
use durable_nats::protocol::Promise;

use durable_nats::archive::{
    ArchiveRef, ArchiveState, Blocker, ARCHIVE_CREATE_KIND, ARCHIVE_GET_KIND,
};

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
    reason: String,
    settled_at: Option<i64>,
}

#[derive(Debug, Serialize)]
struct RetentionReport {
    older_than_ms: i64,
    generated_at: i64,
    items: Vec<RetentionItem>,
}

fn retention_class(promise: &Promise, now: i64, age_ms: i64) -> (&'static str, String) {
    let age_ok = promise
        .settled_at
        .is_some_and(|settled| now.saturating_sub(settled) >= age_ms);
    let (class, reason) = if promise.is_pending() {
        ("retain", "pending record may still be needed by a live run")
    } else if promise.settled_at.is_none() {
        ("unknown", "terminal record has no settlement timestamp")
    } else if !age_ok {
        (
            "retain",
            "settled record is newer than the requested window",
        )
    } else if durable_nats::archive::journal_owner(&promise.id, &promise.tags).is_some() {
        (
            "unknown",
            "child reachability requires an origin-scoped journal check",
        )
    } else {
        (
            "eligible",
            "settled root is older than the requested window",
        )
    };
    (class, reason.to_owned())
}

#[derive(Deserialize)]
struct ArchivePlan {
    archive: Option<ArchiveRef>,
    #[serde(default, rename = "alreadyArchived")]
    already_archived: bool,
    #[serde(default)]
    blockers: Vec<Blocker>,
}

fn classify_archive_response(status: i32, body: &str) -> (&'static str, String) {
    if status == 410 {
        return ("deleted", "archived journal was deleted".to_owned());
    }
    // A dry-run refusal carries the blocker list needed by retention-report.
    // Other non-success responses are transport or protocol failures.
    if !(200..300).contains(&status) && status != 409 {
        return (
            "unknown",
            format!("the engine did not plan an archive: status {status}"),
        );
    }
    let Ok(plan) = serde_json::from_str::<ArchivePlan>(body) else {
        return (
            "unknown",
            format!("the engine did not plan an archive: status {status}"),
        );
    };
    if let Some(archive) = plan.archive.filter(|_| plan.already_archived) {
        return match archive.state {
            ArchiveState::Stored => ("archived", "journal is archived".to_owned()),
            ArchiveState::Deleted => ("deleted", "archived journal was deleted".to_owned()),
        };
    }
    match plan.blockers.first() {
        None => (
            "eligible",
            "settled journal can be archived with promises archive".to_owned(),
        ),
        Some(blocker) => ("retain", super::retention::describe(blocker)),
    }
}

/// Asks the engine whether a settled root's journal can be archived. Only the
/// engine sees the references and child records that decide it.
async fn archive_class(
    source: &NatsSource,
    id: &str,
    older_than_ms: i64,
) -> anyhow::Result<(&'static str, String)> {
    let env = source
        .request(
            ARCHIVE_CREATE_KIND,
            &serde_json::json!({ "id": id, "olderThanMs": older_than_ms, "dryRun": true }),
        )
        .await?;
    Ok(classify_archive_response(env.head.status, env.data.get()))
}

pub(super) struct NatsSource {
    nc: async_nats::Client,
    origin: String,
    /// Searches this run's archive instead of the live origin.
    archived_run: Option<String>,
}

impl NatsSource {
    pub(super) async fn connect(flags: &ClientFlags) -> anyhow::Result<Self> {
        let nc = async_nats::connect(&flags.nats_url)
            .await
            .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
        Ok(NatsSource {
            nc,
            origin: flags.origin.clone(),
            archived_run: None,
        })
    }

    /// The archived run that holds `id`, or `None` when its journal is live or
    /// the engine predates archives.
    async fn archived_run_of(&self, id: &str) -> anyhow::Result<Option<String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Data {
            archive: Option<ArchiveRef>,
            run_id: String,
        }
        let env = self
            .request(ARCHIVE_GET_KIND, &serde_json::json!({ "id": id }))
            .await?;
        match env.head.status {
            400 | 404 => Ok(None),
            410 => anyhow::bail!("the archived journal of {id} was deleted"),
            status if status > 400 => {
                anyhow::bail!("{ARCHIVE_GET_KIND} {id}: server error: status {status}")
            }
            _ => {
                let data: Data = serde_json::from_str(env.data.get())?;
                match data.archive {
                    Some(archive) if archive.state == ArchiveState::Deleted => {
                        anyhow::bail!("the archived journal of {id} was deleted")
                    }
                    Some(_) => Ok(Some(data.run_id)),
                    None => Ok(None),
                }
            }
        }
    }

    pub(super) async fn request(
        &self,
        kind: &str,
        payload: &impl Serialize,
    ) -> anyhow::Result<Envelope> {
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
        let mut query = serde_json::to_value(query)?;
        if let Some(run) = &self.archived_run {
            query["archivedRun"] = serde_json::json!(run);
        }
        let env = self.request("promise.search", &query).await?;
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

trait JournalSource: PromiseSource {
    async fn select_archive(&mut self, id: &str) -> anyhow::Result<bool>;
}

impl JournalSource for NatsSource {
    async fn select_archive(&mut self, id: &str) -> anyhow::Result<bool> {
        self.archived_run = self.archived_run_of(id).await?;
        Ok(self.archived_run.is_some())
    }
}

async fn read_journal(
    source: &mut impl JournalSource,
    id: &str,
) -> anyhow::Result<Option<journal::Journal>> {
    let archived = source.select_archive(id).await?;
    let mut found = journal::walk(source, id).await?;
    // Numbered reads follow an archive automatically. Marker searches need
    // its owner, so discard the live walk if the run moved during the read.
    if !archived && source.select_archive(id).await? {
        found = journal::walk(source, id).await?;
    }
    Ok(found)
}

pub async fn run_journal(a: JournalArgs) -> anyhow::Result<()> {
    let mut source = NatsSource::connect(&a.client).await?;
    let Some(found) = read_journal(&mut source, &a.root_id).await? else {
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
            let (mut class, mut reason) = retention_class(&promise, now, age_ms);
            if class == "eligible" {
                (class, reason) = archive_class(&source, &promise.id, age_ms).await?;
            }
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
    use super::{classify_archive_response, read_journal, retention_class, JournalSource};
    use durable_nats::journal::{PromiseSource, SearchPage, SearchQuery};
    use durable_nats::protocol::Promise;
    use std::cell::Cell;
    use std::collections::HashMap;

    fn promise(state: &str, settled_at: Option<i64>, parent: bool) -> Promise {
        let mut tags = HashMap::new();
        if parent {
            tags.insert("workflow:parent".to_owned(), "root".to_owned());
        }
        Promise {
            id: if parent { "root/0" } else { "id" }.to_owned(),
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

    fn assert_class(actual: (&str, String), expected: (&str, &str)) {
        assert_eq!((actual.0, actual.1.as_str()), expected);
    }

    #[test]
    fn retention_report_is_conservative() {
        assert_class(
            retention_class(&promise("pending", None, false), 10_000, 1),
            ("retain", "pending record may still be needed by a live run"),
        );
        assert_class(
            retention_class(&promise("resolved", None, false), 10_000, 1),
            ("unknown", "terminal record has no settlement timestamp"),
        );
        assert_class(
            retention_class(&promise("resolved", Some(9_999), false), 10_000, 10),
            (
                "retain",
                "settled record is newer than the requested window",
            ),
        );
        assert_class(
            retention_class(&promise("resolved", Some(1), true), 10_000, 10),
            (
                "unknown",
                "child reachability requires an origin-scoped journal check",
            ),
        );
        assert_class(
            retention_class(&promise("resolved", Some(1), false), 10_000, 10),
            (
                "eligible",
                "settled root is older than the requested window",
            ),
        );
    }

    #[test]
    fn retention_report_checks_separately_named_runs_with_parents() {
        let mut run = promise("resolved", Some(1), true);
        run.id = "invoice-7".to_owned();
        assert_eq!(retention_class(&run, 10_000, 10).0, "eligible");
        run.tags.remove("workflow:parent");
        run.tags
            .insert("workflow:branch".to_owned(), "root".to_owned());
        run.id = "root.d1".to_owned();
        assert_eq!(retention_class(&run, 10_000, 10).0, "unknown");
    }

    #[tokio::test]
    async fn journal_restarts_if_markers_move_to_an_archive_during_the_walk() {
        #[derive(Default)]
        struct MovingRun {
            reads: Cell<usize>,
            archived: bool,
        }

        impl JournalSource for MovingRun {
            async fn select_archive(&mut self, _: &str) -> anyhow::Result<bool> {
                self.archived = self.reads.get() > 0;
                Ok(self.archived)
            }
        }

        impl PromiseSource for MovingRun {
            async fn get(&self, id: &str) -> anyhow::Result<Option<Promise>> {
                if id != "id" {
                    return Ok(None);
                }
                self.reads.set(self.reads.get() + 1);
                Ok(Some(promise("resolved", Some(1), false)))
            }

            async fn search(&self, query: &SearchQuery) -> anyhow::Result<SearchPage> {
                let mut page = SearchPage::default();
                if self.archived && query.cursor.as_deref() == Some("id/version/") {
                    let mut marker = promise("resolved", Some(1), false);
                    marker.id = "id/version/release".to_owned();
                    page.promises.push(marker);
                }
                Ok(page)
            }
        }

        let mut source = MovingRun::default();
        let found = read_journal(&mut source, "id").await.unwrap().unwrap();
        assert_eq!(source.reads.get(), 2);
        assert_eq!(found.versions[0].change_id, "release");
    }

    #[test]
    fn retention_report_preserves_archive_blockers_from_dry_run_refusal() {
        let body = serde_json::json!({
            "code": "run_not_archivable",
            "message": "the run still has records that must be retained",
            "blockers": [{
                "reason": "live_reference",
                "id": "child/0",
                "by": "waiting-parent"
            }],
            "blockerCount": 1
        });

        assert_class(
            classify_archive_response(409, &body.to_string()),
            ("retain", "waiting-parent still refers to child/0"),
        );
    }

    #[test]
    fn retention_report_classifies_other_archive_errors_as_unknown() {
        assert_class(
            classify_archive_response(500, "server error"),
            ("unknown", "the engine did not plan an archive: status 500"),
        );
    }
}
