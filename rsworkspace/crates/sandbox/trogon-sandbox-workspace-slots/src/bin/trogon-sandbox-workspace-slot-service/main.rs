#[cfg(unix)]
mod constants;
mod nats;

#[cfg(unix)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    nats::run().await
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
