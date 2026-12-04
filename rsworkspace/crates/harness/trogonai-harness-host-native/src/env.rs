//! The process environment.

use std::collections::BTreeMap;

use trogon_std::env::{EnumerateEnv as _, ReadEnv as _, SystemEnv};
use trogonai_harness_host::Environment;

/// The variables this process was started with, as the operating system reports
/// them now.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessEnvironment;

impl Environment for ProcessEnvironment {
    fn contains(&self, name: &str) -> bool {
        SystemEnv.var_os(name).is_some()
    }

    fn var(&self, name: &str) -> Option<String> {
        SystemEnv.var(name).ok()
    }

    fn snapshot(&self) -> Option<BTreeMap<String, String>> {
        Some(
            SystemEnv
                .vars_os()
                .into_iter()
                .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests;
