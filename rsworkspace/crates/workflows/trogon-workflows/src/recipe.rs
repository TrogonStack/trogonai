use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::activation::On;

mod compiler;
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
            Self::Sequence { id, .. } | Self::Parallel { id, .. } | Self::Repeat { id, .. } => id,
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
    #[serde(default, deserialize_with = "unique_map")]
    pub artifacts: BTreeMap<String, String>,
}

fn capture_by_default() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JoinPolicy {
    All,
    AllSettled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnMaxIterations {
    Abort,
    Continue,
}

/// Load and validate one recipe. Includes are resolved beside the including
/// file, confined to the directory containing the root recipe.
pub fn load(path: &Path) -> Result<Recipe> {
    let recipe = compiler::compile(path)?;
    crate::runtime::validate(&recipe)?;
    Ok(recipe)
}

pub(crate) fn unique_map<'de, D, V>(deserializer: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Entries<V>(std::marker::PhantomData<V>);

    impl<'de, V: Deserialize<'de>> serde::de::Visitor<'de> for Entries<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a mapping with unique keys")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut entries = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if entries.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate mapping key"));
                }
            }
            Ok(entries)
        }
    }

    deserializer.deserialize_map(Entries(std::marker::PhantomData))
}
