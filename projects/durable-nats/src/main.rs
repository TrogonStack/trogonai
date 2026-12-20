//! durable-nats CLI binary.

mod cmd;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let tracing = durable_nats_tracing::init("durable-nats");
    let result = cmd::execute().await;
    if let Some(provider) = tracing {
        if provider.shutdown().is_err() {
            eprintln!("failed to flush OTLP traces");
        }
    }
    if let Err(err) = result {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}
