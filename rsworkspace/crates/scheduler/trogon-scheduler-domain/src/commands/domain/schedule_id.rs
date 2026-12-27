use trogon_object_id::{ObjectId, ParseError};
use uuid::Uuid;

/// A schedule's object id, written `sch_<uuid>`.
///
/// Prefixes are scoped to a bounded context. Board schedules are also `sch_`, but
/// followed by a ULID, so neither context accepts the other's ids.
///
/// Callers must name a schedule in that form. Only [`ScheduleId::from_recorded`]
/// also reads a bare UUID, because stored data still holds it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, ObjectId)]
#[object_id(prefix = "sch")]
#[repr(transparent)]
pub struct ScheduleId(Uuid);

#[derive(Debug, thiserror::Error)]
#[error("schedule id '{raw}' is invalid: must be 'sch_<uuid>'")]
pub struct ScheduleIdError {
    raw: String,
    #[source]
    source: ParseError,
}

impl ScheduleId {
    pub fn parse(raw: &str) -> Result<Self, ScheduleIdError> {
        raw.parse().map_err(|source| ScheduleIdError {
            raw: raw.to_string(),
            source,
        })
    }

    /// Reads an id the scheduler stored itself: a [`storage_key`](Self::storage_key),
    /// or an event, checkpoint or timer written before ids carried their resource type.
    ///
    /// Never use this for an id that a caller sent.
    pub fn from_recorded(raw: &str) -> Result<Self, ScheduleIdError> {
        match Uuid::parse_str(raw) {
            Ok(uuid) => Ok(Self(uuid)),
            Err(_) => Self::parse(raw),
        }
    }

    pub fn as_uuid(&self) -> &Uuid {
        &self.0
    }

    /// The UUID as 32 lowercase hex digits, which names the schedule in NATS
    /// subjects, KV and Postgres keys, and everything else stored under its id.
    ///
    /// Changing this form orphans every stored schedule.
    pub fn storage_key(&self) -> String {
        self.0.as_simple().to_string()
    }
}

#[cfg(test)]
mod tests;
