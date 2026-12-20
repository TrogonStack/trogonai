//! Containers that tests run with the `docker` command.
//!
//! When the container engine breaks, such a test fails before it checks anything. Every helper that starts a container
//! says so with one [`ContainerFixtureError`], whose text `mise run rust:fix-proof` looks for, so it does not mistake
//! the failure for proof. Report a test's own findings with another error.

use std::fmt;
use std::io;
use std::process::{Command, Output, Stdio};

/// A container or image a test needs did not start, build or become ready.
///
/// `Debug` prints the same text as `Display`, because libtest prints a returned error with `Debug`.
#[derive(thiserror::Error)]
#[error("container fixture failed: {reason}")]
pub struct ContainerFixtureError {
    reason: String,
}

impl ContainerFixtureError {
    pub fn new(reason: impl fmt::Display) -> Self {
        // Engine output can hold lines that start with `Error: `. Indented, they cannot be read as a new error.
        let reason = reason.to_string().trim().replace('\n', "\n    ");
        Self { reason }
    }
}

impl fmt::Debug for ContainerFixtureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The trimmed stdout of a `docker` command the fixture needs, or an error with the command's own explanation.
/// `action` says what the command was for, such as `start the registry`.
pub fn docker_stdout(action: impl fmt::Display, output: io::Result<Output>) -> Result<String, ContainerFixtureError> {
    let output = output.map_err(|error| ContainerFixtureError::new(format_args!("{action}: run docker: {error}")))?;
    if !output.status.success() {
        return Err(docker_failure(action, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Checks that a foreground `docker run` ran its container. The engine exits with 125 when it could not; every other
/// code is the container's own, and is left to the caller.
pub fn docker_ran(action: impl fmt::Display, output: &Output) -> Result<(), ContainerFixtureError> {
    if output.status.code() == Some(125) {
        return Err(docker_failure(action, output));
    }
    Ok(())
}

fn docker_failure(action: impl fmt::Display, output: &Output) -> ContainerFixtureError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    ContainerFixtureError::new(format_args!("{action}: docker {}: {stderr}", output.status))
}

/// A container a test started with `docker run --detach`, removed when dropped, even when the test fails.
#[derive(Debug)]
pub struct DockerContainer {
    id: String,
}

impl DockerContainer {
    /// Takes over the container of a finished `docker run --detach`. The caller runs the command, so it can await it.
    pub fn from_run(name: impl fmt::Display, output: io::Result<Output>) -> Result<Self, ContainerFixtureError> {
        let id = docker_stdout(format_args!("start {name}"), output)?;
        Ok(Self { id })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The `host:port` that reaches a container port published with `--publish 127.0.0.1::<port>`.
    pub fn published_address(&self, port: u16) -> Result<String, ContainerFixtureError> {
        let port = format!("{port}/tcp");
        docker_stdout(
            format_args!("find published port {port}"),
            Command::new("docker").args(["port", &self.id, &port]).output(),
        )
    }
}

impl Drop for DockerContainer {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", &self.id])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(all(test, unix))]
mod tests;
