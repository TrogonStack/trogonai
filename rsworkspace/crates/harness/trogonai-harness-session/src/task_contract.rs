//! The task contract a session is held to, kept beside its history.
//!
//! A contract's baseline is the only record of what its protected files held
//! when the contract started, and its claim count is a budget the model must
//! not be able to reset. Neither can be rebuilt from anything else, so both
//! travel in the session's own log under the same replay, replacement and
//! archive rules as the turns they govern.

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_types::ContentHash;
use trogonai_harness_types::contract::{Baseline, TaskContract};

/// One contract, the protected files as they were when it started, and how many
/// completion claims the session has spent against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskContractRecord {
    contract: TaskContract,
    baseline: Baseline,
    claims_used: u8,
}

#[derive(Serialize)]
struct BaselineFile<P: Serialize> {
    path: P,
    sha256: String,
}

#[derive(Serialize)]
struct TaskContractJson<'a> {
    contract: &'a Value,
    baseline: &'a [Value],
    claims_used: u8,
}

impl TaskContractRecord {
    /// A record of `contract`, measured against `baseline`, with `claims_used`
    /// claims spent.
    #[must_use]
    pub fn new(contract: TaskContract, baseline: Baseline, claims_used: u8) -> Self {
        Self {
            contract,
            baseline,
            claims_used,
        }
    }

    /// The contract.
    #[must_use]
    pub fn contract(&self) -> &TaskContract {
        &self.contract
    }

    /// The protected files as they were when the contract started.
    #[must_use]
    pub fn baseline(&self) -> &Baseline {
        &self.baseline
    }

    /// How many completion claims the session has spent.
    #[must_use]
    pub fn claims_used(&self) -> u8 {
        self.claims_used
    }

    /// Whether `self` is `previous` held at least as tightly: terms that only
    /// add checks or protection or lower the budget, every file already
    /// measured still measured the same, and at least as many claims spent.
    ///
    /// Claims only grow and terms only tighten: a later snapshot of one contract
    /// never gives the model back a claim it spent or a check it was held to.
    fn continues(&self, previous: &Self) -> bool {
        self.contract.tightens(&previous.contract)
            && self.baseline.extends(&previous.baseline)
            && self.claims_used >= previous.claims_used
    }

    pub(crate) fn json(&self) -> Value {
        let contract: Value = serde_json::from_str(&self.contract.to_json()).unwrap_or(Value::Null);
        let baseline: Vec<Value> = self
            .baseline
            .files()
            .map(|(path, hash)| {
                serde_json::to_value(BaselineFile {
                    path,
                    sha256: hash.to_string(),
                })
                .expect("a baseline file serializes as plain strings")
            })
            .collect();
        serde_json::to_value(TaskContractJson {
            contract: &contract,
            baseline: &baseline,
            claims_used: self.claims_used,
        })
        .expect("a task contract record serializes as plain fields")
    }

    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.len() != 3 {
            return None;
        }
        let contract = TaskContract::from_json(&object.get("contract")?.to_string()).ok()?;
        let mut files = Vec::new();
        let mut previous: Option<String> = None;
        for entry in object.get("baseline")?.as_array()? {
            let entry = entry.as_object()?;
            if entry.len() != 2 {
                return None;
            }
            let path = entry.get("path")?.as_str()?.to_owned();
            // Path order is how the record is written; anything else is a
            // record two readers could disagree about.
            if previous.as_ref().is_some_and(|previous| *previous >= path) {
                return None;
            }
            let hash = ContentHash::parse(entry.get("sha256")?.as_str()?)?;
            previous = Some(path.clone());
            files.push((path, hash));
        }
        let claims_used = u8::try_from(object.get("claims_used")?.as_u64()?).ok()?;
        Some(Self {
            contract,
            baseline: Baseline::new(files),
            claims_used,
        })
    }
}

/// A snapshot that would rewrite a contract the session is already held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("task contract snapshot conflicts with the contract already recorded")]
pub struct ConflictingTaskContractError;

/// The former name of [`ConflictingTaskContractError`].
pub type ConflictingTaskContract = ConflictingTaskContractError;

/// The contract a session is held to, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskContractState {
    record: Option<TaskContractRecord>,
}

impl TaskContractState {
    /// Takes a snapshot, or leaves an identical repeat unchanged.
    ///
    /// A snapshot of a different contract replaces the one held: a caller may
    /// hold a session to a new contract. A snapshot of the same contract may
    /// only spend more claims; one that changes its terms or baseline, or hands
    /// claims back, is refused.
    ///
    /// # Errors
    /// Returns [`ConflictingTaskContractError`] for a snapshot that rewrites the
    /// contract already held.
    pub fn record(&mut self, next: TaskContractRecord) -> Result<bool, ConflictingTaskContractError> {
        match &self.record {
            Some(current) if current == &next => Ok(false),
            Some(current) if current.contract.id() == next.contract.id() => {
                if next.continues(current) {
                    self.record = Some(next);
                    Ok(true)
                } else {
                    Err(ConflictingTaskContractError)
                }
            }
            _ => {
                self.record = Some(next);
                Ok(true)
            }
        }
    }

    /// The contract held, if any.
    #[must_use]
    pub fn current(&self) -> Option<&TaskContractRecord> {
        self.record.as_ref()
    }

    /// Whether the session is held to no contract.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.record.is_none()
    }

    /// Whether a replacement state keeps everything `previous` recorded.
    ///
    /// Compaction and archive rewrites replace a state wholesale; none of them
    /// may forget the contract, retake its baseline, or refund a claim.
    pub(crate) fn retains(&self, previous: &Self) -> bool {
        match (&previous.record, &self.record) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(previous), Some(current)) => current.continues(previous),
        }
    }

    pub(crate) fn json(&self) -> Value {
        self.record.as_ref().map_or(Value::Null, TaskContractRecord::json)
    }

    pub(crate) fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            record: Some(TaskContractRecord::parse(value)?),
        })
    }
}

impl serde::Serialize for TaskContractRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for TaskContractRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid task contract record"))
    }
}

#[cfg(test)]
#[path = "task_contract_tests.rs"]
mod tests;
