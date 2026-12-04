//! Spilled command output written to three files in a directory.

use std::path::Path;

use async_trait::async_trait;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, FileSystem, ProcessId, trace_log};

use crate::command_artifact::{ArtifactError, ArtifactFiles, CommandArtifact, CommandArtifacts};
use crate::command_output::Stream;

mod constants;
use constants::TRACE_SCOPE;
pub use constants::{
    ARTIFACT_FALLBACK_DIR_NAME, ARTIFACT_FILE_PREFIX, ARTIFACT_LOG_SUFFIX, ARTIFACT_STDERR_SUFFIX,
    ARTIFACT_STDOUT_SUFFIX,
};

/// The name of one of a command's three output files.
#[must_use]
pub fn artifact_name(stem: &str, suffix: &str) -> String {
    format!("{stem}{suffix}")
}

/// Where one of a command's three output files goes under `dir`.
#[must_use]
pub fn artifact_path(dir: &str, stem: &str, suffix: &str) -> String {
    Path::new(dir)
        .join(artifact_name(stem, suffix))
        .to_string_lossy()
        .into_owned()
}

/// Where a run's output goes when it was given nowhere of its own.
///
/// Under the process id, so two runs of the runtime sharing a machine's temporary
/// directory do not read each other's leftovers as their own.
#[must_use]
pub fn fallback_artifact_dir(temp_root: Option<&str>, pid: ProcessId) -> String {
    Path::new(temp_root.unwrap_or("/tmp"))
        .join(ARTIFACT_FALLBACK_DIR_NAME)
        .join(pid.get().to_string())
        .to_string_lossy()
        .into_owned()
}

/// What the three files of one command's output share in their names.
///
/// Both halves of the clock go in, because a command that spills is a command
/// that ran for a while, and two of them starting inside the same millisecond
/// is ordinary enough that the millisecond alone would collide.
#[must_use]
pub fn artifact_stem(clock: &dyn Clock) -> String {
    let since_epoch = clock.now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!(
        "{ARTIFACT_FILE_PREFIX}{}-{}",
        since_epoch.as_millis(),
        since_epoch.as_nanos()
    )
}

/// A directory to write commands' spilled output into.
///
/// Two directories rather than one, because the caller's choice may be
/// unwritable and a command that has already outrun what it may hold cannot be
/// asked to hold it after all. The fallback is tried when the preferred one
/// refuses, and the refusal is traced rather than raised.
pub struct DirectoryArtifacts<'run> {
    files: &'run dyn FileSystem,
    clock: &'run dyn Clock,
    tracer: &'run Tracer,
    preferred: Option<String>,
    fallback: String,
}

impl std::fmt::Debug for DirectoryArtifacts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryArtifacts")
            .field("preferred", &self.preferred)
            .field("fallback", &self.fallback)
            .finish_non_exhaustive()
    }
}

impl<'run> DirectoryArtifacts<'run> {
    /// Writes commands' spilled output under `fallback`.
    pub const fn under(
        files: &'run dyn FileSystem,
        clock: &'run dyn Clock,
        tracer: &'run Tracer,
        fallback: String,
    ) -> Self {
        Self {
            files,
            clock,
            tracer,
            preferred: None,
            fallback,
        }
    }

    /// Tries `preferred` first, falling back to what this was built with.
    #[must_use]
    pub fn preferring(mut self, preferred: String) -> Self {
        self.preferred = Some(preferred);
        self
    }

    async fn open_in(&self, dir: &str) -> Result<DirectoryArtifact<'run>, ArtifactError> {
        self.files
            .create_dir_all(Path::new(dir))
            .await
            .map_err(|error| ArtifactError::Unavailable(error.to_string()))?;
        let stem = artifact_stem(self.clock);
        let files = ArtifactFiles {
            output_file: artifact_path(dir, &stem, ARTIFACT_LOG_SUFFIX),
            stdout_file: artifact_path(dir, &stem, ARTIFACT_STDOUT_SUFFIX),
            stderr_file: artifact_path(dir, &stem, ARTIFACT_STDERR_SUFFIX),
        };
        for path in [&files.output_file, &files.stdout_file, &files.stderr_file] {
            self.files
                .write(Path::new(path), &[])
                .await
                .map_err(|error| ArtifactError::Unavailable(error.to_string()))?;
        }
        Ok(DirectoryArtifact {
            files: self.files,
            names: files,
        })
    }
}

#[async_trait]
impl CommandArtifacts for DirectoryArtifacts<'_> {
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError> {
        if let Some(preferred) = &self.preferred {
            match self.open_in(preferred).await {
                Ok(artifact) => return Ok(Box::new(artifact)),
                Err(error) => trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "command artifact preferred dir failed dir={preferred} err={error}"
                ),
            }
        }
        self.open_in(&self.fallback)
            .await
            .map(|artifact| Box::new(artifact) as Box<dyn CommandArtifact + '_>)
    }
}

/// One command's output, being written to three files in a directory.
pub struct DirectoryArtifact<'run> {
    files: &'run dyn FileSystem,
    names: ArtifactFiles,
}

impl std::fmt::Debug for DirectoryArtifact<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryArtifact")
            .field("names", &self.names)
            .finish_non_exhaustive()
    }
}

impl DirectoryArtifact<'_> {
    async fn add(&self, path: &str, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.files
            .append(Path::new(path), bytes)
            .await
            .map_err(|error| ArtifactError::Failed(error.to_string()))
    }
}

#[async_trait]
impl CommandArtifact for DirectoryArtifact<'_> {
    async fn append(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.add(&self.names.output_file, bytes).await?;
        match stream {
            Stream::Stdout => self.add(&self.names.stdout_file, bytes).await,
            Stream::Stderr => self.add(&self.names.stderr_file, bytes).await,
        }
    }

    async fn settle(self: Box<Self>) -> Result<ArtifactFiles, ArtifactError> {
        Ok(self.names)
    }
}

#[cfg(test)]
mod tests;
