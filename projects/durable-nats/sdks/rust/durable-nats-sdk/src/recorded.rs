//! Recorded nondeterminism helpers: `ctx.now()`, `ctx.random()` and
//! `ctx.uuid()`.
//!
//! Each call is journaled as an ordinary child promise whose `workflow:fn`
//! identity is a reserved name, so replay returns the stored value and a
//! swapped call is reported as nondeterminism.

use serde::{Deserialize, Serialize};

/// Prefix reserved for functions the SDK journals on behalf of the user.
pub const RESERVED_PREFIX: &str = "durable-nats:";

/// Identity of a `ctx.now()` child.
pub const NOW_FUNCTION: &str = "durable-nats:now";

/// Identity of a `ctx.random()` child.
pub const RANDOM_FUNCTION: &str = "durable-nats:random";

/// Identity of a `ctx.uuid()` child.
pub const UUID_FUNCTION: &str = "durable-nats:uuid";

/// Identity of a child that only carries a batch of recorded values.
pub const FLUSH_FUNCTION: &str = "durable-nats:flush";

/// Wall-clock time as milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EpochMillis(i64);

impl EpochMillis {
    pub fn new(millis: i64) -> Self {
        Self(millis)
    }

    pub fn now() -> Self {
        Self(chrono::Utc::now().timestamp_millis())
    }

    pub fn as_i64(self) -> i64 {
        self.0
    }
}

impl From<EpochMillis> for i64 {
    fn from(value: EpochMillis) -> Self {
        value.0
    }
}

/// A float in `[0, 1)`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnitInterval(f64);

impl UnitInterval {
    pub fn new(value: f64) -> Option<Self> {
        (0.0..1.0).contains(&value).then_some(Self(value))
    }

    pub fn sample() -> Self {
        Self(rand::random::<f64>())
    }

    pub fn as_f64(self) -> f64 {
        self.0
    }
}

impl From<UnitInterval> for f64 {
    fn from(value: UnitInterval) -> Self {
        value.0
    }
}

/// A canonical lowercase RFC 4122 version 4 UUID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Uuid(String);

impl Uuid {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        is_canonical_v4(&value).then_some(Self(value))
    }

    pub fn sample() -> Self {
        use rand::RngCore;

        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(format_uuid(&bytes))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Uuid {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Display for Uuid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<Uuid> for String {
    fn from(value: Uuid) -> Self {
        value.0
    }
}

fn format_uuid(bytes: &[u8; 16]) -> String {
    use std::fmt::Write;

    let mut value = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            value.push('-');
        }
        write!(&mut value, "{byte:02x}").expect("writing to a string cannot fail");
    }
    value
}

fn is_canonical_v4(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            14 => *byte == b'4',
            19 => matches!(*byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
        })
}

pub(crate) fn is_reserved(name: &str) -> bool {
    name.starts_with(RESERVED_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_interval_rejects_out_of_range() {
        assert!(UnitInterval::new(0.0).is_some());
        assert!(UnitInterval::new(1.0).is_none());
        assert!(UnitInterval::new(-0.1).is_none());
        assert!(UnitInterval::new(f64::NAN).is_none());
    }

    #[test]
    fn sample_stays_in_range() {
        for _ in 0..1000 {
            let v = UnitInterval::sample().as_f64();
            assert!((0.0..1.0).contains(&v));
        }
    }

    #[test]
    fn values_encode_as_plain_json_numbers() {
        assert_eq!(serde_json::to_string(&EpochMillis::new(42)).unwrap(), "42");
        assert_eq!(
            serde_json::to_string(&UnitInterval::new(0.5).unwrap()).unwrap(),
            "0.5"
        );
        assert_eq!(
            serde_json::to_string(&Uuid::new("00112233-4455-4677-8899-aabbccddeeff").unwrap())
                .unwrap(),
            "\"00112233-4455-4677-8899-aabbccddeeff\""
        );
    }

    #[test]
    fn uuid_samples_are_canonical_version_4() {
        for _ in 0..1000 {
            let value = Uuid::sample();
            assert!(Uuid::new(value.as_str()).is_some(), "{value}");
        }
    }

    #[test]
    fn uuid_rejects_non_canonical_or_non_v4_values() {
        assert!(Uuid::new("00112233-4455-4677-8899-aabbccddeeff").is_some());
        assert!(Uuid::new("00112233-4455-1677-8899-aabbccddeeff").is_none());
        assert!(Uuid::new("00112233-4455-4677-c899-aabbccddeeff").is_none());
        assert!(Uuid::new("00112233-4455-4677-8899-AABBCCDDEEFF").is_none());
        assert!(Uuid::new("not-a-uuid").is_none());
    }

    #[test]
    fn reserved_prefix_is_detected() {
        assert!(is_reserved("durable-nats:custom"));
        assert!(!is_reserved("durable-nats"));
        assert!(!is_reserved("pay"));
    }
}
