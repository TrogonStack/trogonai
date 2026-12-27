use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::activation::On;

mod bindings;
mod compiler;
mod resolution;
mod validation;
mod watch;
pub(crate) use bindings::Bindings;
pub use resolution::RecipePaths;
pub use validation::validate;
pub use watch::Watch;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recipe {
    pub name: String,
    pub on: Option<On>,
    pub inputs: BTreeMap<String, String>,
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Node {
    Step(Step),
    Watch(Watch),
    Approval {
        id: String,
        prompt: String,
    },
    Sequence {
        id: String,
        steps: Vec<Node>,
    },
    Parallel {
        id: String,
        branches: Vec<Node>,
        join_policy: JoinPolicy,
    },
    Repeat {
        id: String,
        steps: Vec<Node>,
        max_iterations: u32,
        on_max_iterations: OnMaxIterations,
        stop_when: Option<String>,
    },
}

impl Node {
    pub fn id(&self) -> &str {
        match self {
            Self::Step(step) => &step.id,
            Self::Watch(watch) => &watch.id,
            Self::Approval { id, .. }
            | Self::Sequence { id, .. }
            | Self::Parallel { id, .. }
            | Self::Repeat { id, .. } => id,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    pub agent: String,
    pub prompt: String,
    pub model_id: Option<String>,
    pub effort_level: Option<String>,
    #[serde(default = "capture_by_default")]
    pub capture_output: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<Completion>,
    #[serde(default, deserialize_with = "crate::mapping::unique_map")]
    pub artifacts: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Completion {
    pub contains_text: String,
}

fn capture_by_default() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JoinPolicy {
    All,
    AllSettled,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnMaxIterations {
    Abort,
    Continue,
    Pause,
}

/// Load and validate one recipe. Includes are resolved beside the including
/// file, confined to the directory containing the root recipe.
pub fn load(path: &Path) -> Result<Recipe> {
    RecipePaths::default().load(path)
}

impl RecipePaths {
    pub fn load(&self, path: &Path) -> Result<Recipe> {
        let recipe = compiler::compile(path, self)?;
        validate(&recipe)?;
        Ok(recipe)
    }
}
