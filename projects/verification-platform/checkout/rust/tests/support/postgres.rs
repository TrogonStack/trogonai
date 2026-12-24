use checkout_verification::{Event, State};
use sqlx::{PgPool, Row, postgres::PgPoolOptions};
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_runtime::StreamEvent;

use super::Outcome;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const ORDER: &str = "order-1";

pub async fn project(history: &[StreamEvent], url: &str) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS checkout_projection_receipts (
             position BYTEA PRIMARY KEY CHECK(octet_length(position) = 8),
             event_id TEXT NOT NULL UNIQUE,
             kind TEXT NOT NULL,
             payload BYTEA NOT NULL
         )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS checkout_projection_payments (
             order_id TEXT PRIMARY KEY,
             state TEXT NOT NULL,
             checkpoint BYTEA NOT NULL REFERENCES checkout_projection_receipts(position)
         )",
    )
    .execute(&pool)
    .await?;
    sqlx::query("TRUNCATE checkout_projection_payments, checkout_projection_receipts CASCADE")
        .execute(&pool)
        .await?;

    for entry in history {
        assert_eq!(apply(&pool, entry, history).await?, Outcome::Applied);
    }
    assert_eq!(trace(&pool).await?, expected_trace());
    assert_eq!(apply(&pool, &history[0], history).await?, Outcome::AlreadyApplied);

    let mut conflicting = history[0].clone();
    conflicting.event.content.clear();
    assert!(apply(&pool, &conflicting, history).await.is_err());

    sqlx::query("TRUNCATE checkout_projection_payments, checkout_projection_receipts CASCADE")
        .execute(&pool)
        .await?;
    for entry in history {
        assert_eq!(apply(&pool, entry, history).await?, Outcome::Applied);
    }
    assert_eq!(trace(&pool).await?, expected_trace());
    pool.close().await;
    Ok(())
}

fn expected_trace() -> Vec<Event> {
    vec![
        Event::Requested,
        Event::TimedOut,
        Event::Authorized,
        Event::Captured,
    ]
}

async fn apply(pool: &PgPool, entry: &StreamEvent, retained: &[StreamEvent]) -> Result<Outcome> {
    let mut tx = pool.begin().await?;
    let position = entry.stream_position.as_u64().to_be_bytes().to_vec();
    let id = entry.event.id.to_string();
    if entry.stream_id != ORDER {
        return Err("wrong order".into());
    }
    let current = sqlx::query(
        "SELECT state, checkpoint FROM checkout_projection_payments
         WHERE order_id = $1 FOR UPDATE",
    )
    .bind(ORDER)
    .fetch_optional(&mut *tx)
    .await?;
    let checkpoint = match current {
        Some(row) => {
            let bytes: Vec<u8> = row.try_get("checkpoint")?;
            Some(u64::from_be_bytes(
                bytes.try_into().map_err(|_| "invalid checkpoint")?,
            ))
        }
        None => None,
    };
    if checkpoint.is_some_and(|last| entry.stream_position.as_u64() <= last) {
        let matches: bool = sqlx::query(
            "SELECT EXISTS(
                SELECT 1 FROM checkout_projection_receipts
                WHERE position = $1 AND event_id = $2 AND kind = $3 AND payload = $4
            ) AS matches",
        )
        .bind(&position)
        .bind(&id)
        .bind(entry.event.r#type.as_str())
        .bind(&entry.event.content)
        .fetch_one(&mut *tx)
        .await?
        .try_get("matches")?;
        if matches {
            tx.rollback().await?;
            return Ok(Outcome::AlreadyApplied);
        }
        return Err("conflicting redelivery".into());
    }
    let next = retained
        .iter()
        .find(|candidate| Some(candidate.stream_position.as_u64()) > checkpoint);
    if next.is_none_or(|candidate| {
        candidate.stream_position != entry.stream_position
            || candidate.event != entry.event
            || candidate.stream_id != ORDER
    }) {
        return Err("delivery differs from next retained envelope".into());
    }
    let event = entry
        .decode::<Event>()?
        .into_decoded()
        .ok_or("unknown event")?;
    let state = match checkpoint {
        None => State::default(),
        Some(_) => {
            let row = sqlx::query(
                "SELECT state FROM checkout_projection_payments WHERE order_id = $1",
            )
            .bind(ORDER)
            .fetch_one(&mut *tx)
            .await?;
            serde_json::from_str(row.try_get::<String, _>("state")?.as_str())?
        }
    }
    .evolve(&event)?;
    sqlx::query(
        "INSERT INTO checkout_projection_receipts(position, event_id, kind, payload)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(&position)
    .bind(&id)
    .bind(entry.event.r#type.as_str())
    .bind(&entry.event.content)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO checkout_projection_payments(order_id, state, checkpoint)
         VALUES ($1, $2, $3)
         ON CONFLICT(order_id) DO UPDATE SET state = EXCLUDED.state, checkpoint = EXCLUDED.checkpoint",
    )
    .bind(ORDER)
    .bind(serde_json::to_string(&state)?)
    .bind(&position)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Outcome::Applied)
}

async fn trace(pool: &PgPool) -> Result<Vec<Event>> {
    let rows = sqlx::query(
        "SELECT kind, payload FROM checkout_projection_receipts ORDER BY position",
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            let kind: String = row.try_get("kind")?;
            let payload: Vec<u8> = row.try_get("payload")?;
            Ok(Event::decode(EventData::new(&kind, &payload))?
                .into_decoded()
                .ok_or("unknown event")?)
        })
        .collect()
}
