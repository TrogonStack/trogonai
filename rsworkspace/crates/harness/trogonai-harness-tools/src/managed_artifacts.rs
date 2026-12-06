//! Spilled command output kept among a session's own managed children.
//!
//! What a session keeps is named after what it holds: the combined file is
//! renamed once nothing more is coming, so a later run can tell from the name
//! alone whether the file on disk is still the output that was written. The two
//! per-stream files are not renamed, because nothing reads them back by name
//! and a rename that may or may not have landed is a cost for each one.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, trace_log};
use trogonai_harness_session::child_store::{ChildStoreError, ManagedFile, ManagedName, Mode, SessionChildCapability};
use trogonai_harness_tooling::command_artifact::{ArtifactError, ArtifactFiles, CommandArtifact, CommandArtifacts};
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::directory_artifacts::{
    ARTIFACT_LOG_SUFFIX, ARTIFACT_STDERR_SUFFIX, ARTIFACT_STDOUT_SUFFIX, artifact_name, artifact_stem,
};
use trogonai_harness_types::{ArtifactHandle, ContentHasher};

mod constants;
use constants::{KIND, TRACE_SCOPE};

/// A session's managed children, as somewhere to put a command's output.
pub struct ManagedArtifacts<'run> {
    session_dir: Arc<dyn PrivateDirHandle>,
    display_session_path: String,
    clock: &'run dyn Clock,
    tracer: &'run Tracer,
}

impl std::fmt::Debug for ManagedArtifacts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedArtifacts")
            .field("display_session_path", &self.display_session_path)
            .finish_non_exhaustive()
    }
}

impl<'run> ManagedArtifacts<'run> {
    /// Keeps commands' spilled output among the children of this session.
    #[must_use]
    pub fn of(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        clock: &'run dyn Clock,
        tracer: &'run Tracer,
    ) -> Self {
        Self {
            session_dir,
            display_session_path: display_session_path.into(),
            clock,
            tracer,
        }
    }
}

/// The three names one command's output is filed under.
struct ArtifactNames {
    output: ManagedName,
    stdout: ManagedName,
    stderr: ManagedName,
}

impl ArtifactNames {
    fn under(stem: &str) -> Result<Self, ArtifactError> {
        Ok(Self {
            output: named(stem, ARTIFACT_LOG_SUFFIX)?,
            stdout: named(stem, ARTIFACT_STDOUT_SUFFIX)?,
            stderr: named(stem, ARTIFACT_STDERR_SUFFIX)?,
        })
    }
}

fn named(stem: &str, suffix: &str) -> Result<ManagedName, ArtifactError> {
    ManagedName::new(artifact_name(stem, suffix)).map_err(unavailable)
}

fn unavailable(error: ChildStoreError) -> ArtifactError {
    ArtifactError::Unavailable(error.to_string())
}

fn failed(error: ChildStoreError) -> ArtifactError {
    ArtifactError::Failed(error.to_string())
}

/// Makes the three files, taking back the ones already made if one refuses.
///
/// Here the unwinding is written once, because what has to be undone is the same list the loop
/// has already built.
async fn open_all(
    capability: &mut SessionChildCapability,
    names: &ArtifactNames,
) -> Result<(ManagedFile, ManagedFile, ManagedFile), ArtifactError> {
    let output = capability
        .create_exclusive_file(KIND, &names.output)
        .await
        .map_err(unavailable)?;
    let stdout = match capability.create_exclusive_file(KIND, &names.stdout).await {
        Ok(file) => file,
        Err(error) => {
            drop(output);
            let _ = capability.delete(KIND, &names.output).await;
            return Err(unavailable(error));
        }
    };
    let stderr = match capability.create_exclusive_file(KIND, &names.stderr).await {
        Ok(file) => file,
        Err(error) => {
            drop((output, stdout));
            let _ = capability.delete(KIND, &names.output).await;
            let _ = capability.delete(KIND, &names.stdout).await;
            return Err(unavailable(error));
        }
    };
    Ok((output, stdout, stderr))
}

impl<'run> ManagedArtifacts<'run> {
    /// Opens a managed artifact whose storage and trace outlive this adapter.
    ///
    /// # Errors
    ///
    /// Refuses unsafe storage, unavailable files, or failed capability setup.
    pub async fn create_artifact(&self) -> Result<ManagedArtifact<'run>, ArtifactError> {
        let mut capability = SessionChildCapability::init(
            Arc::clone(&self.session_dir),
            self.display_session_path.clone(),
            Mode::Writable,
        )
        .await
        .map_err(unavailable)?;
        let names = ArtifactNames::under(&artifact_stem(self.clock))?;
        let (output, stdout, stderr) = open_all(&mut capability, &names).await?;
        Ok(ManagedArtifact {
            files: ArtifactFiles {
                output_file: displayed(&output, &capability, &names.output),
                stdout_file: displayed(&stdout, &capability, &names.stdout),
                stderr_file: displayed(&stderr, &capability, &names.stderr),
            },
            capability,
            names,
            output,
            stdout,
            stderr,
            digest: ContentHasher::new(),
            tracer: self.tracer,
        })
    }
}

#[async_trait]
impl CommandArtifacts for ManagedArtifacts<'_> {
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError> {
        Ok(Box::new(self.create_artifact().await?))
    }
}

fn displayed(file: &ManagedFile, capability: &SessionChildCapability, name: &ManagedName) -> String {
    file.display_path()
        .map_or_else(|| capability.display_path(KIND, name), ToOwned::to_owned)
}

/// One command's output, being kept among a session's managed children.
pub struct ManagedArtifact<'run> {
    capability: SessionChildCapability,
    names: ArtifactNames,
    files: ArtifactFiles,
    output: ManagedFile,
    stdout: ManagedFile,
    stderr: ManagedFile,
    digest: ContentHasher,
    tracer: &'run Tracer,
}

impl std::fmt::Debug for ManagedArtifact<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedArtifact")
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl ManagedArtifact<'_> {
    /// Renames the combined file after the bytes it turned out to hold.
    ///
    /// A rename the host cannot promise is not a failure on its own: the entry
    /// may well have moved, and the store can be asked afterwards whether it
    /// did.
    async fn content_address_output(&mut self) -> Result<(), ArtifactError> {
        let digest = self.digest.clone().finish();
        let source = ArtifactHandle::new(self.names.output.as_str(), ARTIFACT_LOG_SUFFIX)
            .map_err(|error| ArtifactError::Failed(error.to_string()))?;
        let target = named(source.content_addressed(&digest).stem(), ARTIFACT_LOG_SUFFIX)?;
        match self.capability.rename(KIND, &self.names.output, &target).await {
            Ok(()) => {}
            Err(ChildStoreError::CommitIndeterminate) => {
                if !self
                    .capability
                    .confirm_indeterminate_entry(KIND, &target)
                    .await
                    .map_err(failed)?
                {
                    return Err(failed(ChildStoreError::CommitIndeterminate));
                }
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "command artifact rename durability confirmed handle={}",
                    target.as_str()
                );
            }
            Err(error) => return Err(failed(error)),
        }
        self.files.output_file = self.capability.display_path(KIND, &target);
        self.names.output = target;
        Ok(())
    }
}

#[async_trait]
impl CommandArtifact for ManagedArtifact<'_> {
    async fn append(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.output.write_all(bytes).await.map_err(failed)?;
        match stream {
            Stream::Stdout => self.stdout.write_all(bytes).await.map_err(failed)?,
            Stream::Stderr => self.stderr.write_all(bytes).await.map_err(failed)?,
        }
        self.digest.update(bytes);
        Ok(())
    }

    async fn settle(mut self: Box<Self>) -> Result<ArtifactFiles, ArtifactError> {
        self.output.sync().await.map_err(failed)?;
        self.stdout.sync().await.map_err(failed)?;
        self.stderr.sync().await.map_err(failed)?;
        self.content_address_output().await?;
        Ok(self.files)
    }
}

#[cfg(test)]
mod tests;
