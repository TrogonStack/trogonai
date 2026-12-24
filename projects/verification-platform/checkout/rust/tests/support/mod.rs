use std::path::Path;

#[cfg(feature = "provider")]
mod signed;
#[cfg(feature = "provider")]
pub use signed::signed_attempt;
#[cfg(feature = "postgres")]
pub mod postgres;

use checkout_verification::{Event, State};
use rusqlite::{Connection, OptionalExtension, params};
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_runtime::StreamEvent;

use super::{ORDER, Result};

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    AlreadyApplied,
}

pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS receipts (
             position BLOB PRIMARY KEY NOT NULL CHECK(length(position) = 8),
             event_id TEXT NOT NULL UNIQUE,
             kind TEXT NOT NULL,
             payload BLOB NOT NULL
         );
         CREATE TABLE IF NOT EXISTS payments (
             order_id TEXT PRIMARY KEY,
             state TEXT NOT NULL,
             checkpoint BLOB NOT NULL REFERENCES receipts(position)
         );",
    )?;
    Ok(db)
}

pub fn view(db: &Connection) -> Result<(State, Option<u64>)> {
    let row = db
        .query_row(
            "SELECT state, checkpoint FROM payments WHERE order_id = ?",
            [ORDER],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, [u8; 8]>(1)?)),
        )
        .optional()?;
    match row {
        Some((state, position)) => Ok((
            serde_json::from_str(&state)?,
            Some(u64::from_be_bytes(position)),
        )),
        None => Ok((State::default(), None)),
    }
}

pub fn apply(
    db: &mut Connection,
    entry: &StreamEvent,
    retained: &[StreamEvent],
) -> Result<Outcome> {
    let tx = db.transaction()?;
    // SQLite integers are signed. Big-endian blobs preserve all JetStream positions in order.
    let position = entry.stream_position.as_u64().to_be_bytes();
    let id = entry.event.id.to_string();
    let (state, checkpoint) = view(&tx)?;
    if entry.stream_id != ORDER {
        return Err("wrong order".into());
    }
    if checkpoint.is_some_and(|last| entry.stream_position.as_u64() <= last) {
        let matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM receipts
             WHERE position = ? AND event_id = ? AND kind = ? AND payload = ?)",
            params![position, id, entry.event.r#type, entry.event.content],
            |row| row.get(0),
        )?;
        return if matches {
            Ok(Outcome::AlreadyApplied)
        } else {
            Err("conflicting redelivery".into())
        };
    }

    // A stream position orders events but need not be a gapless revision.
    let next = retained
        .iter()
        .find(|e| Some(e.stream_position.as_u64()) > checkpoint);
    if next.is_none_or(|e| {
        e.stream_position != entry.stream_position || e.event != entry.event || e.stream_id != ORDER
    }) {
        return Err("delivery differs from next retained envelope".into());
    }
    let event = entry
        .decode::<Event>()?
        .into_decoded()
        .ok_or("unknown event")?;
    let state = state.evolve(&event)?;
    tx.execute(
        "INSERT INTO receipts(position, event_id, kind, payload) VALUES (?, ?, ?, ?)",
        params![position, id, entry.event.r#type, entry.event.content],
    )?;
    tx.execute(
        "INSERT INTO payments(order_id, state, checkpoint) VALUES (?, ?, ?)
         ON CONFLICT(order_id) DO UPDATE SET state = excluded.state, checkpoint = excluded.checkpoint",
        params![ORDER, serde_json::to_string(&state)?, position],
    )?;
    tx.commit()?;
    Ok(Outcome::Applied)
}

pub fn trace(db: &Connection) -> Result<Vec<Event>> {
    let mut rows = db.prepare("SELECT kind, payload FROM receipts ORDER BY position")?;
    let mut entries = rows.query([])?;
    let mut events = Vec::new();
    while let Some(row) = entries.next()? {
        let event = Event::decode(EventData::new(
            row.get_ref(0)?.as_str()?,
            row.get_ref(1)?.as_blob()?,
        ))?;
        events.push(event.into_decoded().ok_or("unknown event")?);
    }
    Ok(events)
}
