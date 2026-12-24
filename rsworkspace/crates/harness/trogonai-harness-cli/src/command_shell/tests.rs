//! Unit tests for the `command_shell` module.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::{Command, ExitStatus, MapEnvironment, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_permissions::CommandShellSource;

use super::NativeCommandShell;

/// An account recorded with zsh, counting how often it is asked.
#[derive(Default)]
struct ZshAccount {
    lookups: AtomicUsize,
}

#[async_trait::async_trait]
impl ProcessSpawn for ZshAccount {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        let stdout = match command.program.as_str() {
            "/usr/bin/id" => {
                self.lookups.fetch_add(1, Ordering::SeqCst);
                "501\n"
            }
            "/usr/bin/dscacheutil" => "name: ada\nuid: 501\nshell: /bin/zsh\n",
            "/usr/bin/getent" => "ada:x:501:501:Ada:/home/ada:/bin/zsh\n",
            other => return Err(ProcessError::NotFound(other.to_owned())),
        };
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[test]
fn a_local_run_takes_the_accounts_login_shell_over_a_conflicting_shell_variable() {
    let environment = MapEnvironment::new().with("SHELL", "/opt/homebrew/bin/fish");
    let shell = NativeCommandShell::for_environment(&environment, Arc::new(ZshAccount::default()));
    let settled = block_on(shell.command_shell());
    assert_eq!(settled.configured(), Some(Path::new("/bin/zsh")));
    assert_eq!(settled.executable().as_deref(), Some(Path::new("/bin/zsh")));
}

#[test]
fn every_reader_shares_one_answer_from_one_lookup() {
    let account = Arc::new(ZshAccount::default());
    let shell =
        NativeCommandShell::for_environment(&MapEnvironment::new(), Arc::clone(&account) as Arc<dyn ProcessSpawn>);
    let first = block_on(shell.command_shell());
    let second = block_on(shell.command_shell());
    assert_eq!(first, second);
    assert_eq!(account.lookups.load(Ordering::SeqCst), 1);
}

#[test]
fn an_isolated_run_names_the_container_shell_rather_than_this_account() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_EXECUTION_BACKEND", "docker")
        .with("SHELL", "/opt/homebrew/bin/fish");
    let shell = NativeCommandShell::for_environment(
        &environment,
        Arc::new(trogonai_harness_host_native::NativeProcessSpawn::new()),
    );
    let settled = block_on(shell.command_shell());
    assert_eq!(settled.configured(), Some(std::path::Path::new("/bin/bash")));
    assert_eq!(settled.executable().as_deref(), Some(std::path::Path::new("/bin/bash")));
}
