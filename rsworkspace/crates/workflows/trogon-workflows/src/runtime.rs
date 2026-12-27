use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::MAX_BYTES;
use crate::recipe::{Bindings, JoinPolicy, Node, OnMaxIterations, Recipe};

pub use crate::recipe::validate;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub key: String,
    pub agent: String,
    pub prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub trait Runner: Sync {
    fn run(&self, request: &Request) -> Result<String>;
}

#[derive(Debug)]
struct SiblingCancelled;

impl std::fmt::Display for SiblingCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sibling failed")
    }
}

pub fn execute(recipe: &Recipe, inputs: &Value, runner: &dyn Runner) -> Result<String> {
    validate(recipe)?;
    let inputs = inputs.as_object().context("workflow inputs must be an object")?;
    let mut bindings = Bindings::default();
    for name in recipe.inputs.keys() {
        let value = inputs.get(name).with_context(|| format!("missing input {name}"))?;
        let text = match value {
            Value::String(text) => text.clone(),
            _ => value.to_string(),
        };
        ensure!(text.len() <= MAX_BYTES, "input too large");
        bindings.values.insert(name.clone(), text.into());
    }
    sequence(&recipe.nodes, "", &mut bindings, runner, &[])?;
    Ok(bindings.previous.as_deref().unwrap_or_default().to_owned())
}

fn sequence(
    nodes: &[Node],
    parent: &str,
    bindings: &mut Bindings,
    runner: &dyn Runner,
    cancellations: &[&AtomicBool],
) -> Result<()> {
    bindings.previous = None;
    for node in nodes {
        ensure!(
            !cancellations.iter().any(|flag| flag.load(Ordering::Acquire)),
            SiblingCancelled
        );
        let key = format!("{parent}/{}", node.id());
        match node {
            Node::Step(step) => {
                let request = Request {
                    key,
                    agent: step.agent.clone(),
                    prompt: bindings.render(&step.prompt)?,
                    model: step.model_id.clone(),
                    effort: step.effort_level.clone(),
                };
                let output = runner
                    .run(&request)
                    .with_context(|| format!("step {} failed", step.id))?;
                bindings.capture(step, output)?;
            }
            Node::Sequence { steps, .. } => sequence(steps, &key, bindings, runner, cancellations)?,
            Node::Parallel {
                branches, join_policy, ..
            } => {
                parallel(branches, join_policy, &key, bindings, runner, cancellations)?;
            }
            Node::Repeat {
                steps,
                max_iterations,
                on_max_iterations,
                stop_when,
                ..
            } => {
                for index in 1..=*max_iterations {
                    sequence(steps, &format!("{key}/{index}"), bindings, runner, cancellations)?;
                    if let Some(condition) = stop_when
                        && bindings.stop(condition)?
                    {
                        break;
                    }
                    if index == *max_iterations && matches!(on_max_iterations, OnMaxIterations::Abort) {
                        bail!("repeat {key} exhausted its iteration limit");
                    }
                }
            }
        }
    }
    Ok(())
}

fn parallel(
    branches: &[Node],
    policy: &JoinPolicy,
    parent: &str,
    bindings: &mut Bindings,
    runner: &dyn Runner,
    cancellations: &[&AtomicBool],
) -> Result<()> {
    let failed = AtomicBool::new(false);
    let mut flags = cancellations.to_vec();
    if matches!(policy, JoinPolicy::All) {
        flags.push(&failed);
    }
    let flags = flags.as_slice();
    let inherited = &bindings.values;
    let results = thread::scope(|scope| {
        let mut handles = Vec::new();
        for branch in branches {
            let mut local = bindings.clone();
            let failed = &failed;
            handles.push(thread::Builder::new().spawn_scoped(scope, move || {
                sequence(std::slice::from_ref(branch), parent, &mut local, runner, flags)
                    .inspect_err(|_| failed.store(true, Ordering::Release))?;
                local.values.retain(|key, value| inherited.get(key) != Some(value));
                Ok::<_, anyhow::Error>(local.values)
            })?);
        }
        let mut results = Vec::new();
        let mut failure = None;
        for handle in handles {
            match handle
                .join()
                .map_err(|_| anyhow!("workflow worker panicked"))
                .and_then(|result| result)
            {
                Ok(values) => results.push(values),
                Err(error) if failure.as_ref().is_some_and(anyhow::Error::is::<SiblingCancelled>) => {
                    failure = Some(error);
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(results),
        }
    })?;
    for values in results {
        bindings.values.extend(values);
    }
    bindings.previous = None;
    Ok(())
}
