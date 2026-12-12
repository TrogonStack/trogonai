//! durable-nats CLI binary.

mod cmd;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    if let Err(err) = cmd::execute().await {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}
