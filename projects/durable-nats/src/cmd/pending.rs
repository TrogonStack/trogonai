//! An idle observation for a deployment with admission paused.
use anyhow::{ensure, Context};
use async_nats::jetstream::{kv::Store, stream::LastRawMessageErrorKind};
use durable_nats::constants::{KV_BUCKET, STREAM_NAME, SUBJECT_PREFIX};
use durable_nats::store::OriginState;
use serde::Serialize;

#[derive(clap::Args, Debug)]
#[command(about = "Count outstanding work across every origin and request partition as JSON")]
pub struct Args {
    #[arg(long, default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// Expected partition count from bootstrap
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..))]
    partitions: u32,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    origins: usize,
    pending_promises: usize,
    open_tasks: usize,
    schedules: usize,
    outbox_entries: usize,
    actor_calls: usize,
    object_turns: usize,
    pending_requests: u64,
    unacknowledged_requests: usize,
}

impl Counts {
    fn observe(&mut self, state: &OriginState) {
        self.origins += 1;
        self.pending_promises += state.promises.values().filter(|p| p.is_pending()).count();
        self.open_tasks += state
            .tasks
            .values()
            .filter(|t| t.state != "fulfilled")
            .count();
        self.schedules += state.schedules.len();
        self.outbox_entries += state.messages.len()
            + state.timeouts.len()
            + state
                .actor_messages
                .values()
                .filter(|m| !m.delivered)
                .count();
        self.actor_calls += state
            .actor_inboxes
            .values()
            .flat_map(|m| m.values())
            .map(|inbox| inbox.open_calls())
            .sum::<usize>();
        self.object_turns += state
            .object_turns
            .leases
            .values()
            .map(|leases| leases.len())
            .sum::<usize>()
            + state
                .object_turns
                .queues
                .values()
                .flat_map(|m| m.values())
                .map(Vec::len)
                .sum::<usize>();
    }

    fn empty(&self) -> bool {
        self.pending_promises == 0
            && self.open_tasks == 0
            && self.schedules == 0
            && self.outbox_entries == 0
            && self.actor_calls == 0
            && self.object_turns == 0
            && self.pending_requests == 0
            && self.unacknowledged_requests == 0
    }
}

// Clock probes, blob chunks and the sweep lease change even on a quiet server.
// Only origin heads (one token, or origin.<digest>) can commit application work.
async fn boundary(kv: &Store) -> anyhow::Result<[u64; 2]> {
    let mut result = [0; 2];
    for (slot, filter) in result.iter_mut().zip(["*", "origin.*"]) {
        let subject = format!("{}{filter}", kv.prefix);
        *slot = match kv.stream.get_last_raw_message_by_subject(&subject).await {
            Ok(m) => m.sequence,
            Err(e) if e.kind() == LastRawMessageErrorKind::NoMessageFound => 0,
            Err(e) => return Err(e.into()),
        };
    }
    Ok(result)
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let nc = async_nats::connect(args.nats_url).await?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc);
    let kv = js.get_key_value(KV_BUCKET).await?;
    let stream = js.get_stream(STREAM_NAME).await?;
    let before = stream.get_info().await?;
    let transform = before
        .config
        .subject_transform
        .context("missing partition routing")?;
    ensure!(
        transform.source == format!("{SUBJECT_PREFIX}.*")
            && transform.destination
                == format!("{SUBJECT_PREFIX}.{{{{partition({},1)}}}}", args.partitions),
        "partition count differs from workflow stream"
    );
    let kv_created_before = kv.stream.get_info().await?.created;
    let start = boundary(&kv).await?;
    let mut counts = Counts::default();
    durable_nats::inventory::scan(&kv, |state| counts.observe(state)).await?;
    for i in 0..args.partitions {
        let consumer = stream
            .consumer_info(format!("workflow-consumer-{i}"))
            .await?;
        ensure!(
            consumer.config.filter_subject == format!("{SUBJECT_PREFIX}.{i}"),
            "wrong filter on workflow consumer {i}"
        );
        counts.pending_requests += consumer.num_pending;
        counts.unacknowledged_requests += consumer.num_ack_pending;
    }
    let after = stream.get_info().await?;
    let closing_boundary = boundary(&kv).await?;
    let kv_created_after = kv.stream.get_info().await?.created;
    let stable = before.created == after.created
        && before.state.last_sequence == after.state.last_sequence
        && kv_created_before == kv_created_after
        && start == closing_boundary;
    println!(
        "{}",
        serde_json::json!({
            "idle": stable && counts.empty(), "stable": stable, "counts": counts
        })
    );
    Ok(())
}
