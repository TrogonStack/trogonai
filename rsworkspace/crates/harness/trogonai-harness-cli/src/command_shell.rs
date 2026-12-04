//! The shell this run's native commands start in, settled once.
//!
//! The shell tool, the permission fingerprint and the turn context each used
//! to read the shell from a different place: `SHELL`, the password database
//! and `SHELL` again. When those disagreed the model was told one shell, the
//! permission was judged for a second and the call was refused as an identity
//! conflict. Every reader now takes the one answer settled here.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use trogonai_harness_host::ProcessSpawn;
use trogonai_harness_host::env::Environment;
use trogonai_harness_permissions::{CommandShell, CommandShellSource};

/// Where commands run, which decides who names the shell.
enum Executor {
    /// On this machine, as the account's configured login shell.
    Local(Arc<dyn ProcessSpawn>),
    /// Inside the isolated container, whose shell does not depend on this
    /// machine's account.
    Isolated,
}

/// The shell settled from host facts, asked for at most once per run.
pub struct NativeCommandShell {
    executor: Executor,
    settled: OnceLock<CommandShell>,
}

impl NativeCommandShell {
    /// The shell `environment` selects an executor for, asking `spawn` for
    /// the account's login shell when commands run locally.
    pub fn for_environment(environment: &dyn Environment, spawn: Arc<dyn ProcessSpawn>) -> Self {
        let executor = if crate::execution_backend::is_docker(environment) {
            Executor::Isolated
        } else {
            Executor::Local(spawn)
        };
        Self {
            executor,
            settled: OnceLock::new(),
        }
    }

    async fn resolve(&self) -> CommandShell {
        let configured = match &self.executor {
            Executor::Isolated => Some(PathBuf::from("/bin/bash")),
            Executor::Local(spawn) => {
                trogonai_harness_host_native::LoginShellLookup::new(Arc::clone(spawn))
                    .configured()
                    .await
            }
        };
        CommandShell::new(
            configured,
            trogonai_harness_permissions::command_effect::TargetOs::current(),
        )
    }
}

#[async_trait::async_trait]
impl CommandShellSource for NativeCommandShell {
    async fn command_shell(&self) -> CommandShell {
        if let Some(settled) = self.settled.get() {
            return settled.clone();
        }
        let resolved = self.resolve().await;
        self.settled.get_or_init(|| resolved).clone()
    }
}

#[cfg(test)]
mod tests;
