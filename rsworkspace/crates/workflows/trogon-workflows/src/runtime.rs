use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::MAX_BYTES;

use crate::recipe::{Bindings, JoinPolicy, Node, OnMaxIterations, Recipe, Step};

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum InteractionKind {
    Approval {
        prompt: String,
    },
    Delivery {
        subject: String,
    },
    Watch {
        handler: String,
        config: Value,
        idle_timeout_sec: Option<u64>,
    },
    Completion {
        output: String,
        max_input_bytes: usize,
    },
    RepeatLimit,
}

impl InteractionKind {
    pub fn validate_guidance(&self, input: &str) -> Result<()> {
        let Self::Completion { max_input_bytes, .. } = self else {
            bail!("expected an interactive step");
        };
        ensure!(
            !input.trim().is_empty() && input.len() <= *max_input_bytes,
            "invalid guidance"
        );
        Ok(())
    }
}

pub trait Runner: Sync {
    fn run(&self, request: &Request) -> Result<String>;

    fn interact(&self, _key: &str, _kind: InteractionKind) -> Result<Reply> {
        bail!("interaction requires a durable runner")
    }

    fn winner(&self, _key: &str, candidate: Option<&str>) -> Result<Option<String>> {
        Ok(candidate.map(str::to_owned))
    }

    fn settled(&self, _key: &str) -> Result<()> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Reply {
    Approved,
    Input(String),
    Activity { output: String, terminal: bool },
}

#[derive(Debug)]
pub(crate) struct Suspended;
impl std::fmt::Display for Suspended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("run suspended")
    }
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
            Node::Step(step) => run_step(step, &key, bindings, runner)?,
            Node::Approval { prompt, .. } => {
                let prompt = bindings.render(prompt)?;
                ensure!(!prompt.trim().is_empty(), "empty approval prompt");
                ensure!(
                    matches!(
                        runner.interact(&key, InteractionKind::Approval { prompt })?,
                        Reply::Approved
                    ),
                    "expected approval"
                );
            }
            Node::Watch(watch) => {
                let kind = InteractionKind::Watch {
                    handler: watch.handler.clone(),
                    config: watch.render(bindings)?,
                    idle_timeout_sec: watch.idle_timeout_sec,
                };
                let Reply::Activity { output, terminal } = runner.interact(&key, kind)? else {
                    bail!("expected watch activity")
                };
                bindings.output(&watch.id, output)?;
                bindings
                    .values
                    .insert(format!("{}.terminal", watch.id), terminal.to_string().into());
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
                    if index == *max_iterations {
                        match on_max_iterations {
                            OnMaxIterations::Abort => bail!("repeat {key} exhausted its iteration limit"),
                            OnMaxIterations::Continue => (),
                            OnMaxIterations::Pause => {
                                ensure!(
                                    matches!(runner.interact(&key, InteractionKind::RepeatLimit)?, Reply::Approved),
                                    "expected repeat decision"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn run_step(step: &Step, key: &str, bindings: &mut Bindings, runner: &dyn Runner) -> Result<()> {
    let original = bindings.render(&step.prompt)?;
    let mut request = Request {
        key: key.to_owned(),
        agent: step.agent.clone(),
        prompt: original.clone(),
        model: step.model_id.clone(),
        effort: step.effort_level.clone(),
    };
    for turn in 1..=256 {
        let output = runner
            .run(&request)
            .with_context(|| format!("step {} failed", step.id))?;
        ensure!(output.len() <= MAX_BYTES, "step output too large");
        if step
            .completion
            .as_ref()
            .is_none_or(|condition| output.contains(&condition.contains_text))
        {
            return bindings.capture(step, output);
        }
        ensure!(turn < 256, "interactive step exhausted turn limit");
        let mut prompt = format!("{original}\nPrevious response:\n{output}\nUser input:\n");
        ensure!(prompt.len() < MAX_BYTES, "no room for interactive guidance");
        let Reply::Input(input) = runner.interact(
            &request.key,
            InteractionKind::Completion {
                output,
                max_input_bytes: MAX_BYTES - prompt.len(),
            },
        )?
        else {
            bail!("expected guidance")
        };
        request.key = format!("{key}/turn/{}", turn + 1);
        prompt.push_str(&input);
        request.prompt = prompt;
        ensure!(request.prompt.len() <= MAX_BYTES, "interactive prompt too large");
    }
    bail!("interactive step exhausted turn limit")
}

fn parallel(
    branches: &[Node],
    policy: &JoinPolicy,
    parent: &str,
    bindings: &mut Bindings,
    runner: &dyn Runner,
    cancellations: &[&AtomicBool],
) -> Result<()> {
    if *policy == JoinPolicy::Any {
        return first_success(branches, parent, bindings, runner, cancellations);
    }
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
                sequence(std::slice::from_ref(branch), parent, &mut local, runner, flags).inspect_err(|error| {
                    if !error.is::<Suspended>() {
                        failed.store(true, Ordering::Release)
                    }
                })?;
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
                Err(error)
                    if failure
                        .as_ref()
                        .is_some_and(|e: &anyhow::Error| e.is::<SiblingCancelled>() || e.is::<Suspended>()) =>
                {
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

fn first_success(
    branches: &[Node],
    key: &str,
    bindings: &mut Bindings,
    runner: &dyn Runner,
    cancellations: &[&AtomicBool],
) -> Result<()> {
    let chosen = runner.winner(key, None)?;
    let finished = AtomicBool::new(false);
    let mut flags = cancellations.to_vec();
    flags.push(&finished);
    let flags = flags.as_slice();
    let id = key.rsplit('/').next().context("invalid parallel key")?;
    let result = thread::scope(|scope| -> Result<_> {
        let mut handles = Vec::new();
        for branch in branches {
            if chosen.as_deref().is_some_and(|winner| winner != branch.id()) {
                continue;
            }
            let mut local = bindings.clone();
            let finished = &finished;
            handles.push(thread::Builder::new().spawn_scoped(scope, move || -> Result<_> {
                sequence(std::slice::from_ref(branch), key, &mut local, runner, flags)?;
                if !finished.swap(true, Ordering::AcqRel) {
                    ensure!(
                        runner.winner(key, Some(branch.id()))?.as_deref() == Some(branch.id()),
                        "conflicting parallel winner"
                    );
                    return Ok(local.previous.as_deref().unwrap_or_default().to_owned());
                }
                bail!(SiblingCancelled)
            })?);
        }
        let mut success = None;
        let mut failure = None;
        for handle in handles {
            match handle.join().map_err(|_| anyhow!("workflow worker panicked"))? {
                Ok(output) => success = Some(output),
                Err(error) if !error.is::<SiblingCancelled>() => {
                    if failure.is_none() || error.is::<Suspended>() {
                        failure = Some(error);
                    }
                }
                Err(_) => (),
            }
        }
        success.ok_or_else(|| failure.unwrap_or_else(|| anyhow!("no successful parallel branch")))
    })?;
    runner.settled(key)?;
    bindings.output(id, result)
}
