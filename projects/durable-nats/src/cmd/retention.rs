//! `promises archive` and `promises delete-archive`.

use clap::Args as ClapArgs;
use durable_nats::archive::{
    ArchiveRef, ArchiveState, Blocker, BlockerReason, ARCHIVE_CREATE_KIND, ARCHIVE_DELETE_KIND,
};
use serde::Deserialize;

use super::client::{ClientFlags, Envelope};
use super::journal::NatsSource;

#[derive(ClapArgs, Debug)]
#[command(about = "Move a finished run's journal out of the live origin")]
pub struct ArchiveArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Root promise ID
    pub root_id: String,

    /// Every record of the run must have settled at least this long ago.
    #[arg(long, default_value = "30d")]
    pub older_than: String,

    /// Explain what would be archived or what blocks it, without archiving or
    /// deleting records. Normal engine processing may still settle overdue work.
    #[arg(long)]
    pub dry_run: bool,

    /// Emit JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(ClapArgs, Debug)]
#[command(about = "Permanently delete an archived run's journal")]
pub struct DeleteArchiveArgs {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Root promise ID
    pub root_id: String,

    /// The run must have been archived at least this long ago.
    #[arg(long, default_value = "30d")]
    pub older_than: String,

    /// Emit JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Deserialize)]
struct Receipt {
    archive: ArchiveRef,
    #[serde(default, rename = "alreadyArchived")]
    already_archived: bool,
}

pub(super) fn describe(blocker: &Blocker) -> String {
    let id = &blocker.id;
    let by = blocker.by.as_deref();
    match blocker.reason {
        BlockerReason::NotARoot => format!(
            "{id} belongs to the journal of {}",
            by.unwrap_or("another run")
        ),
        BlockerReason::Pending => format!("{id} has not settled"),
        BlockerReason::TooRecent => format!("{id} is newer than the requested window"),
        BlockerReason::SettlementTimeUnknown => format!("{id} has no settlement time"),
        BlockerReason::UnattributedChild => {
            format!("{id} reads as a journal child but does not name its run")
        }
        BlockerReason::LiveReference => match by {
            Some(by) => format!("{by} still refers to {id}"),
            None => format!("a listener still refers to {id}"),
        },
        BlockerReason::UnresolvedEffect => {
            format!("{id} has an unreconciled external effect after cancellation")
        }
        BlockerReason::OpenCompensation => format!("{id} has unfinished compensation"),
        BlockerReason::NoHistory => format!("{id} has no journal to archive"),
    }
}

fn older_than_ms(value: &str) -> anyhow::Result<i64> {
    let age = humantime::parse_duration(value).map_err(|e| anyhow::anyhow!("--older-than: {e}"))?;
    i64::try_from(age.as_millis()).map_err(|_| anyhow::anyhow!("--older-than is too large"))
}

fn receipt(kind: &str, id: &str, env: &Envelope) -> anyhow::Result<Receipt> {
    #[derive(Deserialize)]
    struct Refusal {
        #[serde(default)]
        message: String,
        #[serde(default)]
        blockers: Vec<Blocker>,
        #[serde(default, rename = "blockerCount")]
        blocker_count: usize,
    }

    match env.head.status {
        404 => anyhow::bail!("promise {id} not found"),
        400 => anyhow::bail!(
            "{kind} {id}: refused as a bad request; the engine must support run.archive.v1"
        ),
        status if status > 400 => {
            let Ok(refusal) = serde_json::from_str::<Refusal>(env.data.get()) else {
                anyhow::bail!("{kind} {id}: server error: status {status}");
            };
            let mut text = format!("{kind} {id}: {}", refusal.message);
            for blocker in &refusal.blockers {
                text.push_str("\n  ");
                text.push_str(&describe(blocker));
            }
            let hidden = refusal.blocker_count.saturating_sub(refusal.blockers.len());
            if hidden > 0 {
                text.push_str(&format!("\n  and {hidden} more"));
            }
            anyhow::bail!(text)
        }
        _ => Ok(serde_json::from_str(env.data.get())?),
    }
}

fn print_json(env: &Envelope) -> anyhow::Result<()> {
    let data: serde_json::Value = serde_json::from_str(env.data.get())?;
    println!("{}", serde_json::to_string_pretty(&data)?);
    Ok(())
}

pub async fn run_archive(a: ArchiveArgs) -> anyhow::Result<()> {
    let older_than_ms = older_than_ms(&a.older_than)?;
    let source = NatsSource::connect(&a.client).await?;
    let env = source
        .request(
            ARCHIVE_CREATE_KIND,
            &serde_json::json!({
                "id": a.root_id,
                "olderThanMs": older_than_ms,
                "dryRun": a.dry_run,
            }),
        )
        .await?;
    let Receipt {
        archive,
        already_archived,
    } = receipt(ARCHIVE_CREATE_KIND, &a.root_id, &env)?;
    if a.json {
        return print_json(&env);
    }
    let outcome = match (archive.state, a.dry_run, already_archived) {
        (ArchiveState::Deleted, _, _) => "journal already deleted",
        (ArchiveState::Stored, true, true) => "already archived",
        (ArchiveState::Stored, true, false) => "can be archived",
        (ArchiveState::Stored, false, _) => "archived",
    };
    println!(
        "{}\t{outcome}\t{} promises\t{} tasks\t{} bytes",
        a.root_id, archive.promises, archive.tasks, archive.bytes
    );
    Ok(())
}

pub async fn run_delete_archive(a: DeleteArchiveArgs) -> anyhow::Result<()> {
    let older_than_ms = older_than_ms(&a.older_than)?;
    let source = NatsSource::connect(&a.client).await?;
    let env = source
        .request(
            ARCHIVE_DELETE_KIND,
            &serde_json::json!({ "id": a.root_id, "olderThanMs": older_than_ms }),
        )
        .await?;
    let Receipt { archive, .. } = receipt(ARCHIVE_DELETE_KIND, &a.root_id, &env)?;
    if a.json {
        return print_json(&env);
    }
    println!(
        "{}\tarchived journal deleted\t{} bytes",
        a.root_id, archive.bytes
    );
    Ok(())
}
