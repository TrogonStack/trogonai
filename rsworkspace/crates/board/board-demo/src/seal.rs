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
use serde_json::json;

/// Variables that carry credentials or reach the developer's agents, beyond
/// those [`SECRET_SUFFIXES`] already catch (`GH_TOKEN`, `AWS_SESSION_TOKEN`, ...).
const CREDENTIAL_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_CONFIG_GLOBAL",
    "AWS_ACCESS_KEY_ID",
    "GPG_AGENT_INFO",
];

/// Suffixes that mark a variable as a secret.
const SECRET_SUFFIXES: &[&str] = &["_API_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_KEY"];

/// Files and directories under the real home the agent may not read.
const CREDENTIAL_PATHS: &[&str] = &[
    ".ssh",
    ".config/gh",
    ".gitconfig",
    ".git-credentials",
    ".netrc",
    ".aws",
    ".docker",
    ".gnupg",
    ".trogonai-agent",
];

/// The Seatbelt profiler on macOS.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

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
        .map(|path| format!("(subpath {})", json!(real_home.join(path).display().to_string())))
        .collect();
    format!(
        "(version 1) (allow default) (deny network-outbound) \
         (allow network-outbound (remote ip \"localhost:*\")) \
         (deny file-read* file-write* {})",
        denied.join(" ")
    )
}

/// The `ACP_HOST_AGENT` spec that starts the agent, under Seatbelt when
/// `profile` is given.
pub fn agent_spec(agent: &Path, model: &str, profile: Option<&str>) -> String {
    let agent = agent.display().to_string();
    let spec = match profile {
        Some(profile) => json!({ "command": SANDBOX_EXEC,
            "args": ["-p", profile, agent, "acp", "--model", model] }),
        None => json!({ "command": agent, "args": ["acp", "--model", model] }),
    };
    spec.to_string()
}

#[cfg(test)]
mod tests;
