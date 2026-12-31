//! The Postgres backend for the schedules read model (the `postgres` feature).
//!
//! An alternative to the default NATS KV backend. Rather than storing the
//! `projections.v1.ScheduleProjection` proto as an opaque blob, every scalar field
//! is normalized into a typed, indexable column of `schedules_projection` (keyed by
//! the raw schedule id — Postgres has no KV-key character restrictions). Only the
//! repeated parts stay non-scalar: `rrule_rdate`/`rrule_exdate` as timestamp arrays
//! and `message_headers` as JSONB. The schedule and delivery oneofs are flattened
//! to a `*_kind` discriminator plus the variant's columns.
//!
//! The fold and the query side both operate on the proto, so this backend
//! decomposes the proto into columns on write and recomposes it from the row on
//! read. The catch-up checkpoint lives in the shared `jetstream_projection_checkpoint`
//! table, keyed by [`SCHEDULES_CHECKPOINT_ID`].

use std::collections::HashSet;
use std::time::Duration as StdDuration;

use buffa::{MessageField, ProtoBox};
use buffa_types::google::protobuf::{Duration, Timestamp};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::postgres::{PgPoolOptions, PgRow};
use sqlx::{PgPool, Row};

use super::event_stream_identity::EventStreamIdentity;
use super::malformed_projection_error::MalformedProjectionError;
use super::postgres_tls::PostgresTls;
use super::postgres_url::PostgresUrl;
use super::projection_position::ProjectionPosition;
use crate::constants::{
    POSTGRES_RECONCILE_TIMEOUT, POSTGRES_STATEMENT_TIMEOUT, SCHEDULES_CHECKPOINT_ID, SELECT_ALL_PROJECTIONS,
    SELECT_PROJECTION_BY_ID,
};
use crate::queries::ScheduleId;
use crate::{error::SchedulerError, projections_v1};

use projections_v1::__buffa::oneof::delivery::Kind as DeliveryKind;
use projections_v1::__buffa::oneof::delivery::nats_message::source::Kind as SourceKind;
use projections_v1::__buffa::oneof::schedule::Kind as ScheduleKind;
use projections_v1::__buffa::oneof::schedule_status::Kind as ScheduleStatusKind;

/// A schedules read model stored in a Postgres table.
#[derive(Clone)]
pub struct PostgresSchedulesProjection {
    pool: PgPool,
}

impl PostgresSchedulesProjection {
    /// Wraps a caller-provided connection pool and applies the embedded migrations.
    /// The caller owns the pool and its connection configuration; this only ensures
    /// the read-model schema exists.
    pub async fn new(pool: PgPool) -> Result<Self, SchedulerError> {
        Self::run_migrations(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn connect(url: &PostgresUrl, pool_options: PgPoolOptions) -> Result<Self, SchedulerError> {
        let options = url.connect_options();
        if url.tls() == PostgresTls::Disabled {
            let host = options.get_host();
            let port = options.get_port();
            tracing::warn!(
                host,
                port,
                "Postgres TLS is disabled explicitly with sslmode=disable; the server is not verified and traffic is not encrypted"
            );
        }
        let pool = pool_options.connect_with(options.clone()).await.map_err(|source| {
            SchedulerError::kv_source("failed to connect to the schedules Postgres database", source)
        })?;
        Self::new(pool).await
    }

    /// Applies the embedded schema migrations to `pool`.
    async fn run_migrations(pool: &PgPool) -> Result<(), SchedulerError> {
        sqlx::migrate!("./migrations/postgres")
            .run(pool)
            .await
            .map_err(|source| SchedulerError::kv_source("failed to run schedules Postgres migrations", source))
    }

    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }
}

#[cfg(test)]
mod tests;

fn malformed(context: &'static str) -> SchedulerError {
    malformed_owned(context.to_owned())
}

fn malformed_owned(context: String) -> SchedulerError {
    SchedulerError::kv_source(
        "stored schedule projection is malformed",
        MalformedProjectionError(context),
    )
}

/// Whether an upsert failed because of what the event carries, not because of
/// the database. A command may accept a value Postgres cannot store, such as a
/// NUL in a content type or a year outside its range, and retrying it would
/// fail forever.
pub(super) fn is_unstorable(error: &SchedulerError) -> bool {
    let SchedulerError::Kv { source, .. } = error else {
        return false;
    };
    if source.is::<MalformedProjectionError>() {
        return true;
    }
    match source.downcast_ref::<sqlx::Error>() {
        Some(sqlx::Error::Encode(_)) => true,
        // Data exception, integrity constraint violation, program limit exceeded.
        Some(sqlx::Error::Database(error)) => error
            .code()
            .is_some_and(|code| ["22", "23", "54"].iter().any(|class| code.starts_with(class))),
        _ => false,
    }
}

async fn within<T>(
    limit: StdDuration,
    context: &'static str,
    statement: impl Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, SchedulerError> {
    tokio::time::timeout(limit, statement)
        .await
        .map_err(|source| SchedulerError::kv_source(context, source))?
        .map_err(|source| SchedulerError::kv_source(context, source))
}

/// A discriminator-required column must be present: a NULL means the row is
/// corrupt, which must surface as an error so `list_projections` skips it rather than
/// returning a defaulted, wrong schedule.
fn require<T>(value: Option<T>, field: &'static str) -> Result<T, SchedulerError> {
    value.ok_or_else(|| malformed(field))
}

fn col<'r, T>(row: &'r PgRow, name: &'static str) -> Result<T, SchedulerError>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get::<T, _>(name)
        .map_err(|source| SchedulerError::kv_source("failed to read projected schedule column", source))
}

/// Rejects an out-of-range protobuf timestamp instead of coercing it to the epoch,
/// so malformed projection input cannot be persisted as a valid schedule time.
fn timestamp_to_datetime(ts: &Timestamp) -> Result<DateTime<Utc>, SchedulerError> {
    Utc.timestamp_opt(ts.seconds, ts.nanos as u32).single().ok_or_else(|| {
        malformed_owned(format!(
            "out-of-range timestamp (seconds={}, nanos={})",
            ts.seconds, ts.nanos
        ))
    })
}

fn optional_datetime<P: ProtoBox<Timestamp>>(
    ts: &MessageField<Timestamp, P>,
) -> Result<Option<DateTime<Utc>>, SchedulerError> {
    ts.as_option().map(timestamp_to_datetime).transpose()
}

fn datetimes(values: &[Timestamp]) -> Result<Vec<DateTime<Utc>>, SchedulerError> {
    values.iter().map(timestamp_to_datetime).collect()
}

fn datetime_to_timestamp(dt: &DateTime<Utc>) -> Timestamp {
    Timestamp {
        seconds: dt.timestamp(),
        nanos: dt.timestamp_subsec_nanos() as i32,
        ..Default::default()
    }
}

fn optional_timestamp<P: ProtoBox<Timestamp>>(dt: Option<DateTime<Utc>>) -> MessageField<Timestamp, P> {
    dt.map_or_else(MessageField::none, |dt| MessageField::some(datetime_to_timestamp(&dt)))
}

/// `nanos` is NULL in rows written before that column existed.
fn optional_duration<P: ProtoBox<Duration>>(seconds: Option<i64>, nanos: Option<i32>) -> MessageField<Duration, P> {
    seconds.map_or_else(MessageField::none, |seconds| {
        MessageField::some(Duration::from_secs_nanos(seconds, nanos.unwrap_or_default()))
    })
}

fn timezone_text<P: ProtoBox<trogonai_base_proto::google::r#type::TimeZone>>(
    tz: &MessageField<trogonai_base_proto::google::r#type::TimeZone, P>,
) -> Option<String> {
    tz.as_option().map(|tz| tz.id.clone()).filter(|id| !id.is_empty())
}

fn timezone_version(schedule: &ScheduleKind) -> Option<String> {
    let timezone = match schedule {
        ScheduleKind::Cron(inner) => inner.timezone.as_option(),
        ScheduleKind::Rrule(inner) => inner.timezone.as_option(),
        ScheduleKind::At(_) | ScheduleKind::Every(_) => None,
    };
    timezone
        .map(|tz| tz.version.clone())
        .filter(|version| !version.is_empty())
}

fn optional_timezone<P: ProtoBox<trogonai_base_proto::google::r#type::TimeZone>>(
    id: Option<String>,
    version: Option<String>,
) -> MessageField<trogonai_base_proto::google::r#type::TimeZone, P> {
    match id.filter(|id| !id.is_empty()) {
        Some(id) => MessageField::some(trogonai_base_proto::google::r#type::TimeZone {
            id,
            version: version.unwrap_or_default(),
        }),
        None => MessageField::none(),
    }
}

fn status_text(projection: &projections_v1::ScheduleProjection) -> &'static str {
    if matches!(
        projection.status.as_option().and_then(|status| status.kind.as_ref()),
        Some(ScheduleStatusKind::Paused(_))
    ) {
        "paused"
    } else {
        "scheduled"
    }
}

fn status_proto(status: &str) -> projections_v1::ScheduleStatus {
    let kind = if status == "paused" {
        projections_v1::schedule_status::Paused {}.into()
    } else {
        projections_v1::schedule_status::Scheduled {}.into()
    };
    projections_v1::ScheduleStatus { kind: Some(kind) }
}

fn source_subject(source: &projections_v1::delivery::nats_message::Source) -> Option<String> {
    source
        .kind
        .as_ref()
        .map(|SourceKind::LatestFromSubject(inner)| inner.subject.clone())
}

/// A message header as it sits in the `message_headers` JSONB column.
#[derive(serde::Serialize)]
struct HeaderWire<'a> {
    name: &'a str,
    value: &'a str,
}

fn headers_to_json(message: &projections_v1::Message) -> Result<serde_json::Value, SchedulerError> {
    let headers: Vec<HeaderWire<'_>> = message
        .headers
        .iter()
        .map(|header| HeaderWire {
            name: &header.name,
            value: &header.value,
        })
        .collect();
    serde_json::to_value(headers).map_err(|_| malformed("message headers could not be encoded as JSON"))
}

fn headers_from_json(value: &serde_json::Value) -> Result<Vec<projections_v1::Header>, SchedulerError> {
    let entries = value
        .as_array()
        .ok_or_else(|| malformed("message_headers is not a JSON array"))?;
    // A malformed entry means the row is corrupt; reject rather than silently
    // dropping it so the bad row surfaces as unreadable.
    entries
        .iter()
        .map(|entry| {
            let name = entry
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| malformed("message header entry missing a string name"))?;
            let value = entry
                .get("value")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| malformed("message header entry missing a string value"))?;
            Ok(projections_v1::Header {
                name: name.to_string(),
                value: value.to_string(),
            })
        })
        .collect()
}

fn projection_from_row(row: &PgRow) -> Result<projections_v1::ScheduleProjection, SchedulerError> {
    let timezone: Option<String> = col(row, "timezone")?;
    let timezone_version: Option<String> = col(row, "timezone_version")?;
    let schedule_kind: String = col(row, "schedule_kind")?;
    let schedule: ScheduleKind = match schedule_kind.as_str() {
        "at" => projections_v1::schedule::At {
            at: optional_timestamp(col(row, "at_at")?),
        }
        .into(),
        "every" => projections_v1::schedule::Every {
            every: optional_duration(col(row, "every_seconds")?, col(row, "every_nanos")?),
            starts_at: optional_timestamp(col(row, "every_starts_at")?),
        }
        .into(),
        "cron" => projections_v1::schedule::Cron {
            expr: require(col(row, "cron_expr")?, "cron schedule missing cron_expr")?,
            timezone: optional_timezone(timezone, timezone_version),
        }
        .into(),
        "rrule" => {
            let rdate: Vec<DateTime<Utc>> = col(row, "rrule_rdate")?;
            let exdate: Vec<DateTime<Utc>> = col(row, "rrule_exdate")?;
            projections_v1::schedule::RRule {
                dtstart: optional_timestamp(col(row, "rrule_dtstart")?),
                rrule: require(col(row, "rrule")?, "rrule schedule missing rrule")?,
                timezone: optional_timezone(timezone, timezone_version),
                rdate: rdate.iter().map(datetime_to_timestamp).collect(),
                exdate: exdate.iter().map(datetime_to_timestamp).collect(),
            }
            .into()
        }
        other => return Err(malformed_owned(format!("unknown schedule_kind '{other}'"))),
    };

    let delivery_kind: String = col(row, "delivery_kind")?;
    let delivery: DeliveryKind = match delivery_kind.as_str() {
        "nats_message" => projections_v1::delivery::NatsMessage {
            subject: require(
                col(row, "delivery_subject")?,
                "nats_message delivery missing delivery_subject",
            )?,
            ttl: optional_duration(col(row, "delivery_ttl_seconds")?, col(row, "delivery_ttl_nanos")?),
            source: col::<Option<String>>(row, "delivery_source_subject")?.map_or_else(MessageField::none, |subject| {
                MessageField::some(projections_v1::delivery::nats_message::Source {
                    kind: Some(projections_v1::delivery::nats_message::LatestFromSubject { subject }.into()),
                })
            }),
        }
        .into(),
        other => return Err(malformed_owned(format!("unknown delivery_kind '{other}'"))),
    };

    let content_type: Option<String> = col(row, "message_content_type")?;
    let body: Option<Vec<u8>> = col(row, "message_body")?;
    let headers_json: serde_json::Value = col(row, "message_headers")?;
    // content_type and body are written together, so a row with only one is corrupt.
    let content = match (content_type, body) {
        (None, None) => MessageField::none(),
        (Some(content_type), Some(data)) => {
            MessageField::some(trogonai_base_proto::trogon::content::v1alpha1::Content { content_type, data })
        }
        _ => return Err(malformed("message has only one of content_type/body")),
    };

    let status: String = col(row, "status")?;
    Ok(projections_v1::ScheduleProjection {
        schedule_id: col(row, "schedule_id")?,
        status: MessageField::some(status_proto(&status)),
        completed: Some(col(row, "completed")?),
        next_occurrence_at: optional_timestamp(col(row, "next_occurrence_at")?),
        last_occurrence_at: optional_timestamp(col(row, "last_occurrence_at")?),
        schedule: MessageField::some(projections_v1::Schedule {
            kind: Some(schedule),
            catchup_window: match (col(row, "catchup_window_seconds")?, col(row, "catchup_window_nanos")?) {
                (None, None) => MessageField::none(),
                (Some(seconds), Some(nanos)) => MessageField::some(Duration::from_secs_nanos(seconds, nanos)),
                _ => return Err(malformed("incomplete catch-up window")),
            },
        }),
        delivery: MessageField::some(projections_v1::Delivery { kind: Some(delivery) }),
        message: MessageField::some(projections_v1::Message {
            content,
            headers: headers_from_json(&headers_json)?,
        }),
    })
}

impl PostgresSchedulesProjection {
    pub async fn get_projection(
        &self,
        schedule_id: &ScheduleId,
    ) -> Result<Option<projections_v1::ScheduleProjection>, SchedulerError> {
        let row = within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to read projected schedule",
            sqlx::query(SELECT_PROJECTION_BY_ID)
                .bind(schedule_id.storage_key())
                .fetch_optional(&self.pool),
        )
        .await?;
        match row {
            Some(row) => projection_from_row(&row).map(Some),
            None => Ok(None),
        }
    }

    pub async fn list_projections(&self) -> Result<Vec<projections_v1::ScheduleProjection>, SchedulerError> {
        self.list_projections_in(None).await
    }

    pub(crate) async fn list_projections_in(
        &self,
        owner: Option<crate::ScheduleOwner>,
    ) -> Result<Vec<projections_v1::ScheduleProjection>, SchedulerError> {
        let rows = within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to list projected schedules",
            sqlx::query(SELECT_ALL_PROJECTIONS)
                .bind(owner.map(crate::ScheduleOwner::key_prefix))
                .fetch_all(&self.pool),
        )
        .await?;
        let mut projections = Vec::with_capacity(rows.len());
        for row in &rows {
            // One corrupt row must not suppress every other schedule in the listing.
            match projection_from_row(row) {
                Ok(projection) => projections.push(projection),
                Err(source) => {
                    let key: String = row.try_get("schedule_id").unwrap_or_default();
                    tracing::warn!(%key, %source, "skipping unreadable projected schedule row during list");
                }
            }
        }
        Ok(projections)
    }

    pub async fn upsert_projection(
        &self,
        projection: &projections_v1::ScheduleProjection,
    ) -> Result<(), SchedulerError> {
        let definition = projection
            .schedule
            .as_option()
            .ok_or_else(|| malformed("missing schedule"))?;
        let catchup_window = definition.catchup_window.as_option();
        let schedule = definition
            .kind
            .as_ref()
            .ok_or_else(|| malformed("missing schedule kind"))?;
        let every_starts_at = match schedule {
            ScheduleKind::Every(inner) => optional_datetime(&inner.starts_at)?,
            _ => None,
        };
        let every_nanos: Option<i32> = match schedule {
            ScheduleKind::Every(inner) => inner.every.as_option().map(|every| every.nanos),
            _ => None,
        };
        let timezone_version = timezone_version(schedule);
        #[allow(clippy::type_complexity)]
        let (schedule_kind, at_at, every_seconds, cron_expr, rrule, rrule_dtstart, timezone, rrule_rdate, rrule_exdate): (
            &str,
            Option<DateTime<Utc>>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<DateTime<Utc>>,
            Option<String>,
            Vec<DateTime<Utc>>,
            Vec<DateTime<Utc>>,
        ) = match schedule {
            ScheduleKind::At(inner) => ("at", optional_datetime(&inner.at)?, None, None, None, None, None, vec![], vec![]),
            ScheduleKind::Every(inner) => ("every", None, inner.every.as_option().map(|d| d.seconds), None, None, None, None, vec![], vec![]),
            ScheduleKind::Cron(inner) => (
                "cron",
                None,
                None,
                Some(inner.expr.clone()),
                None,
                None,
                timezone_text(&inner.timezone),
                vec![],
                vec![],
            ),
            ScheduleKind::Rrule(inner) => (
                "rrule",
                None,
                None,
                None,
                Some(inner.rrule.clone()),
                optional_datetime(&inner.dtstart)?,
                timezone_text(&inner.timezone),
                datetimes(&inner.rdate)?,
                datetimes(&inner.exdate)?,
            ),
        };

        let delivery = projection
            .delivery
            .as_option()
            .and_then(|delivery| delivery.kind.as_ref())
            .ok_or_else(|| malformed("missing delivery"))?;
        let (delivery_kind, delivery_subject, delivery_ttl_seconds, delivery_source_subject): (
            &str,
            Option<String>,
            Option<i64>,
            Option<String>,
        ) = match delivery {
            DeliveryKind::NatsMessage(inner) => (
                "nats_message",
                Some(inner.subject.clone()),
                inner.ttl.as_option().map(|ttl| ttl.seconds),
                inner.source.as_option().and_then(source_subject),
            ),
        };

        let DeliveryKind::NatsMessage(nats_message) = delivery;
        let delivery_ttl_nanos = nats_message.ttl.as_option().map(|ttl| ttl.nanos);

        // Require message like schedule and delivery: the fold always sets all
        // three, so an absent one is malformed and must not silently round-trip as
        // an empty message (which would diverge from the NATS KV backend).
        let message = projection
            .message
            .as_option()
            .ok_or_else(|| malformed("missing message"))?;
        let (message_content_type, message_body): (Option<String>, Option<Vec<u8>>) = match message.content.as_option()
        {
            // Store raw bytes so non-UTF-8 payloads round-trip losslessly.
            Some(content) => (Some(content.content_type.clone()), Some(content.data.clone())),
            None => (None, None),
        };
        let message_headers = headers_to_json(message)?;

        let statement = sqlx::query(
            "INSERT INTO schedules_projection ( \
                 schedule_id, status, completed, next_occurrence_at, last_occurrence_at, \
                 schedule_kind, at_at, every_seconds, cron_expr, rrule, rrule_dtstart, timezone, rrule_rdate, rrule_exdate, \
                 delivery_kind, delivery_subject, delivery_ttl_seconds, delivery_source_subject, \
                 message_content_type, message_body, message_headers, catchup_window_seconds, catchup_window_nanos, every_starts_at, \
                 every_nanos, delivery_ttl_nanos, timezone_version \
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27) \
             ON CONFLICT (schedule_id) DO UPDATE SET \
                 status = EXCLUDED.status, \
                 completed = EXCLUDED.completed, \
                 next_occurrence_at = EXCLUDED.next_occurrence_at, \
                 last_occurrence_at = EXCLUDED.last_occurrence_at, \
                 schedule_kind = EXCLUDED.schedule_kind, \
                 at_at = EXCLUDED.at_at, \
                 every_seconds = EXCLUDED.every_seconds, \
                 cron_expr = EXCLUDED.cron_expr, \
                 rrule = EXCLUDED.rrule, \
                 rrule_dtstart = EXCLUDED.rrule_dtstart, \
                 timezone = EXCLUDED.timezone, \
                 rrule_rdate = EXCLUDED.rrule_rdate, \
                 rrule_exdate = EXCLUDED.rrule_exdate, \
                 delivery_kind = EXCLUDED.delivery_kind, \
                 delivery_subject = EXCLUDED.delivery_subject, \
                 delivery_ttl_seconds = EXCLUDED.delivery_ttl_seconds, \
                 delivery_source_subject = EXCLUDED.delivery_source_subject, \
                 message_content_type = EXCLUDED.message_content_type, \
                 message_body = EXCLUDED.message_body, \
                 message_headers = EXCLUDED.message_headers, \
                 catchup_window_seconds = EXCLUDED.catchup_window_seconds, \
                 catchup_window_nanos = EXCLUDED.catchup_window_nanos, \
                 every_starts_at = EXCLUDED.every_starts_at, \
                 every_nanos = EXCLUDED.every_nanos, \
                 delivery_ttl_nanos = EXCLUDED.delivery_ttl_nanos, \
                 timezone_version = EXCLUDED.timezone_version, \
                 updated_at = now()",
        )
        .bind(&projection.schedule_id)
        .bind(status_text(projection))
        .bind(projection.completed.unwrap_or(false))
        .bind(optional_datetime(&projection.next_occurrence_at)?)
        .bind(optional_datetime(&projection.last_occurrence_at)?)
        .bind(schedule_kind)
        .bind(at_at)
        .bind(every_seconds)
        .bind(cron_expr)
        .bind(rrule)
        .bind(rrule_dtstart)
        .bind(timezone)
        .bind(rrule_rdate)
        .bind(rrule_exdate)
        .bind(delivery_kind)
        .bind(delivery_subject)
        .bind(delivery_ttl_seconds)
        .bind(delivery_source_subject)
        .bind(message_content_type)
        .bind(message_body)
        .bind(message_headers)
        .bind(catchup_window.map(|window| window.seconds))
        .bind(catchup_window.map(|window| window.nanos))
        .bind(every_starts_at)
        .bind(every_nanos)
        .bind(delivery_ttl_nanos)
        .bind(timezone_version)
        .execute(&self.pool);
        within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to store projected job state",
            statement,
        )
        .await
        .map(|_| ())
    }

    pub async fn delete_projection(&self, schedule_id: &ScheduleId) -> Result<(), SchedulerError> {
        within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to delete projected job state",
            sqlx::query("DELETE FROM schedules_projection WHERE schedule_id = $1")
                .bind(schedule_id.storage_key())
                .execute(&self.pool),
        )
        .await
        .map(|_| ())
    }

    pub async fn reconcile(&self, live_ids: &HashSet<ScheduleId>) -> Result<(), SchedulerError> {
        // `schedule_id <> ALL($1)` deletes every row absent from the folded state;
        // an empty array makes the predicate true for all rows, clearing the table.
        let ids: Vec<String> = live_ids.iter().map(ScheduleId::storage_key).collect();
        within(
            POSTGRES_RECONCILE_TIMEOUT,
            "failed to reconcile schedules read model",
            sqlx::query("DELETE FROM schedules_projection WHERE schedule_id <> ALL($1)")
                .bind(&ids)
                .execute(&self.pool),
        )
        .await
        .map(|_| ())
    }

    pub async fn read_checkpoint(&self) -> Result<u64, SchedulerError> {
        self.read_position().await.map(|position| position.sequence)
    }

    pub(super) async fn read_position(&self) -> Result<ProjectionPosition, SchedulerError> {
        let row: Option<(i64, Option<i64>)> = within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to read schedules read-model checkpoint",
            sqlx::query_as(
                "SELECT last_event_sequence, stream_created_at_nanos FROM jetstream_projection_checkpoint WHERE id = $1",
            )
            .bind(SCHEDULES_CHECKPOINT_ID)
            .fetch_optional(&self.pool),
        )
        .await?;
        Ok(
            row.map_or_else(ProjectionPosition::default, |(sequence, created)| ProjectionPosition {
                sequence: sequence.max(0) as u64,
                stream: created.map(EventStreamIdentity::from_nanos),
            }),
        )
    }

    /// Advances the checkpoint within the event stream it already counts.
    pub async fn write_checkpoint(&self, sequence: u64) -> Result<(), SchedulerError> {
        within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to write schedules read-model checkpoint",
            sqlx::query(
                "INSERT INTO jetstream_projection_checkpoint (id, last_event_sequence) \
                 VALUES ($1, $2) \
                 ON CONFLICT (id) DO UPDATE SET last_event_sequence = EXCLUDED.last_event_sequence",
            )
            .bind(SCHEDULES_CHECKPOINT_ID)
            .bind(sequence as i64)
            .execute(&self.pool),
        )
        .await
        .map(|_| ())
    }

    /// Records a finished rebuild and the event stream it folded.
    pub(super) async fn write_rebuilt_checkpoint(
        &self,
        stream: EventStreamIdentity,
        sequence: u64,
    ) -> Result<(), SchedulerError> {
        within(
            POSTGRES_STATEMENT_TIMEOUT,
            "failed to write schedules read-model checkpoint",
            sqlx::query(
                "INSERT INTO jetstream_projection_checkpoint (id, last_event_sequence, stream_created_at_nanos) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (id) DO UPDATE SET \
                     last_event_sequence = EXCLUDED.last_event_sequence, \
                     stream_created_at_nanos = EXCLUDED.stream_created_at_nanos",
            )
            .bind(SCHEDULES_CHECKPOINT_ID)
            .bind(sequence as i64)
            .bind(stream.as_nanos())
            .execute(&self.pool),
        )
        .await
        .map(|_| ())
    }
}
