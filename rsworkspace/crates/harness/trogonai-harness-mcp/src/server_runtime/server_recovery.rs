//! Starting a child process again after the connection to it went down.
//!
//! A child that dies takes its connection with it, and everything in flight
//! over that connection with it. Recovery is the one thing a caller can do
//! about that: start the child again, hand the server the new connection, and
//! let the caller retry what it was doing.
//!
//! A failure is named by the connection generation it happened on, so two
//! callers that both noticed the same child die do not restart it twice. The
//! first to recover records the generation it recovered from, and the second
//! finds its own failure already dealt with.
//!
//! The replacement is connected on a server of its own and only put in place
//! once it has handshaken and published, so an attempt that fails leaves the
//! server exactly as it was rather than half-way between two connections.

use std::collections::HashSet;
use std::time::Duration;

use trogonai_harness_host::trace_log;

use crate::operation_control::OperationHaltedError;
use crate::server_runtime::access_guard::{AccessError, reauthorize_operation};
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::connect::{ConnectError, ServerConnect, connect_server};
use crate::server_runtime::connection::{ConnectionControl, check_connection_control};
use crate::server_runtime::server::McpServer;
use crate::stdio::elapsed_millis;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
use constants::{BACKOFF_POLL, LONGEST_RESTART_DELAY_MS, STABLE_UPTIME_MS, TRACE_SCOPE};

/// Why a server was not put back on its feet.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    /// The caller's authority does not reach the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The server has been restarted as many times as it is configured to be.
    #[error("the server has been restarted as many times as it is allowed to be")]
    RestartLimitReached,
    /// The server is a child process that is holding no connection at all,
    /// which is not a connection that went down but a server that was never up.
    #[error("the server is holding no connection")]
    NoConnection,
    /// The replacement connection would not open.
    #[error(transparent)]
    Connect(#[from] Box<ConnectError>),
    /// Somebody gave up on the attempt.
    #[error("recovering the server was cancelled")]
    Cancelled,
    /// The attempt ran out of time.
    #[error("recovering the server ran out of time")]
    TimedOut,
}

impl From<OperationHaltedError> for RecoverError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// What became of a request to recover a server.
#[derive(Debug)]
pub enum ServerRecovery<'reader> {
    /// The child was started again and its connection published. Carries the
    /// change subscription the new connection opened, when it opened one.
    Restarted(Option<SubscriptionState<'reader>>),
    /// Somebody had already recovered past the failure being reported.
    AlreadyRecovered,
    /// The connection the failure was reported on is running, so the failure
    /// was reported against a connection that has already been replaced.
    StillRunning,
}

/// How long to wait before restart number `attempt`: one second, doubling, up
/// to thirty.
#[must_use]
pub(crate) fn restart_delay(attempt: u8) -> Duration {
    let doublings = u32::from(attempt.saturating_sub(1)).min(5);
    Duration::from_millis((1_000_u64 << doublings).min(LONGEST_RESTART_DELAY_MS))
}

/// Waits out the backoff before restart number `attempt`.
///
/// # Errors
///
/// [`OperationHaltedError`] when the operation is given up on or runs out of time
/// while it waits, in which case nothing is started.
pub(crate) async fn wait_out_restart_backoff(
    attempt: u8,
    control: &ConnectionControl<'_>,
    seams: PostSeams<'_>,
) -> Result<(), OperationHaltedError> {
    let delay_ms = i64::try_from(restart_delay(attempt).as_millis()).unwrap_or(i64::MAX);
    let until = elapsed_millis(seams.clock).saturating_add(delay_ms);
    loop {
        let now = elapsed_millis(seams.clock);
        check_connection_control(control, now)?;
        if now >= until {
            return Ok(());
        }
        let left = u64::try_from(until - now).unwrap_or(0);
        seams.timer.sleep(BACKOFF_POLL.min(Duration::from_millis(left))).await;
    }
}

/// Forgets the restarts a child needed once it has stayed up long enough.
pub(crate) fn forget_restarts_of_a_stable_child(server: &mut McpServer, now_ms: i64) {
    if let Some(started) = server.connection.started_ms.take()
        && now_ms.saturating_sub(started) >= STABLE_UPTIME_MS
    {
        server.restart_attempts = 0;
    }
}

/// Starts `server`'s child again after the connection on `failed_generation`
/// went down.
///
/// # Errors
///
/// [`RecoverError`] when the caller may not reach the server, when the server
/// has used up its restarts, or when the replacement connection would not open.
/// The server is left failed in the last two cases.
pub async fn recover_server<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    failed_generation: u64,
    reader: &'reader dyn ReaderStatus,
) -> Result<ServerRecovery<'reader>, RecoverError> {
    reauthorize_operation(
        connect.access.access,
        connect.access.runtime_generation,
        connect.access.target,
    )
    .await?;
    if failed_generation <= server.last_recovery_generation {
        return Ok(ServerRecovery::AlreadyRecovered);
    }
    if let Some(dispatcher) = server.connection.transport.stdio()
        && dispatcher.connection_generation() != failed_generation
        && dispatcher.is_running()
    {
        server.last_recovery_generation = failed_generation;
        return Ok(ServerRecovery::StillRunning);
    }
    forget_restarts_of_a_stable_child(server, elapsed_millis(connect.seams.clock));
    if server.restart_attempts >= server.config.restart_limit {
        server.last_recovery_generation = failed_generation;
        drop(server.detach_failed_keeping_feature_caches(connect.waiters));
        server.fail("MCP restart limit reached");
        return Err(RecoverError::RestartLimitReached);
    }

    server.restart_attempts += 1;
    check_connection_control(&connect.control, elapsed_millis(connect.seams.clock))?;
    wait_out_restart_backoff(server.restart_attempts, &connect.control, connect.seams).await?;
    trace_log!(
        connect.publication.tracer,
        TRACE_SCOPE,
        "restarting stdio server server={} generation={} attempt={}",
        server.config.name,
        failed_generation,
        server.restart_attempts
    );

    let mut connected = server.replacement();
    let subscription = match connect_server(&mut connected, claimed, connect, reader).await {
        Ok(subscription) => subscription,
        Err(error) => {
            // The replacement already explained itself, stderr and rejected
            // output included, in the course of failing to connect; that
            // reason is what this attempt is left holding, not a bare retelling
            // of the error that reached here.
            match connected.connection.last_error {
                Some(reason) => server.connection.last_error = Some(reason),
                None => server.fail(&error.to_string()),
            }
            server.state = ServerState::Failed;
            return Err(RecoverError::Connect(Box::new(error)));
        }
    };

    check_connection_control(&connect.control, elapsed_millis(connect.seams.clock))?;
    drop(server.detach_published(connect.waiters));
    server.publish(&mut connected);
    server.last_recovery_generation = failed_generation;
    Ok(ServerRecovery::Restarted(subscription))
}

/// Makes sure a child process that a feature call is about to use is running.
///
/// Reports whether the child had to be started again. A server that is not a
/// child process at all has nothing that can stop running, so the answer for
/// one is always that nothing was done.
///
/// # Errors
///
/// [`RecoverError`] when the server is a child process holding no connection at
/// all, or when recovering it failed.
pub async fn ensure_feature_server_running<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<ServerRecovery<'reader>>, RecoverError> {
    if server.config.transport != crate::contract::McpTransport::Stdio {
        return Ok(None);
    }
    let Some(dispatcher) = server.connection.transport.stdio() else {
        return Err(RecoverError::NoConnection);
    };
    if dispatcher.is_running() {
        return Ok(None);
    }
    let generation = dispatcher.connection_generation();
    recover_server(server, claimed, connect, generation, reader)
        .await
        .map(Some)
}

#[cfg(test)]
mod tests;
