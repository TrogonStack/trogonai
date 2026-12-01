//! A Wasm producer hands artifact IDs to a restartable delivery process.
mod receiver;
mod stalled_reply;
mod store;
mod summarize;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use clap::{Parser, Subcommand};
use rusqlite::{Connection, OpenFlags};
use uuid::Uuid;

use store::Audience;

#[derive(Parser)]
#[command(args_conflicts_with_subcommands = true)]
struct Args {
    /// Compiled wasm32-wasip2 report guest.
    #[arg(required = true)]
    guest: Option<PathBuf>,
    /// Keep the experiment in a new SQLite file for inspection.
    #[arg(long)]
    database: Option<PathBuf>,
    #[command(subcommand)]
    worker: Option<Worker>,
}

#[derive(Subcommand)]
enum Worker {
    /// Produce a public Wasm artifact and print only its ID for handoff.
    Produce { guest: PathBuf, database: PathBuf },
    /// Pull artifact IDs from the experiment JetStream consumer and deliver over HTTP.
    Receive(receiver::Options),
    /// Accept an ID-only handoff, commit it, and shut down.
    Enqueue {
        database: PathBuf,
        #[arg(required = true)]
        ids: Vec<Uuid>,
    },
    /// Resume queued deliveries using the host's local store.
    Deliver { database: PathBuf },
    /// Publish one reply after a stalled runtime, for the policy-store cutoff experiment.
    StalledReply(stalled_reply::Options),
}

#[derive(Debug, thiserror::Error)]
#[error("delivery worker exited with {0}")]
struct WorkerExitError(ExitStatus);

fn worker(mode: &str, database: &Path, ids: &[Uuid]) -> Result<(), Box<dyn Error>> {
    let status = Command::new(std::env::current_exe()?)
        .arg(mode)
        .arg(database)
        .args(ids.iter().map(Uuid::to_string))
        .status()?;
    if !status.success() {
        return Err(WorkerExitError(status).into());
    }
    Ok(())
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the example prints its delivery report")
)]
fn verify(db: &Connection, id: Uuid, writes: &[&str], denials: &[(&str, &str)]) -> rusqlite::Result<()> {
    let id = id.to_string();
    let actual_writes = db
        .prepare("SELECT destination, body FROM writes WHERE id = ?1 ORDER BY destination")?
        .query_map([&id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        actual_writes,
        writes
            .iter()
            .map(|dest| (dest.to_string(), "Total: 42\n".to_owned()))
            .collect::<Vec<_>>()
    );
    let actual_denials = db
        .prepare("SELECT destination, reason FROM denials WHERE id = ?1 ORDER BY destination")?
        .query_map([&id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        actual_denials,
        denials
            .iter()
            .map(|(dest, reason)| (dest.to_string(), reason.to_string()))
            .collect::<Vec<_>>()
    );
    println!("{id}  writes={actual_writes:?}  denials={actual_denials:?}");
    Ok(())
}

async fn experiment(guest: &Path, database: &Path) -> Result<(), Box<dyn Error>> {
    // Refuse to modify an existing database supplied by the operator.
    fs::File::create_new(database)?;
    let db = Connection::open(database)?;
    store::initialize(&db)?;
    let component = fs::read(guest)?;
    let private_id = summarize::record_report(&db, &component, "15\n27\n", Audience::Finance).await?;
    let public_id = summarize::record_report(&db, &component, "11\n31\n", Audience::Public).await?;
    let missing_id = summarize::record_report(&db, &component, "15\n27\n", Audience::Finance).await?;
    let ids = [private_id, public_id, missing_id];
    assert_eq!(
        db.query_row("SELECT count(DISTINCT digest) FROM artifacts", [], |r| r
            .get::<_, i64>(0))?,
        1
    );

    worker("enqueue", database, &ids)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM pending WHERE completed = 0", [], |r| r
            .get::<_, i64>(0))?,
        i64::try_from(ids.len())?
    );
    // Simulate loss of one audience after acceptance, before the delivery worker restarts.
    db.execute(
        "UPDATE artifacts SET audience = NULL WHERE id = ?1",
        [missing_id.to_string()],
    )?;
    worker("deliver", database, &[])?;
    verify(&db, private_id, &["ticket"], &[("page", "requires Finance audience")])?;
    verify(&db, public_id, &["page", "ticket"], &[])?;
    verify(
        &db,
        missing_id,
        &[],
        &[("page", "missing audience"), ("ticket", "missing audience")],
    )?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the harness reads the produced artifact ID from stdout")
)]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    match args.worker {
        Some(Worker::Produce { guest, database }) => {
            fs::File::create_new(&database)?;
            let db = Connection::open(database)?;
            store::initialize(&db)?;
            let id = summarize::record_report(&db, &fs::read(guest)?, "11\n31\n", Audience::Public).await?;
            println!("{id}");
        }
        Some(Worker::Receive(options)) => receiver::run(options)
            .await
            .map_err(|error| -> Box<dyn Error> { error })?,
        Some(Worker::Enqueue { database, ids }) => store::enqueue(
            &mut Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            &ids,
        )?,
        Some(Worker::StalledReply(options)) => stalled_reply::run(options).await?,
        Some(Worker::Deliver { database }) => store::deliver_pending(&mut Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?)?,
        None => {
            let dir = tempfile::tempdir()?;
            let database = args.database.unwrap_or_else(|| dir.path().join("handoff.sqlite"));
            experiment(&args.guest.ok_or("expected a guest component")?, &database).await?;
        }
    }
    Ok(())
}
