use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::commands::domain::{ScheduleId as DomainScheduleId, ScheduleIdError as DomainScheduleIdError};

/// A schedule identifier for read-model queries.
///
/// This shares the command domain's identifier contract so any schedule that can
/// be created can also be queried by the same canonical identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScheduleId(DomainScheduleId);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ScheduleIdError(#[source] DomainScheduleIdError);

impl ScheduleId {
    pub fn parse(raw: &str) -> Result<Self, ScheduleIdError> {
        DomainScheduleId::parse(raw).map(Self::from).map_err(ScheduleIdError)
    }

    /// Reads the id of a stored view, which is its [`storage_key`](Self::storage_key).
    pub(crate) fn from_recorded(raw: &str) -> Result<Self, ScheduleIdError> {
        DomainScheduleId::from_recorded(raw)
            .map(Self::from)
            .map_err(ScheduleIdError)
    }

    /// The key read models store this schedule under.
    pub fn storage_key(&self) -> String {
        self.0.storage_key()
    }
}

impl From<DomainScheduleId> for ScheduleId {
    fn from(value: DomainScheduleId) -> Self {
        Self(value)
    }
}

impl FromStr for ScheduleId {
    type Err = ScheduleIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for ScheduleId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ScheduleId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for ScheduleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests;
