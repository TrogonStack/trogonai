//! The sealed environment the demo's child processes run in.
//!
//! Every child starts from an empty environment with a throwaway `HOME`, so
//! the developer's `gh` login, tokens, SSH agent and git credential helpers
//! never reach the agent. On macOS the agent also runs under Seatbelt, which
//! denies outbound network except loopback and reads of the real home's
//! credential files.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::Value;

use crate::constants::{CREDENTIAL_PATHS, CREDENTIAL_VARS, SANDBOX_EXEC, SECRET_SUFFIXES};

/// The environment a sealed child gets: `HOME` and `PATH`, plus `extra`.
pub fn sealed_env(home: &Path, extra: &[(&str, String)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([
        ("HOME".to_owned(), home.display().to_string()),
        ("PATH".to_owned(), "/usr/bin:/bin:/usr/sbin:/sbin".to_owned()),
        ("SHELL".to_owned(), "/bin/sh".to_owned()),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("NO_PROXY".to_owned(), "127.0.0.1,localhost".to_owned()),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
    ]);
    env.extend(extra.iter().map(|(key, value)| ((*key).to_owned(), value.clone())));
    env
}

/// Refuse an environment that would hand a credential to the agent, or whose
/// `HOME` is not the run's throwaway one. `allowed` names the run's own
/// secrets, such as the one-run Board token the worker needs.
pub fn check_sealed(env: &BTreeMap<String, String>, run_home: &Path, allowed: &[&str]) -> Result<()> {
    if env.get("HOME").map(String::as_str) != Some(&run_home.display().to_string()) {
        bail!("the sealed HOME must be the run's own {}", run_home.display());
    }
    for key in env.keys().filter(|key| !allowed.contains(&key.as_str())) {
        let secret =
            CREDENTIAL_VARS.contains(&key.as_str()) || SECRET_SUFFIXES.iter().any(|suffix| key.ends_with(suffix));
        if secret {
            bail!("{key} would reach the sealed agent; the demo runs without credentials");
        }
    }
    Ok(())
}

/// The Seatbelt profile for the agent: loopback-only network and no reads of
/// the developer's credential files.
pub fn seatbelt_profile(real_home: &Path) -> String {
    let denied: Vec<String> = CREDENTIAL_PATHS
        .iter()
        .map(|path| {
            format!(
                "(subpath {})",
                Value::String(real_home.join(path).display().to_string())
            )
        })
        .collect();
    format!(
        "(version 1) (allow default) (deny network-outbound) \
         (allow network-outbound (remote ip \"localhost:*\")) \
         (deny file-read* file-write* {})",
        denied.join(" ")
    )
}

/// The command `acp-host` runs as the agent.
#[derive(Serialize)]
struct AgentSpec {
    command: String,
    args: Vec<String>,
}

/// The `ACP_HOST_AGENT` spec that starts the agent, under Seatbelt when
/// `profile` is given.
pub fn agent_spec(agent: &Path, model: &str, profile: Option<&str>) -> Result<String> {
    let agent = agent.display().to_string();
    let spec = match profile {
        Some(profile) => AgentSpec {
            command: SANDBOX_EXEC.to_owned(),
            args: vec![
                "-p".to_owned(),
                profile.to_owned(),
                agent,
                "acp".to_owned(),
                "--model".to_owned(),
                model.to_owned(),
            ],
        },
        None => AgentSpec {
            command: agent,
            args: vec!["acp".to_owned(), "--model".to_owned(), model.to_owned()],
        },
    };
    Ok(serde_json::to_string(&spec)?)
}

#[cfg(test)]
mod tests;
