use std::path::PathBuf;

/// Why the runner or stdio component could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum RunnerArtifactsError {
    /// A built component file could not be read. Run `mise run sandbox:wasmcloud-runner` to build it.
    #[error("failed to read {path}: {source}")]
    Read {
        /// The file that could not be read.
        path: PathBuf,
        /// Why the read failed.
        source: std::io::Error,
    },
}
