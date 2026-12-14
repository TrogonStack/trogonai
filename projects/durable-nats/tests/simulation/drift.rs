//! Compare the full sequence of public results and outbound obligations.
//! Keep the observations outside the simulator so its decisions cannot use them.

use std::collections::BTreeMap;

use durable_nats::{protocol::RawRequest, store::OriginState};
use serde_json::Value;

use super::engine::{Engine, Published, Reply};
use super::model::{RunConfig, RunReport};
use super::schedule;

#[derive(Clone, PartialEq)]
enum Observation {
    Reply {
        operation: String,
        status: Option<i64>,
        data: Value,
        sequences: BTreeMap<String, Option<u64>>,
    },
    Publish(Vec<Value>),
}

struct Recording<'a, E> {
    inner: E,
    history: &'a mut Vec<Observation>,
}

fn publication(item: &Published) -> Value {
    let mut value = match item {
        Published::Message(m) => serde_json::to_value(m),
        Published::Timeout(t) => serde_json::to_value(t),
    }
    .unwrap();
    // Owners and timer correlation IDs are generated independently on each run.
    value.as_object_mut().unwrap().remove("lease");
    if let Some(Value::Object(head)) = value.pointer_mut("/message/head") {
        head.remove("corrId");
    }
    value
}

impl<E: Engine> Engine for Recording<'_, E> {
    fn now(&self) -> i64 {
        self.inner.now()
    }

    fn advance_clock(&mut self, millis: i64) {
        self.inner.advance_clock(millis);
    }

    fn state(&self) -> OriginState {
        self.inner.state()
    }

    async fn call(&mut self, req: &RawRequest) -> Result<Reply, String> {
        let reply = self.inner.call(req).await?;
        let mut data = reply.body["data"].clone();
        // Preload enumerates a branch's map. Search and delivery order matter.
        if let Some(Value::Array(preload)) = data.get_mut("preload") {
            preload.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        }
        self.history.push(Observation::Reply {
            operation: req.kind.clone(),
            status: reply.status,
            data,
            sequences: self
                .inner
                .state()
                .promises
                .into_iter()
                .map(|(id, promise)| (id, promise.settlement_seq))
                .collect(),
        });
        Ok(reply)
    }

    fn drain_published(&mut self) -> Vec<Published> {
        let batch = self.inner.drain_published();
        if !batch.is_empty() {
            self.history.push(Observation::Publish(
                batch.iter().map(publication).collect(),
            ));
        }
        batch
    }

    fn drain_trace(&self) -> Vec<String> {
        self.inner.drain_trace()
    }

    async fn recover_outbox(&mut self) {
        self.inner.recover_outbox().await;
    }
}

pub struct Replay {
    pub report: RunReport,
    history: Vec<Observation>,
}

pub async fn capture(config: RunConfig, inner: impl Engine) -> anyhow::Result<Replay> {
    let mut history = Vec::new();
    let engine = Recording {
        inner,
        history: &mut history,
    };
    let report = schedule::run_schedule_with_engine(config, engine)
        .await
        .map_err(|f| anyhow::anyhow!("{}: {}", f.violation.invariant, f.violation.detail))?;
    Ok(Replay { report, history })
}

pub fn compare(expected: &Replay, actual: &Replay) -> anyhow::Result<()> {
    for (step, (a, b)) in expected.history.iter().zip(&actual.history).enumerate() {
        if a != b {
            let kind = match a {
                Observation::Reply { operation, .. } => operation.as_str(),
                Observation::Publish(_) => "publication",
            };
            anyhow::bail!("broker drift at observation {step} ({kind})");
        }
    }
    anyhow::ensure!(
        expected.history.len() == actual.history.len(),
        "history length changed"
    );
    anyhow::ensure!(
        expected.report.final_promises == actual.report.final_promises,
        "final promises changed"
    );
    anyhow::ensure!(
        expected.report.effect_counts == actual.report.effect_counts,
        "effect counts changed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::engine::SimEngine;
    use crate::{crash_replacement_config, DRIFT_START_MS};

    #[tokio::test]
    async fn matching_final_state_cannot_hide_an_intermediate_difference() -> anyhow::Result<()> {
        let run = || {
            capture(
                crash_replacement_config(),
                SimEngine::with_start(DRIFT_START_MS),
            )
        };
        let expected = run().await?;
        let mut actual = run().await?;
        compare(&expected, &actual)?;
        for fault in ["reply", "sequence", "publication"] {
            let mut changed = false;
            for item in &mut actual.history {
                match (fault, item) {
                    ("reply", Observation::Reply { data, .. }) if data["promise"].is_object() => {
                        data["promise"]["state"] = "unexpected".into();
                    }
                    ("sequence", Observation::Reply { sequences, .. })
                        if sequences.values().any(Option::is_some) =>
                    {
                        sequences.clear();
                    }
                    ("publication", Observation::Publish(batch)) => {
                        batch.pop();
                    }
                    _ => continue,
                }
                changed = true;
                break;
            }
            assert!(changed, "fixture did not exercise {fault}");
            assert!(compare(&expected, &actual)
                .unwrap_err()
                .to_string()
                .contains("observation"));
            actual.history.clone_from(&expected.history);
        }
        Ok(())
    }
}
