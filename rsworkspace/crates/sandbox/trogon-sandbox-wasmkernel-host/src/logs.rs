use std::io;
use std::process::ExitCode;

use tracing::Level;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::host_error::HostError;

/// Sends logs to stderr, since stdout carries the protocol.
///
/// Most of wasmkernel's own lines stay off: some quote the guest's console, which a lease can write to. The base is
/// built before any lease input, so its lines, the output of `prepare` included, are the operator's.
pub(crate) fn start() {
    let targets = Targets::new()
        .with_target("trogon_sandbox_wasmkernel_host", Level::INFO)
        .with_target("wasmkernel_sandbox::base", Level::INFO)
        .with_target("wasmkernel_sandbox::registry", Level::WARN);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(io::stderr)
                .with_ansi(false),
        )
        .with(targets)
        .init();
}

pub(crate) fn failure(error: &HostError) -> ExitCode {
    tracing::error!(%error, "the host failed");
    ExitCode::FAILURE
}
