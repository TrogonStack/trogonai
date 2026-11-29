//! A [`UrlOpener`] that spawns the platform's own launcher.

use std::sync::Arc;

use async_trait::async_trait;

use crate::process::{Command, ProcessSpawn};
use crate::secrets::{LaunchOutcome, UrlOpener};
use crate::{OperatingSystem, Target};

/// Opens URLs by running the launcher the operating system provides.
///
/// The operating system is a field rather than a compile-time constant, so a build can be asked
/// what it would do on a platform it was not built for.
pub struct LauncherUrlOpener {
    process: Arc<dyn ProcessSpawn>,
    operating_system: OperatingSystem,
}

impl LauncherUrlOpener {
    /// An opener that runs the launcher belonging to this operating system.
    #[must_use]
    pub fn new(process: Arc<dyn ProcessSpawn>, operating_system: OperatingSystem) -> Self {
        Self {
            process,
            operating_system,
        }
    }

    /// An opener for the platform underneath this build.
    #[must_use]
    pub fn for_current_target(process: Arc<dyn ProcessSpawn>) -> Self {
        Self::new(process, Target::current().operating_system())
    }
}

#[async_trait]
impl UrlOpener for LauncherUrlOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        let Some(command) = launcher_command(self.operating_system, target) else {
            return LaunchOutcome::Unsupported;
        };
        match self.process.run(command).await {
            Err(_) => LaunchOutcome::NotLaunched,
            Ok(output) if output.status.is_success() => LaunchOutcome::Opened,
            Ok(output) => LaunchOutcome::Ended(output.status),
        }
    }
}

/// The launcher this platform answers URLs with, when it has one.
///
/// The URL is an argument rather than part of a shell string, so a URL holding a quote, a
/// semicolon, or a newline is one argument to `open` and never a second command.
fn launcher_command(operating_system: OperatingSystem, url: &str) -> Option<Command> {
    let program = match operating_system {
        OperatingSystem::MacOs => "open",
        OperatingSystem::Linux => "xdg-open",
        OperatingSystem::Windows | OperatingSystem::Wasi | OperatingSystem::Other => return None,
    };
    Some(Command::new(program).arg(url))
}

#[cfg(test)]
mod tests;
