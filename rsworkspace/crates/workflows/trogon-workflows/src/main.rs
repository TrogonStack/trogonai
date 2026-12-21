use clap::Parser;
use trogon_workflows::{activation::Envelope, cli::Cli};

#[derive(Parser)]
struct Options {
    #[command(flatten)]
    cli: Cli,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    Options::parse().cli.run(Envelope).await
}
