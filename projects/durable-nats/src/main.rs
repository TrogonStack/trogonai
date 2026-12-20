//! durable-nats CLI binary.

mod cmd;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let tracing = durable_nats_tracing::init("durable-nats");
    let result = cmd::execute().await;
    durable_nats_tracing::shutdown(tracing);
    if let Err(err) = result {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}
