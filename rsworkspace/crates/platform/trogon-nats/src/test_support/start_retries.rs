//! Which failed container starts are worth another attempt, and how many each start gets.

use std::time::Duration;

use testcontainers_modules::testcontainers::{
    TestcontainersError, bollard::errors::Error as BollardError, core::client::ClientError,
};

use super::ContainerStartError;
use crate::telemetry::fixture_diagnostics::is_transient_docker_failure;

#[cfg(test)]
mod tests;

const SERVER_ERROR_RETRIES: u32 = 2;
const SERVER_ERROR_PAUSE: Duration = Duration::from_secs(2);
/// A rootless engine picks a host port that is free in its own network namespace, and the start fails if a process
/// outside that namespace, such as a test's own client connection, has it. Every attempt draws another port, so
/// attempts are nearly independent. Over 55k starts on a shared host 2.2% collided, up to 23 of 100 in a burst:
/// there three attempts all collide once in about 80 starts, ten once in about 2 million.
pub(super) const PORT_COLLISION_RETRIES: u32 = 9;

/// What the Docker and Podman daemons say when the host port they picked for a container is already taken.
const PORT_COLLISIONS: [&str; 2] = ["address already in use", "port is already allocated"];

/// The attempts one container start has made and the retries it has left. Port collisions are counted apart from
/// other server errors: they need more attempts, and no pause, since waiting does not make the next port likelier
/// to be free.
pub(super) struct StartRetries {
    attempts: u32,
    server_errors: u32,
    port_collisions: u32,
}

impl StartRetries {
    /// For a start that can be repeated whatever the daemon's server error was.
    pub(super) const fn any_server_error() -> Self {
        Self {
            attempts: 1,
            server_errors: SERVER_ERROR_RETRIES,
            port_collisions: PORT_COLLISION_RETRIES,
        }
    }

    /// For a start only a taken port is worth repeating.
    pub(super) const fn port_collisions_only() -> Self {
        Self {
            server_errors: 0,
            ..Self::any_server_error()
        }
    }

    #[cfg(test)]
    pub(super) const fn none() -> Self {
        Self {
            port_collisions: 0,
            ..Self::port_collisions_only()
        }
    }

    /// How many attempts were made, the current one included.
    pub(super) const fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Counts another attempt after `error` and returns how long to wait before it, or `None` when the start has
    /// failed for good.
    pub(super) fn retry_after(&mut self, error: &TestcontainersError) -> Option<Duration> {
        let pause = self.pause_after(error)?;
        self.attempts += 1;
        Some(pause)
    }

    fn pause_after(&mut self, error: &TestcontainersError) -> Option<Duration> {
        if is_port_collision(error) {
            self.port_collisions = self.port_collisions.checked_sub(1)?;
            return Some(Duration::ZERO);
        }
        if !is_transient_docker_failure(error) {
            return None;
        }
        self.server_errors = self.server_errors.checked_sub(1)?;
        Some(SERVER_ERROR_PAUSE * (SERVER_ERROR_RETRIES - self.server_errors))
    }
}

/// Calls `attempt` until a container starts or [`StartRetries::any_server_error`] has none left for the error.
/// A retry is reported by `what` alone: a Docker error can contain credentials.
pub(super) async fn start_with_retries<T, Started>(
    what: &str,
    attempt: impl Fn() -> Started,
) -> Result<T, ContainerStartError>
where
    Started: Future<Output = Result<T, TestcontainersError>>,
{
    let mut retries = StartRetries::any_server_error();
    loop {
        let source = match attempt().await {
            Ok(started) => return Ok(started),
            Err(source) => source,
        };
        let attempts = retries.attempts();
        if let Some(pause) = retries.retry_after(&source) {
            eprintln!("{what}: attempt {attempts} met a Docker server error; retrying");
            tokio::time::sleep(pause).await;
            continue;
        }
        return Err(ContainerStartError { attempts, source });
    }
}

fn is_port_collision(error: &TestcontainersError) -> bool {
    is_transient_docker_failure(error)
        && matches!(
            error,
            TestcontainersError::Client(
                ClientError::CreateContainer(BollardError::DockerResponseServerError { message, .. })
                    | ClientError::StartContainer(BollardError::DockerResponseServerError { message, .. })
            ) if PORT_COLLISIONS.iter().any(|collision| message.contains(collision))
        )
}
