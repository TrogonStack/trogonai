use std::collections::BTreeSet;

use anyhow::{Result, ensure};

use super::{Bindings, Node, Recipe};

#[derive(Default)]
struct Plan<'a> {
    ids: BTreeSet<&'a str>,
    artifacts: BTreeSet<&'a str>,
    invocations: usize,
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
            match node {
                Node::Step(step) => {
                    self.invocations += iterations;
                    ensure!(self.invocations <= 256, "workflow exceeds 256 step invocations");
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
                Node::Parallel { branches, .. } => {
                    let parallelism = width.saturating_mul(branches.len());
                    ensure!((1..=8).contains(&parallelism), "parallel width must be 1 through 8");
                    let inherited = bindings.clone();
                    for branch in branches {
                        let mut local = inherited.clone();
                        self.visit(
                            std::slice::from_ref(branch),
                            &mut local,
                            depth + 1,
                            parallelism,
                            iterations,
                        )?;
                        bindings.values.extend(local.values);
                    }
                    bindings.previous = None;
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
