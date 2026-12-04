//! Idempotent provider-reply receipts, independent of history-turn publication.

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_types::ProviderUsage;

use crate::event_log::EventIdentifier;

/// One accepted provider reply and the counts it actually reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyUsage {
    /// Stable receipt identity reused when publication is retried.
    pub id: EventIdentifier,
    /// Nullable provider counts; an explicit zero remains reported.
    pub usage: ProviderUsage,
}

/// A receipt changed payload after its identity had already been published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("reply usage receipt conflicts with its published value")]
pub struct ConflictingReplyUsageError;

/// The former name of [`ConflictingReplyUsageError`].
pub type ConflictingReplyUsage = ConflictingReplyUsageError;

/// Receipts retained across compaction so replays cannot count one reply twice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyUsageState {
    receipts: Vec<ReplyUsage>,
}

impl ReplyUsageState {
    /// Adds a new receipt, or leaves an identical repeated receipt unchanged.
    ///
    /// # Errors
    /// Returns [`ConflictingReplyUsageError`] when an identity names different counts.
    pub fn record(&mut self, reply: ReplyUsage) -> Result<bool, ConflictingReplyUsageError> {
        if let Some(previous) = self.receipts.iter().find(|previous| previous.id == reply.id) {
            return if previous == &reply {
                Ok(false)
            } else {
                Err(ConflictingReplyUsageError)
            };
        }
        self.receipts.push(reply);
        Ok(true)
    }

    /// The known counts, saturated independently without inventing missing values.
    #[must_use]
    pub fn total(&self) -> ProviderUsage {
        let mut total = ProviderUsage::default();
        for reply in &self.receipts {
            total.observe(reply.usage);
        }
        total
    }

    /// Every retained reply receipt.
    #[must_use]
    pub fn receipts(&self) -> &[ReplyUsage] {
        &self.receipts
    }

    /// Whether no provider reply has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.receipts.is_empty()
    }

    pub(crate) fn retains(&self, previous: &Self) -> bool {
        if previous.is_empty() {
            return true;
        }
        if previous.receipts.len() > self.receipts.len() {
            return false;
        }
        let receipts: std::collections::BTreeMap<_, _> = self
            .receipts
            .iter()
            .map(|reply| (*reply.id.as_bytes(), &reply.usage))
            .collect();
        previous.receipts.iter().all(|reply| {
            receipts
                .get(reply.id.as_bytes())
                .is_some_and(|usage| **usage == reply.usage)
        })
    }

    pub(crate) fn json(&self) -> Value {
        Value::Array(self.receipts.iter().map(ReplyUsage::json).collect())
    }
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let mut result = Self::default();
        for value in value.as_array()? {
            result.record(ReplyUsage::parse(value)?).ok()?;
        }
        Some(result)
    }
}

#[derive(Serialize)]
struct ReplyUsageCounts {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

#[derive(Serialize)]
struct ReplyUsageJson {
    id: String,
    usage: ReplyUsageCounts,
}

impl ReplyUsage {
    pub(crate) fn json(&self) -> Value {
        // The receipt's format is these five counts and nothing else; a
        // charged amount is never written here.
        let usage = self.usage;
        serde_json::to_value(ReplyUsageJson {
            id: self.id.to_string(),
            usage: ReplyUsageCounts {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                reasoning_tokens: usage.reasoning_tokens,
            },
        })
        .expect("a reply usage receipt serializes as plain numbers")
    }
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.len() != 2 {
            return None;
        }
        let usage = object.get("usage")?.as_object()?;
        if usage.len() != 5
            || ![
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_write_tokens",
                "reasoning_tokens",
            ]
            .iter()
            .all(|key| usage.contains_key(*key))
        {
            return None;
        }
        Some(Self {
            id: EventIdentifier::parse(object.get("id")?.as_str()?)?,
            usage: serde_json::from_value(Value::Object(usage.clone())).ok()?,
        })
    }
}

impl serde::Serialize for ReplyUsage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(serializer)
    }
}
impl<'de> serde::Deserialize<'de> for ReplyUsage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid reply usage receipt"))
    }
}

#[cfg(test)]
#[path = "reply_usage_tests.rs"]
mod tests;
