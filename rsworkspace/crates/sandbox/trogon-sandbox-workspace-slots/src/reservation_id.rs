use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use uuid::{Uuid, Version};

#[derive(Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReservationId(Uuid);

#[derive(Debug, thiserror::Error)]
#[error("reservation ID must be a random version 4 UUID")]
pub struct ReservationIdError;

impl ReservationId {
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

impl FromStr for ReservationId {
    type Err = ReservationIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse::<Uuid>().map_err(|_| ReservationIdError)?.try_into()
    }
}

impl TryFrom<Uuid> for ReservationId {
    type Error = ReservationIdError;

    fn try_from(value: Uuid) -> Result<Self, Self::Error> {
        if value.get_version() != Some(Version::Random) {
            return Err(ReservationIdError);
        }
        Ok(Self(value))
    }
}

impl TryFrom<String> for ReservationId {
    type Error = ReservationIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<ReservationId> for String {
    fn from(value: ReservationId) -> Self {
        value.0.to_string()
    }
}

impl fmt::Debug for ReservationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ReservationId([redacted])")
    }
}

impl fmt::Display for ReservationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
