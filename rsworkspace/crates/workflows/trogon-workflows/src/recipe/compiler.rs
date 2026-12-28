use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::resolution::{Location, Sources};
use super::{RecipePaths, Watch};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::{JoinPolicy, Node, On, OnMaxIterations, Recipe, Step};

use crate::constants::{MAX_BYTES, MAX_DEPTH, MAX_STEPS};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Source {
    name: String,
    #[serde(rename = "description")]
    _description: Option<String>,
    on: Option<On>,
    #[serde(default, deserialize_with = "crate::mapping::unique_map")]
    inputs: BTreeMap<String, String>,
    model_id: Option<String>,
    effort_level: Option<String>,
    steps: Vec<SourceNode>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum SourceNode {
    Step(Step),
    Watch(Watch),
    Approval {
        id: String,
        prompt: String,
    },
    Sequence {
        id: String,
        steps: Vec<SourceNode>,
    },
    Parallel {
        id: String,
        branches: Vec<SourceNode>,
        join_policy: JoinPolicy,
    },
    Repeat {
        id: String,
        steps: Vec<SourceNode>,
        max_iterations: u32,
        on_max_iterations: OnMaxIterations,
        stop_when: Option<String>,
        stop_condition: Option<StopCondition>,
    },
    Include {
        id: String,
        path: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct StopCondition {
    contains_text: String,
}

#[derive(Default)]
struct Defaults {
    model: Option<String>,
    effort: Option<String>,
}

fn inherit(own: Option<String>, parent: &Option<String>) -> Option<String> {
    own.filter(|value| value != "auto").or_else(|| parent.clone())
}

struct Compiler {
    sources: Sources,
    remaining_bytes: u64,
    ids: BTreeSet<String>,
    inputs: BTreeMap<String, String>,
    step_count: usize,
}

pub(super) fn compile(path: &Path, paths: &RecipePaths) -> Result<Recipe> {
    let path = path.canonicalize()?;
    let mut compiler = Compiler {
        sources: Sources::open(path.parent().context("recipe requires a directory")?, paths)?,
        remaining_bytes: MAX_BYTES as u64,
        ids: BTreeSet::new(),
        inputs: BTreeMap::new(),
        step_count: 0,
    };
    let file = Path::new(path.file_name().context("missing recipe filename")?);
    let (name, on, nodes) = compiler.file(&Location::root(file), 1, &Defaults::default())?;
    if let Some(rule) = &on {
        rule.validate()?;
        let mapped = rule.input_names().collect::<BTreeSet<_>>();
        ensure!(
            mapped == compiler.inputs.keys().map(String::as_str).collect(),
            "event input mappings must match declared recipe inputs"
        );
    }
    Ok(Recipe {
        name,
        on,
        inputs: compiler.inputs,
        nodes,
    })
}

impl Compiler {
    fn file(
        &mut self,
        location: &Location,
        depth: usize,
        defaults: &Defaults,
    ) -> Result<(String, Option<On>, Vec<Node>)> {
        let file = &location.path;
        let name = file
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid recipe filename")?;
        let extension = file
            .extension()
            .and_then(|s| s.to_str())
            .context("missing recipe extension")?;
        ensure!(
            matches!(extension, "json" | "yaml" | "yml"),
            "expected JSON or YAML recipe"
        );
        if depth > 1 {
            ensure!(
                file.is_relative() && name.ends_with(&format!(".workflow.{extension}")),
                "expected relative *.workflow.json, *.workflow.yaml or *.workflow.yml include"
            );
        }
        ensure!(
            self.sources.dir(location).metadata(file)?.is_file(),
            "expected a regular recipe file"
        );
        let mut bytes = Vec::new();
        self.sources
            .dir(location)
            .open(file)?
            .take(self.remaining_bytes + 1)
            .read_to_end(&mut bytes)?;
        self.remaining_bytes = self
            .remaining_bytes
            .checked_sub(bytes.len() as u64)
            .context("combined recipe sources exceed 1 MiB")?;
        let source: Source = if extension == "json" {
            serde_json::from_slice(&bytes).context("invalid JSON workflow")?
        } else {
            serde_yaml_ng::from_slice(&bytes).context("invalid YAML workflow")?
        };
        ensure!(!source.name.trim().is_empty(), "empty recipe name");
        ensure!(
            depth == 1 || source.on.is_none(),
            "included recipe cannot declare its own trigger"
        );
        for (key, hint) in source.inputs {
            identifier(&key)?;
            ensure!(
                self.inputs.get(&key).is_none_or(|old| old == &hint),
                "conflicting input declarations for {key}"
            );
            self.inputs.insert(key, hint);
        }
        check_setting(&source.model_id)?;
        check_setting(&source.effort_level)?;
        let defaults = Defaults {
            model: inherit(source.model_id, &defaults.model),
            effort: source.effort_level.or_else(|| defaults.effort.clone()),
        };
        let nodes = self.nodes(source.steps, location, depth, &defaults)?;
        Ok((source.name, source.on, nodes))
    }

    fn nodes(
        &mut self,
        children: Vec<SourceNode>,
        dir: &Location,
        depth: usize,
        defaults: &Defaults,
    ) -> Result<Vec<Node>> {
        ensure!(depth <= MAX_DEPTH, "recipe nesting exceeds {MAX_DEPTH} levels");
        ensure!(!children.is_empty(), "empty workflow container");
        children
            .into_iter()
            .map(|child| self.node(child, dir, depth, defaults))
            .collect()
    }

    fn node(&mut self, child: SourceNode, dir: &Location, depth: usize, defaults: &Defaults) -> Result<Node> {
        let id = match &child {
            SourceNode::Step(step) => &step.id,
            SourceNode::Watch(watch) => &watch.id,
            SourceNode::Approval { id, .. }
            | SourceNode::Sequence { id, .. }
            | SourceNode::Parallel { id, .. }
            | SourceNode::Repeat { id, .. }
            | SourceNode::Include { id, .. } => id,
        };
        identifier(id)?;
        ensure!(id != "previous", "previous is reserved for the preceding output");
        ensure!(
            self.ids.insert(id.clone()),
            "duplicate workflow node {id}, IDs must be unique across all branches and includes"
        );
        Ok(match child {
            SourceNode::Watch(watch) => Node::Watch(watch),
            SourceNode::Approval { id, prompt } => Node::Approval { id, prompt },
            SourceNode::Step(mut step) => {
                self.step_count += 1;
                ensure!(
                    self.step_count <= MAX_STEPS,
                    "workflow exceeds {MAX_STEPS} static steps"
                );
                ensure!(
                    !step.agent.trim().is_empty() && !step.prompt.trim().is_empty(),
                    "empty agent or prompt for {}",
                    step.id
                );
                check_setting(&step.model_id)?;
                check_setting(&step.effort_level)?;
                step.model_id = inherit(step.model_id, &defaults.model);
                step.effort_level = step.effort_level.or_else(|| defaults.effort.clone());
                Node::Step(step)
            }
            SourceNode::Sequence { id, steps } => Node::Sequence {
                id,
                steps: self.nodes(steps, dir, depth + 1, defaults)?,
            },
            SourceNode::Parallel {
                id,
                branches,
                join_policy,
            } => Node::Parallel {
                id,
                branches: self.nodes(branches, dir, depth + 1, defaults)?,
                join_policy,
            },
            SourceNode::Repeat {
                id,
                steps,
                max_iterations,
                on_max_iterations,
                stop_when,
                stop_condition,
            } => {
                ensure!(max_iterations > 0, "zero iterations for {id}");
                ensure!(
                    stop_when.is_none() || stop_condition.is_none(),
                    "conflicting stop conditions for {id}"
                );
                let stop_when = if let Some(condition) = stop_condition {
                    ensure!(
                        !condition.contains_text.trim().is_empty(),
                        "empty stop condition for {id}"
                    );
                    Some(format!("{{{{previous.output}}}} contains {}", condition.contains_text))
                } else {
                    stop_when
                };
                Node::Repeat {
                    id,
                    steps: self.nodes(steps, dir, depth + 1, defaults)?,
                    max_iterations,
                    on_max_iterations,
                    stop_when,
                }
            }
            SourceNode::Include { id, path } => {
                let location = self.sources.resolve(dir, &path)?;
                let (_, _, steps) = self
                    .file(&location, depth + 1, defaults)
                    .with_context(|| format!("invalid include {id}"))?;
                Node::Sequence { id, steps }
            }
        })
    }
}

fn identifier(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid input or node identifier"
    );
    Ok(())
}

fn check_setting(value: &Option<String>) -> Result<()> {
    ensure!(
        value.as_ref().is_none_or(|setting| !setting.trim().is_empty()),
        "empty model or effort setting"
    );
    Ok(())
}
