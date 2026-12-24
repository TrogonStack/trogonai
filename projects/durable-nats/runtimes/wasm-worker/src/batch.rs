use durable_nats_sdk::durable::{ChildIdentity, ParamHeaders};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::recorded::{EpochMillis, UnitInterval, NOW_FUNCTION, RANDOM_FUNCTION};
use durable_nats_sdk::wire::DurablePromise;
use serde::{Deserialize, Serialize};

pub const JOURNAL_HEADER: &str = "workflow:journal";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", content = "v", rename_all = "lowercase")]
pub enum BatchEntry {
    Now(EpochMillis),
    Random(UnitInterval),
}

impl BatchEntry {
    pub fn identity(&self) -> ChildIdentity {
        ChildIdentity::Function(
            match self {
                Self::Now(_) => NOW_FUNCTION,
                Self::Random(_) => RANDOM_FUNCTION,
            }
            .to_owned(),
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Batch(Vec<BatchEntry>);

impl Batch {
    pub fn push(&mut self, entry: BatchEntry) {
        self.0.push(entry);
    }

    pub fn get(&self, index: usize) -> Option<&BatchEntry> {
        self.0.get(index)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn entries(&self) -> &[BatchEntry] {
        &self.0
    }

    pub fn headers(&self) -> Result<ParamHeaders> {
        if self.0.is_empty() {
            return Ok(ParamHeaders::new());
        }
        Ok(ParamHeaders::new().with(JOURNAL_HEADER, serde_json::to_string(self)?))
    }

    pub fn of_headers(headers: &ParamHeaders, owner: &str) -> Result<Self> {
        match headers.get(JOURNAL_HEADER) {
            None => Ok(Self::default()),
            Some(raw) => serde_json::from_str(raw).map_err(|e| {
                ClientError::Terminal(format!("batch on {owner} is not readable: {e}"))
            }),
        }
    }

    pub fn of_promise(promise: &DurablePromise) -> Result<Self> {
        Self::of_headers(&ParamHeaders::of(promise), &promise.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_random_value_reads_back_bit_for_bit() {
        let value = UnitInterval::new(0.9466433300271491).unwrap();
        let mut batch = Batch::default();
        batch.push(BatchEntry::Random(value));
        let read = Batch::of_headers(&batch.headers().unwrap(), "run").unwrap();
        assert_eq!(read, batch);
    }
}
