use std::str::FromStr;

use crate::PublishTargetError;

/// Where composed images are pushed: a registry plus a repository prefix.
///
/// Parsed from `host[:port]/prefix`. The prefix is required because the registry Desktop runs
/// rejects single-segment repository names, and the final repository is `<prefix>/<workload name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishTarget {
    registry: String,
    prefix: String,
}

impl PublishTarget {
    /// The registry host, with its port when it has one.
    pub fn registry(&self) -> &str {
        &self.registry
    }

    /// The repository an image named `name` is pushed to.
    pub fn repository(&self, name: &str) -> String {
        format!("{}/{name}", self.prefix)
    }
}

impl FromStr for PublishTarget {
    type Err = PublishTargetError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (registry, prefix) = value
            .split_once('/')
            .ok_or_else(|| PublishTargetError::NoPrefix(value.to_string()))?;
        let prefix = prefix.trim_matches('/');
        if registry.is_empty() || prefix.is_empty() {
            return Err(PublishTargetError::Empty(value.to_string()));
        }
        Ok(Self {
            registry: registry.to_string(),
            prefix: prefix.to_string(),
        })
    }
}

#[cfg(test)]
mod tests;
