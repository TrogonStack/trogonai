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
mod tests {
    use std::sync::Mutex;

    use futures_executor::block_on;

    use crate::process::{ExitStatus, ProcessError, ProcessOutput};

    use super::*;

    struct Recording {
        reply: Mutex<Option<Result<ProcessOutput, ProcessError>>>,
        seen: Mutex<Vec<String>>,
    }

    impl Recording {
        fn new(reply: Result<ProcessOutput, ProcessError>) -> Arc<Self> {
            Arc::new(Self {
                reply: Mutex::new(Some(reply)),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn ended(status: ExitStatus) -> Result<ProcessOutput, ProcessError> {
            Ok(ProcessOutput {
                completeness: crate::process::OutputCompleteness::Complete,
                status,
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }

        fn commands(&self) -> Vec<String> {
            self.seen.lock().expect("a test lock").clone()
        }
    }

    #[async_trait]
    impl ProcessSpawn for Recording {
        async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
            let mut words = vec![command.program.clone()];
            words.extend(command.args.iter().cloned());
            self.seen.lock().expect("a test lock").push(words.join(" "));
            self.reply
                .lock()
                .expect("a test lock")
                .take()
                .unwrap_or_else(|| Err(ProcessError::SpawnFailed("asked twice".to_owned())))
        }
    }

    fn opener(
        operating_system: OperatingSystem,
        reply: Result<ProcessOutput, ProcessError>,
    ) -> (LauncherUrlOpener, Arc<Recording>) {
        let host = Recording::new(reply);
        (LauncherUrlOpener::new(host.clone(), operating_system), host)
    }

    #[test]
    fn each_platform_is_asked_with_its_own_launcher() {
        for (operating_system, expected) in [
            (OperatingSystem::MacOs, "open http://localhost:3000"),
            (OperatingSystem::Linux, "xdg-open http://localhost:3000"),
        ] {
            let (opener, host) = opener(operating_system, Recording::ended(ExitStatus::Code(0)));
            assert!(block_on(opener.open("http://localhost:3000")));
            assert_eq!(host.commands(), [expected]);
        }
    }

    #[test]
    fn a_platform_with_no_launcher_is_not_asked_to_run_one() {
        for operating_system in [OperatingSystem::Windows, OperatingSystem::Wasi, OperatingSystem::Other] {
            let (opener, host) = opener(operating_system, Recording::ended(ExitStatus::Code(0)));
            assert_eq!(
                block_on(opener.launch("http://example.invalid")),
                LaunchOutcome::Unsupported,
            );
            assert!(host.commands().is_empty());
        }
    }

    #[test]
    fn a_launcher_that_ends_badly_names_how_and_still_reads_as_not_opened() {
        for (reply, expected) in [
            (
                Recording::ended(ExitStatus::Code(3)),
                LaunchOutcome::Ended(ExitStatus::Code(3)),
            ),
            (
                Recording::ended(ExitStatus::Signal(2)),
                LaunchOutcome::Ended(ExitStatus::Signal(2)),
            ),
            (
                Err(ProcessError::NotFound("xdg-open".to_owned())),
                LaunchOutcome::NotLaunched,
            ),
        ] {
            let (opener, _host) = opener(OperatingSystem::Linux, reply);
            let outcome = block_on(opener.launch("http://example.invalid"));
            assert_eq!(outcome, expected);
            assert!(!outcome.opened());
        }
    }

    #[test]
    fn a_url_that_looks_like_a_second_command_stays_one_argument() {
        let (opener, host) = opener(OperatingSystem::MacOs, Recording::ended(ExitStatus::Code(0)));
        assert!(block_on(opener.open("http://example.invalid/?q=a;rm -rf /\nb")));
        assert_eq!(
            host.commands(),
            ["open http://example.invalid/?q=a;rm -rf /\nb"],
            "the launcher is spawned with an argument vector, never a shell string",
        );
    }
}
