use trogon_object_id::{ObjectId, ParseError};
use uuid::Uuid;

/// A schedule's object id, written `sch_<uuid>`.
///
/// Prefixes are scoped to a bounded context. Board schedules are also `sch_`, but
/// followed by a ULID, so neither context accepts the other's ids.
///
/// `FromStr` accepts only that form. [`ScheduleId::parse`] also accepts a bare
/// UUID, the form recorded before schedule ids carried their resource type.
#[derive(Debug, Clone, PartialEq, Eq, Hash, ObjectId)]
#[object_id(prefix = "sch")]
#[repr(transparent)]
pub struct ScheduleId(Uuid);

#[derive(Debug, thiserror::Error)]
#[error("schedule id '{raw}' is invalid: must be 'sch_<uuid>' or a UUID")]
pub struct ScheduleIdError {
    raw: String,
    #[source]
    source: ParseError,
}

impl ScheduleId {
    pub fn parse(raw: &str) -> Result<Self, ScheduleIdError> {
        if let Ok(uuid) = Uuid::parse_str(raw) {
            return Ok(Self(uuid));
        }
        raw.parse().map_err(|source| ScheduleIdError {
            raw: raw.to_string(),
            source,
        })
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
