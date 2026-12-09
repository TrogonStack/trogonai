#[cfg(test)]
mod tests;

use trogon_channel::ThreadRef;

/// A Slack message timestamp, such as `1700000000.000100`. It is also the
/// message's id within its channel: what a reply threads under and what an edit
/// names. Kept as its two numbers so it is `Copy` and always renders the way
/// Slack wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlackTs {
    seconds: u64,
    micros: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a Slack timestamp (seconds, a dot, six digits)")]
pub struct SlackTsError(String);

impl SlackTs {
    pub fn new(raw: &str) -> Result<Self, SlackTsError> {
        let invalid = || SlackTsError(raw.to_string());
        let (seconds, micros) = raw.split_once('.').ok_or_else(invalid)?;
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(seconds) || micros.len() != 6 || !digits(micros) {
            return Err(invalid());
        }
        Ok(Self {
            seconds: seconds.parse().map_err(|_| invalid())?,
            micros: micros.parse().map_err(|_| invalid())?,
        })
    }

    /// The thread this message is the root of, as a reference that can be part
    /// of a KV key: its microseconds since the epoch, which is the timestamp
    /// without the dot.
    pub fn thread_ref(self) -> ThreadRef {
        ThreadRef::from(
            self.seconds
                .saturating_mul(1_000_000)
                .saturating_add(u64::from(self.micros)),
        )
    }

    /// Whole seconds since the epoch, when the message was posted.
    pub fn seconds(self) -> u64 {
        self.seconds
    }
}

impl std::fmt::Display for SlackTs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{:06}", self.seconds, self.micros)
    }
}

impl serde::Serialize for SlackTs {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for SlackTs {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}
