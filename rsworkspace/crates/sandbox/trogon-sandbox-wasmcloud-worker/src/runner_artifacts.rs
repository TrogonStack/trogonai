use std::path::Path;

use crate::RunnerArtifactsError;
use crate::constants::{RUNNER_ARTIFACT, STDIO_ARTIFACT};

/// The two guest components the worker composes around every lease guest: the stdio capture
/// component and the `/run` runner. Both are built in this repository by
/// `mise run sandbox:wasmcloud-runner`, which writes them to `rsworkspace/target/components`.
#[derive(Debug, Clone)]
pub struct RunnerArtifacts {
    stdio: Vec<u8>,
    runner: Vec<u8>,
}

impl RunnerArtifacts {
    /// Wraps component bytes that are already in memory.
    pub fn new(stdio: Vec<u8>, runner: Vec<u8>) -> Self {
        Self { stdio, runner }
    }

    /// Reads both components from `dir`.
    pub async fn load(dir: &Path) -> Result<Self, RunnerArtifactsError> {
        Ok(Self {
            stdio: read(&dir.join(STDIO_ARTIFACT)).await?,
            runner: read(&dir.join(RUNNER_ARTIFACT)).await?,
        })
    }

    /// The stdio capture component.
    pub fn stdio(&self) -> &[u8] {
        &self.stdio
    }

    /// The runner component.
    pub fn runner(&self) -> &[u8] {
        &self.runner
    }
}

async fn read(path: &Path) -> Result<Vec<u8>, RunnerArtifactsError> {
    tokio::fs::read(path)
        .await
        .map_err(|source| RunnerArtifactsError::Read {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests;
