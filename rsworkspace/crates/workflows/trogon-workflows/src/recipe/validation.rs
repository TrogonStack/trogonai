use std::collections::BTreeSet;

use anyhow::{Result, ensure};

use super::{Bindings, JoinPolicy, Node, Recipe};

#[derive(Default)]
struct Plan<'a> {
    ids: BTreeSet<&'a str>,
    artifacts: BTreeSet<&'a str>,
    invocations: usize,
    inside_parallel: bool,
}

pub fn validate(recipe: &Recipe) -> Result<()> {
    let mut bindings = Bindings::default();
    for name in recipe.inputs.keys() {
        ensure!(!name.is_empty() && !name.contains('.'), "invalid workflow input {name}");
        bindings.values.insert(name.clone(), "".into());
    }
    Plan::default().visit(&recipe.nodes, &mut bindings, 1, 1, 1)
}

impl<'a> Plan<'a> {
    fn visit(
        &mut self,
        nodes: &'a [Node],
        bindings: &mut Bindings,
        depth: usize,
        width: usize,
        iterations: usize,
    ) -> Result<()> {
        ensure!(!nodes.is_empty() && depth <= 16, "empty or deeply nested workflow");
        bindings.previous = None;
        for node in nodes {
            let id = node.id();
            ensure!(
                !id.is_empty() && !matches!(id, "previous" | "artifacts") && !id.contains(['/', '.']),
                "invalid node id {id}"
            );
            ensure!(self.ids.insert(id), "duplicate node id {id}");
            if matches!(node, Node::Step(_) | Node::Watch(_) | Node::Approval { .. }) {
                self.invocations += iterations;
                ensure!(self.invocations <= 256, "workflow exceeds 256 step invocations");
            }
            match node {
                Node::Watch(watch) => {
                    watch.render(bindings)?;
                    bindings.output(id, String::new())?;
                    bindings.values.insert(format!("{id}.terminal"), "false".into());
                }
                Node::Approval { prompt, .. } => {
                    ensure!(!prompt.trim().is_empty(), "empty approval prompt");
                    bindings.render(prompt)?;
                }
                Node::Step(step) => {
                    if let Some(completion) = &step.completion {
                        ensure!(
                            !self.inside_parallel && !completion.contains_text.trim().is_empty(),
                            "invalid or parallel interactive completion"
                        );
                    }
                    bindings.render(&step.prompt)?;
                    for name in step.artifacts.keys() {
                        ensure!(!name.is_empty() && !name.contains('.'), "invalid artifact name");
                        ensure!(self.artifacts.insert(name), "duplicate artifact {name}");
                    }
                    bindings.capture(step, String::new())?;
                }
                Node::Sequence { steps, .. } => {
                    self.visit(steps, bindings, depth + 1, width, iterations)?;
                }
                Node::Parallel {
                    branches, join_policy, ..
                } => {
                    let parallelism = width.saturating_mul(branches.len());
                    ensure!((1..=8).contains(&parallelism), "parallel width must be 1 through 8");
                    let inherited = bindings.clone();
                    let nested = self.inside_parallel;
                    self.inside_parallel = true;
                    for branch in branches {
                        let mut local = inherited.clone();
                        self.visit(
                            std::slice::from_ref(branch),
                            &mut local,
                            depth + 1,
                            parallelism,
                            iterations,
                        )?;
                        if *join_policy != JoinPolicy::Any {
                            bindings.values.extend(local.values);
                        }
                    }
                    self.inside_parallel = nested;
                    if *join_policy == JoinPolicy::Any {
                        bindings.output(id, String::new())?;
                    } else {
                        bindings.previous = None;
                    }
                }
                Node::Repeat {
                    steps,
                    max_iterations,
                    stop_when,
                    ..
                } => {
                    let count = iterations.saturating_mul(*max_iterations as usize);
                    ensure!((1..=256).contains(&count), "invalid repeat limit");
                    self.visit(steps, bindings, depth + 1, width, count)?;
                    if let Some(condition) = stop_when {
                        bindings.stop(condition)?;
                    }
                }
            }
        }
        Ok(())
    }
}
