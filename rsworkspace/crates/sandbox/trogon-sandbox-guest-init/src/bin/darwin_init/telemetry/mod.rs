use std::fmt::Arguments;
use std::process::ExitCode;

use tracing_subscriber::fmt::MakeWriter;

fn subscriber<Writer>(writer: Writer) -> impl tracing::Subscriber + Send + Sync
where
    Writer: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .without_time()
        .with_level(false)
        .with_target(false)
        .with_ansi(false)
        .with_writer(writer)
        .finish()
}

pub(super) fn initialize() {
    let _ = tracing::subscriber::set_global_default(subscriber(std::io::stderr));
}

pub(super) fn fail(message: Arguments<'_>) -> ExitCode {
    tracing::error!(message = %message);
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests;
