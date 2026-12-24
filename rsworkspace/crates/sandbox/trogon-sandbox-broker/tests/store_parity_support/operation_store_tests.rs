use std::error::Error;

use async_nats::jetstream;
use bytes::Bytes;
use futures::future::try_join_all;
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use trogon_sandbox_broker::operations::{InMemoryOperationStore, NatsKvOperationStore, OperationStore};

use crate::runner;

const KEYS: [&str; 3] = ["op.aa.one", "active.aa.one", "active.ab.two"];
const PREFIXES: [&str; 4] = ["", "op.", "active.", "active.aa."];

/// A revision a caller may hold. Revisions only come from a store, so the generated ones are the key's current one
/// or any other this run was given, which covers stale revisions and revisions of another key.
#[derive(Debug, Clone)]
enum Revision {
    Current,
    Issued(Index),
}

#[derive(Debug, Clone)]
enum Step {
    Create { key: usize, value: u8 },
    Update { key: usize, value: u8, at: Revision },
    Delete { key: usize, at: Option<Revision> },
    Keys { prefix: usize },
}

fn revision() -> impl Strategy<Value = Revision> {
    prop_oneof![Just(Revision::Current), any::<Index>().prop_map(Revision::Issued)]
}

fn step() -> impl Strategy<Value = Step> {
    let key = 0..KEYS.len();
    prop_oneof![
        (key.clone(), any::<u8>()).prop_map(|(key, value)| Step::Create { key, value }),
        (key.clone(), any::<u8>(), revision()).prop_map(|(key, value, at)| Step::Update { key, value, at }),
        (key, proptest::option::of(revision())).prop_map(|(key, at)| Step::Delete { key, at }),
        (0..PREFIXES.len()).prop_map(|prefix| Step::Keys { prefix }),
    ]
}

/// The two stores number revisions differently, so each pair was issued by the same write.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RevisionPair {
    memory: u64,
    nats: u64,
}

struct Stores {
    memory: InMemoryOperationStore,
    nats: NatsKvOperationStore,
    issued: Vec<RevisionPair>,
}

impl Stores {
    async fn get(&self, key: &str) -> Result<Option<RevisionPair>, TestCaseError> {
        match (self.memory.get(key).await?, self.nats.get(key).await?) {
            (None, None) => Ok(None),
            (Some(memory), Some(nats)) => {
                prop_assert_eq!(&memory.value, &nats.value);
                let pair = RevisionPair {
                    memory: memory.revision,
                    nats: nats.revision,
                };
                prop_assert!(self.issued.contains(&pair), "{pair:?} was not issued by one write");
                Ok(Some(pair))
            }
            (memory, nats) => Err(TestCaseError::fail(format!("get: memory {memory:?}, nats {nats:?}"))),
        }
    }

    async fn resolve(&self, key: &str, at: &Revision) -> Result<Option<RevisionPair>, TestCaseError> {
        Ok(match at {
            Revision::Current => self.get(key).await?,
            Revision::Issued(_) if self.issued.is_empty() => None,
            Revision::Issued(index) => Some(*index.get(&self.issued)),
        })
    }

    fn wrote(&mut self, memory: Option<u64>, nats: Option<u64>) -> Result<(), TestCaseError> {
        match (memory, nats) {
            (None, None) => Ok(()),
            (Some(memory), Some(nats)) => {
                if let Some(last) = self.issued.last() {
                    prop_assert!(memory > last.memory && nats > last.nats, "revisions went backwards");
                }
                self.issued.push(RevisionPair { memory, nats });
                Ok(())
            }
            (memory, nats) => Err(TestCaseError::fail(format!("write: memory {memory:?}, nats {nats:?}"))),
        }
    }

    async fn apply(&mut self, step: &Step) -> Result<(), TestCaseError> {
        match step {
            Step::Create { key, value } => {
                let value = Bytes::from(vec![*value]);
                let memory = self.memory.create(KEYS[*key], value.clone()).await?;
                let nats = self.nats.create(KEYS[*key], value).await?;
                self.wrote(memory, nats)?;
            }
            Step::Update { key, value, at } => {
                let Some(at) = self.resolve(KEYS[*key], at).await? else {
                    return Ok(());
                };
                let value = Bytes::from(vec![*value]);
                let memory = self.memory.update(KEYS[*key], value.clone(), at.memory).await?;
                let nats = self.nats.update(KEYS[*key], value, at.nats).await?;
                self.wrote(memory, nats)?;
            }
            Step::Delete { key, at } => {
                let at = match at {
                    None => None,
                    Some(at) => match self.resolve(KEYS[*key], at).await? {
                        Some(pair) => Some(pair),
                        None => return Ok(()),
                    },
                };
                let memory = self.memory.delete(KEYS[*key], at.map(|pair| pair.memory)).await?;
                let nats = self.nats.delete(KEYS[*key], at.map(|pair| pair.nats)).await?;
                prop_assert_eq!(memory, nats, "delete");
            }
            Step::Keys { prefix } => {
                let memory = self.memory.keys(PREFIXES[*prefix]).await?;
                let nats = self.nats.keys(PREFIXES[*prefix]).await?;
                prop_assert_eq!(memory, nats, "keys");
            }
        }
        Ok(())
    }
}

async fn agree(jetstream: jetstream::Context, bucket: String, steps: Vec<Step>) -> Result<(), TestCaseError> {
    let mut stores = Stores {
        memory: InMemoryOperationStore::new(),
        nats: NatsKvOperationStore::new(jetstream, &bucket, 1).await?,
        issued: Vec::new(),
    };
    for step in &steps {
        stores.apply(step).await?;
        try_join_all(KEYS.map(|key| stores.get(key))).await?;
    }
    Ok(())
}

#[test]
fn the_operation_stores_agree() -> Result<(), Box<dyn Error>> {
    runner::run(proptest::collection::vec(step(), 1..24), agree)
}
