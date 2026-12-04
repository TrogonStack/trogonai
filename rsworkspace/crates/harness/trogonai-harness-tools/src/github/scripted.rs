//! A [`ProcessSpawn`] that answers from a script, for the tests in this module.

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_host::{Command, ExitStatus, ProcessError, ProcessOutput, ProcessSpawn};

/// Answers each command with the next scripted reply and records what it was
/// asked to run.
pub(crate) struct Scripted {
    replies: Mutex<VecDeque<Result<ProcessOutput, ProcessError>>>,
    seen: Mutex<Vec<Vec<String>>>,
}

impl Scripted {
    /// A host whose commands are answered in the given order.
    pub(crate) fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
        }
    }

    /// A successful run that wrote this to stdout.
    pub(crate) fn wrote(stdout: &str) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    /// A run that ended the given way, with these two streams.
    pub(crate) fn ended(status: ExitStatus, stdout: &str, stderr: &str) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    /// Every command run so far, as program followed by arguments.
    pub(crate) fn commands(&self) -> Vec<Vec<String>> {
        self.seen.lock().expect("a test lock is never poisoned").clone()
    }
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        let mut words = vec![command.program.clone()];
        words.extend(command.args.iter().cloned());
        self.seen.lock().expect("a test lock is never poisoned").push(words);
        self.replies
            .lock()
            .expect("a test lock is never poisoned")
            .pop_front()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("the script ran out".to_owned())))
    }
}
