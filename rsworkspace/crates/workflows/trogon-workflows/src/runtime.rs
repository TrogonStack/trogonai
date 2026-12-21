use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::recipe::{JoinPolicy, Node, OnMaxIterations, Recipe, Step};

mod validation;
pub use validation::validate;

#[cfg(test)]
mod tests;

const MAX_BYTES: usize = 1024 * 1024;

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

#[derive(Default, Clone)]
struct Bindings {
    values: BTreeMap<String, Arc<str>>,
    previous: Option<Arc<str>>,
}

impl Bindings {
    fn resolve(&self, name: &str) -> Result<&str> {
        let name = name.trim();
        let value = match name {
            "previous.output" => self.previous.as_deref(),
            _ => {
                let key = name
                    .strip_prefix("steps.")
                    .filter(|s| s.ends_with(".output"))
                    .unwrap_or(name);
                self.values.get(key).map(AsRef::as_ref)
            }
        };
        value.with_context(|| format!("unavailable workflow binding {name}"))
    }

    fn render(&self, mut template: &str) -> Result<String> {
        let mut rendered = String::new();
        while let Some((prefix, tail)) = template.split_once("{{") {
            let (name, suffix) = tail.split_once("}}").context("unclosed workflow template")?;
            let value = self.resolve(name)?;
            ensure!(
                rendered.len() + prefix.len() + value.len() <= MAX_BYTES,
                "template too large"
            );
            rendered.push_str(prefix);
            rendered.push_str(value);
            template = suffix;
        }
        ensure!(rendered.len() + template.len() <= MAX_BYTES, "template too large");
        rendered.push_str(template);
        Ok(rendered)
    }

    fn stop(&self, condition: &str) -> Result<bool> {
        let (reference, needle) = condition.split_once(" contains ").context("unsupported stopWhen")?;
        let name = reference
            .strip_prefix("{{")
            .and_then(|v| v.strip_suffix("}}"))
            .context("invalid stopWhen")?;
        ensure!(
            name.trim().ends_with(".output") && !needle.trim().is_empty(),
            "invalid stopWhen"
        );
        Ok(self.resolve(name)?.contains(needle))
    }

    fn capture(&mut self, step: &Step, output: String) -> Result<()> {
        ensure!(output.len() <= MAX_BYTES, "step output too large");
        let mut artifacts = Vec::new();
        for (name, path) in &step.artifacts {
            let path = self.render(path)?;
            ensure!(path.len() <= 4096, "artifact path too large");
            artifacts.push((format!("artifacts.{name}"), Arc::<str>::from(path)));
        }
        self.values.extend(artifacts);
        self.previous = step.capture_output.then(|| Arc::from(output));
        if let Some(value) = &self.previous {
            self.values.insert(format!("{}.output", step.id), value.clone());
        }
        Ok(())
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
            "sibling failed"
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
